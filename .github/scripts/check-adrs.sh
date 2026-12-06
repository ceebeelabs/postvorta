#!/usr/bin/env bash
# Lints the architecture decision records in docs/adr/.
#
# Checks: file names are NNNN-title.md and numbered from 0001 without gaps;
# the title line is "# NNNN. Title" with the file's number and no status in
# it; Status is valid and Date is a real YYYY-MM-DD; and docs/adr/README.md
# lists every record with its status.
#
# Usage:
#   check-adrs.sh [DIR]      lint DIR (default docs/adr)
#   check-adrs.sh --self-test  offline test against generated directories
set -u

STATUS_RE='(Proposed|Accepted|Rejected|Deprecated|Superseded by \[[0-9]{4}\]\([0-9]{4}-[a-z0-9-]+\.md\))'

# valid_date YYYY-MM-DD: true for a real calendar date (pure bash, so it works
# with both GNU and BSD userland).
valid_date() {
  local y m d max
  [[ $1 =~ ^([0-9]{4})-([0-9]{2})-([0-9]{2})$ ]] || return 1
  y=$((10#${BASH_REMATCH[1]})) m=$((10#${BASH_REMATCH[2]})) d=$((10#${BASH_REMATCH[3]}))
  [ "$m" -ge 1 ] && [ "$m" -le 12 ] || return 1
  case $m in
    4 | 6 | 9 | 11) max=30 ;;
    2) if [ $((y % 4)) = 0 ] && { [ $((y % 100)) != 0 ] || [ $((y % 400)) = 0 ]; }; then max=29; else max=28; fi ;;
    *) max=31 ;;
  esac
  [ "$d" -ge 1 ] && [ "$d" -le "$max" ]
}

lint() {
  local dir=$1 bad=0 expected=1 f base num title line status date readme row
  readme="$dir/README.md"
  if [ ! -f "$readme" ]; then
    echo "$readme: missing."
    return 1
  fi
  for f in "$dir"/*.md; do
    base=${f##*/}
    case $base in README.md | template.md) continue ;; esac
    if ! [[ $base =~ ^([0-9]{4})-[a-z0-9]+(-[a-z0-9]+)*\.md$ ]]; then
      echo "$base: file name must be NNNN-short-title.md (lowercase, hyphens)."
      bad=1
      continue
    fi
    num=${BASH_REMATCH[1]}
    if [ "$num" != "$(printf '%04d' "$expected")" ]; then
      echo "$base: expected number $(printf '%04d' "$expected") (numbers start at 0001 and have no gaps)."
      bad=1
      expected=$((10#$num))
    fi
    expected=$((expected + 1))

    line=$(head -n 1 "$f")
    if ! [[ $line =~ ^\#\ ([0-9]{4})\.\ (.+)$ ]]; then
      echo "$base: first line must be '# $num. Title'."
      bad=1
    else
      title=${BASH_REMATCH[2]}
      if [ "${BASH_REMATCH[1]}" != "$num" ]; then
        echo "$base: title number ${BASH_REMATCH[1]} does not match the file number $num."
        bad=1
      fi
      if [[ $title =~ (Proposed|Accepted|Rejected|Deprecated|Superseded) ]]; then
        echo "$base: the title must not carry a status."
        bad=1
      fi
    fi

    status=$(sed -n 's/^- Status: //p' "$f" | head -n 1)
    if ! [[ $status =~ ^${STATUS_RE}$ ]]; then
      echo "$base: Status '$status' is not valid."
      bad=1
    fi
    date=$(sed -n 's/^- Date: //p' "$f" | head -n 1)
    if ! valid_date "$date"; then
      echo "$base: Date '$date' is not a valid YYYY-MM-DD date."
      bad=1
    fi

    row=$(grep -F "| [$num]($base) |" "$readme" | head -n 1)
    if [ -z "$row" ]; then
      echo "$base: not listed in $readme."
      bad=1
    elif [ "$(echo "$row" | awk -F'|' '{gsub(/^ +| +$/, "", $4); print $4}')" != "$status" ]; then
      echo "$base: the status in $readme does not match '$status'."
      bad=1
    fi
  done
  if [ "$expected" = 1 ]; then
    echo "$dir: no ADRs found."
    bad=1
  fi
  return $bad
}

# make_adr DIR NUMBER SLUG [STATUS]: writes a valid record and its index row.
make_adr() {
  local dir=$1 n=$2 slug=$3 status=${4:-Accepted}
  printf '# %s. Title %s\n\n- Status: %s\n- Date: 2026-11-21\n' "$n" "$slug" "$status" >"$dir/$n-$slug.md"
  printf '| [%s](%s-%s.md) | Title %s | %s |\n' "$n" "$n" "$slug" "$slug" "$status" >>"$dir/README.md"
}

self_test() {
  local fails=0 d
  root=$(mktemp -d "${TMPDIR:-/tmp}/check-adrs.XXXXXX")
  trap 'rm -rf "$root"' EXIT

  # edit FILE SED-SCRIPT: in-place sed that works with GNU and BSD sed.
  edit() { sed "$2" "$1" >"$1.new" && mv "$1.new" "$1"; }
  fresh() {
    d=$root/$1
    mkdir -p "$d"
    printf '| ADR | Title | Status |\n| --- | --- | --- |\n' >"$d/README.md"
    make_adr "$d" 0001 one
    make_adr "$d" 0002 two Proposed
  }
  expect() { # expect pass|fail NAME
    local out rc=0
    out=$(lint "$d" 2>&1) || rc=$?
    if { [ "$1" = pass ] && [ "$rc" != 0 ]; } || { [ "$1" = fail ] && [ "$rc" = 0 ]; }; then
      echo "FAIL: $2 (expected $1)"
      echo "$out"
      fails=$((fails + 1))
    else
      echo "ok: $2"
    fi
  }

  fresh valid; expect pass "valid records"
  fresh gap; make_adr "$d" 0004 four; expect fail "gap in numbering"
  fresh name; cp "$d/0002-two.md" "$d/0003_Bad.md"; expect fail "bad file name"
  fresh mismatch; edit "$d/0002-two.md" '1s/0002/0007/'; expect fail "title number differs"
  fresh title; edit "$d/0001-one.md" '1s/$/ (Accepted)/'; expect fail "status in title"
  fresh status; edit "$d/0001-one.md" 's/^- Status: .*/- Status: Maybe/'; expect fail "invalid status"
  fresh date; edit "$d/0001-one.md" 's/^- Date: .*/- Date: 2026-13-40/'; expect fail "invalid date"
  fresh nodate; edit "$d/0001-one.md" '/^- Date:/d'; expect fail "missing date"
  # The sed scripts in single quotes keep their $ on purpose.
  fresh unlisted
  # shellcheck disable=SC2016
  edit "$d/README.md" '$d'; expect fail "not in index"
  fresh drift
  # shellcheck disable=SC2016
  edit "$d/README.md" '$s/Proposed/Accepted/'; expect fail "index status differs"
  fresh sup2; make_adr "$d" 0003 three; edit "$d/0001-one.md" 's/^- Status: .*/- Status: Superseded by [0003](0003-three.md)/'; edit "$d/README.md" '3s/| Accepted |/| Superseded by [0003](0003-three.md) |/'; expect pass "earlier ADR superseded by a later one"
  fresh sup; make_adr "$d" 0003 three "Superseded by [0002](0002-two.md)"; expect pass "superseded status"
  fresh tmpl; printf 'x\n' >"$d/template.md"; expect pass "template ignored"
  mkdir -p "$root/empty"; printf 'x\n' >"$root/empty/README.md"; d=$root/empty; expect fail "no records"

  if [ "$fails" != 0 ]; then
    echo "$fails self-test case(s) failed."
    return 1
  fi
  echo "All self-test cases passed."
}

case ${1:-} in
  --self-test) self_test ;;
  *) lint "${1:-docs/adr}" && echo "ADRs ok." ;;
esac
