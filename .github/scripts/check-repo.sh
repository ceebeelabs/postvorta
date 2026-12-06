#!/usr/bin/env bash
# Fails when the commits between two revisions add a secret, a home directory
# path or an email address, carry one of these in their message, or break the
# rules for the author and committer fields.
#
# Every commit is checked on its own, so something added by one commit and
# removed by a later one is still found. A merge commit is checked for what it
# adds on top of git's automatic merge. Of the files, only added lines are read.
#
# - Secrets: gitleaks (it must be on PATH) with the .gitleaks.toml that sits
#   two directories above this script. "gitleaks:allow" comments are ignored,
#   and a .gitleaksignore at the repository root, on disk or in HEAD, fails.
# - Paths: a home directory on macOS, Linux or Windows.
# - Email addresses: any but a GitHub no-reply address or an address under a
#   reserved example name (RFC 2606): example.com, example.net, example.org,
#   .test, .example, .invalid or .localhost.
#
# All three rules also apply to each commit's message, trailers included, and a
# message in an encoding other than UTF-8 fails. Its author and committer
# addresses must be GitHub no-reply addresses; no other passes. Each name must
# be the login in that field's address, or "GitHub" for a committer with
# GitHub's web no-reply address. Annotated tags are not read.
#
# CI runs the base commit's copy of this script and of .gitleaks.toml (see
# .github/workflows/ci.yml), so a pull request cannot change them for itself.
#
# .github/repo-check-allow.txt, as committed in HEAD, exempts a file from the
# path and email rules. It does not exempt it from gitleaks, and it exempts
# nothing in a commit's message, author or committer.
#
# Usage:
#   check-repo.sh [BASE [HEAD]]  check BASE..HEAD (default origin/main..HEAD)
#   check-repo.sh --self-test    offline test against generated repositories
#
# Exit status: 0 clean, 1 findings, 2 the check could not run.
set -u -o pipefail
export LC_ALL=C

ALLOW_FILE=.github/repo-check-allow.txt
# A line of gitleaks' log that reports an error.
GITLEAKS_ERROR_RE='^[0-9]{1,2}:[0-9]{2}[AP]M (ERR|FTL) '
# The longest commit message, in bytes, that is scanned for secrets; a longer
# one fails. gitleaks 8.30.0 reads its input in fragments, the first of at least
# 100,000 bytes, and misses a secret split between two. This and the 40,000
# blanks put before a message stay inside the first.
MAX_MESSAGE=50000
# Resolved before anything changes directory.
SELF_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd) || exit 2

# A user name starts with an ASCII letter, digit or underscore, or any byte of
# a non-ASCII character (the C locale matches bytes). Placeholders such as
# <name>, $USER and %USERNAME% start with none of these.
NAME=$'A-Za-z0-9_\x80-\xff'
# The one non-ASCII placeholder: an ellipsis.
ELLIPSIS=$'\xe2\x80\xa6'
# A path starts a word, or follows a one-letter compiler flag such as -I. This
# keeps the "home" in a web address or a relative path from matching.
START='(^|[^A-Za-z0-9_.~-]|(^|[[:space:]])-[A-Za-z])'
UNIX_HOME_RE="${START}(/(Users|home)/[${NAME}]|/root/[.${NAME}])"
# Git Bash and WSL spellings of a Windows home directory.
MOUNTED_HOME_RE="${START}(/mnt)?/[a-z]/[Uu]sers/[${NAME}]"
# Matched without regard to case; separators may be escaped (doubled).
WINDOWS_HOME_RE="(^|[^A-Za-z0-9])[a-z]:[\\/]+(users|documents and settings)[\\/]+[${NAME}]"
# RFC 5322 local parts: a dot-atom, or a quoted string. The quote that opens
# one must not follow a letter, digit, dot or quote, which keeps the text
# between two strings, as in {"a": "@scope.name"}, from matching.
DOMAIN='[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}'
ATEXT="A-Za-z0-9.!#\$%&'*+/=?^_\`{|}~-"
EMAIL_RE="[${ATEXT}]+@${DOMAIN}"
QUOTED_EMAIL_RE="(^|[^A-Za-z0-9_.\"])(\"([^\"\\]|\\\\.)+\"@${DOMAIN})"
# GitHub's web no-reply address between a pair of ' or `. Both are also
# local-part characters, so they count as quoting only as a pair, opened at the
# start of a word or after "=".
WEB_NOREPLY='noreply@github\.com'
QUOTED_NOREPLY_RE="(^|=|[^${ATEXT}])('${WEB_NOREPLY}'|\`${WEB_NOREPLY}\`)"

has_home_path() {
  local rc=1 text=${1//"$ELLIPSIS"/<}
  [[ $text =~ $UNIX_HOME_RE || $text =~ $MOUNTED_HOME_RE ]] && return 0
  shopt -s nocasematch
  [[ $text =~ $WINDOWS_HOME_RE ]] && rc=0
  shopt -u nocasematch
  return $rc
}

allowed_email() {
  local rc=1
  shopt -s nocasematch
  if [[ $1 == noreply@github.com || $1 == *@users.noreply.github.com ||
    $1 =~ [@.]example\.(com|net|org)$ ||
    $1 =~ [@.](test|example|invalid|localhost)$ ]]; then
    rc=0
  fi
  shopt -u nocasematch
  return $rc
}

# A whole author or committer address that GitHub hides the real one behind.
noreply_email() {
  local rc=1
  shopt -s nocasematch
  [[ $1 =~ ^${WEB_NOREPLY}$ || $1 =~ ^[^@[:space:]]+@users\.noreply\.github\.com$ ]] &&
    rc=0
  shopt -u nocasematch
  return $rc
}

# Whether NAME is the one that goes with ADDRESS: the login in a GitHub
# no-reply address, or "GitHub" for a committer with the web no-reply address.
# expected_name ROLE ADDRESS NAME
expected_name() {
  local login=
  noreply_email "$2" || return 1
  shopt -s nocasematch
  if [[ $2 =~ ^${WEB_NOREPLY}$ ]]; then
    [ "$1" != committer ] || login=GitHub
  else
    login=${2%@*}
    login=${login#*+}
  fi
  shopt -u nocasematch
  [ -n "$login" ] && [ "$3" = "$login" ]
}

has_email() {
  local rest=$1 found
  # Quoted local parts first: one may itself contain something shaped like an
  # address, and its domain is the one after the closing quote.
  while [[ $rest =~ $QUOTED_EMAIL_RE ]]; do
    found=${BASH_REMATCH[2]}
    allowed_email "$found" || return 0
    rest=${rest/"$found"/ }
  done
  # Blank out the quoted no-reply address: its opening quote would otherwise be
  # read as part of the local part.
  shopt -s nocasematch
  while [[ $rest =~ $QUOTED_NOREPLY_RE ]]; do
    rest=${rest/"${BASH_REMATCH[0]}"/ }
  done
  shopt -u nocasematch
  while [[ $rest =~ $EMAIL_RE ]]; do
    found=${BASH_REMATCH[0]}
    allowed_email "$found" || return 0
    rest=${rest#*"$found"}
  done
  return 1
}

# Prints "commit<TAB>file<TAB>line<TAB>text" for every line added in range $1.
added_lines() {
  git -c core.quotePath=false log --format='%x01%H' -p -U0 --text \
    --no-color --no-ext-diff --no-textconv --no-renames \
    --src-prefix=a/ --dst-prefix=b/ --diff-merges=remerge "$1" -- |
    tr '\000' ' ' |
    awk '
      /^\001/ { commit = substr($0, 2, 12); hunk = 0; next }
      /^diff / { hunk = 0; file = ""; next }
      /^@@ / {
        split($3, range, ",")
        line = substr(range[1], 2) + 0
        hunk = 1
        next
      }
      !hunk && /^\+\+\+ / {
        file = substr($0, 5)
        sub(/\t$/, "", file)
        gsub(/^"|"$/, "", file)
        sub(/^b\//, "", file)
        next
      }
      hunk && /^\+/ {
        printf "%s\t%s\t%d\t%s\n", commit, file, line, substr($0, 2)
        line++
      }
    '
}

# Prints the exempted paths, one per line. Fails on an entry with no reason,
# naming its line but not its text, which may be a secret.
allowed_paths() {
  local head=$1 entry number=0 bad=0
  local entry_re='^(.*[^[:space:]])[[:space:]]+#[[:space:]]*[^[:space:]]'
  git cat-file -e "$head:$ALLOW_FILE" 2>/dev/null || return 0
  while IFS= read -r entry || [ -n "$entry" ]; do
    number=$((number + 1))
    [[ $entry =~ ^[[:space:]]*(#|$) ]] && continue
    if [[ $entry =~ $entry_re ]]; then
      printf '%s\n' "${BASH_REMATCH[1]}"
    else
      echo "$ALLOW_FILE:$number: the entry needs a reason: 'path # reason'." >&2
      bad=1
    fi
  done < <(git show "$head:$ALLOW_FILE")
  return $bad
}

# check_lines BASE HEAD: the path and email rules.
check_lines() {
  local base=$1 head=$2 allowed lines commit file line text found=0 rc
  allowed=$(allowed_paths "$head") || return 2
  lines=$(added_lines "$base..$head") || return 2
  # Narrow to candidate lines first: matching line by line in bash is slow.
  lines=$(printf '%s\n' "$lines" | grep -aiE '@|users|home|root|documents and settings')
  rc=$?
  [ "$rc" -le 1 ] || return 2
  while IFS= read -r text; do
    [ -n "$text" ] || continue
    commit=${text%%$'\t'*}
    text=${text#*$'\t'}
    file=${text%%$'\t'*}
    text=${text#*$'\t'}
    line=${text%%$'\t'*}
    text=${text#*$'\t'}
    printf '%s\n' "$allowed" | grep -qxF -- "$file" && continue
    # The matched text is not printed, so a log does not repeat it.
    if has_home_path "$text"; then
      echo "$file:$line: machine-specific home directory path (commit $commit)"
      found=1
    fi
    if has_email "$text"; then
      echo "$file:$line: email address (commit $commit)"
      found=1
    fi
  done <<<"$lines"
  return $found
}

# Scans one commit message with gitleaks. 0 clean, 1 a secret, 2 not scanned.
message_secret() {
  local pad out rc=0
  # gitleaks skips input that starts like a binary file, such as "MZ" or
  # "%PDF", or has such a mark further in. The marks sit at fixed offsets, so
  # the message is put after more blanks than the largest of them.
  printf -v pad '%40000s' ''
  # The output is not shown: it may repeat the message.
  out=$(gitleaks stdin --no-banner --no-color --redact --exit-code 3 \
    --config "$SELF_DIR/../../.gitleaks.toml" --ignore-gitleaks-allow \
    <<<"$pad"$'\n\n'"$1" 2>&1) || rc=$?
  if { [ "$rc" != 0 ] && [ "$rc" != 3 ]; } ||
    printf '%s\n' "$out" | grep -aE "$GITLEAKS_ERROR_RE" >/dev/null; then
    echo "gitleaks reported an error; the secret scan is not complete." >&2
    return 2
  fi
  [ "$rc" = 0 ] || return 1
}

# check_commits BASE HEAD: each commit's encoding, message and author and
# committer. Findings name the commit and the field, never the matched text.
check_commits() {
  local commits commit field role address name object headers message text
  local path email secret_rc found=0
  commits=$(git rev-list "$1..$2" --) || return 2
  for commit in $commits; do
    for field in author:a committer:c; do
      role=${field%:*}
      address=$(git log -1 --no-show-signature --format="%${field#*:}e" "$commit" --) ||
        return 2
      name=$(git log -1 --no-show-signature --format="%${field#*:}n" "$commit" --) ||
        return 2
      if ! noreply_email "$address"; then
        echo "commit ${commit:0:12}: $role email: not a GitHub no-reply address"
        found=1
      fi
      if ! expected_name "$role" "$address" "$name"; then
        echo "commit ${commit:0:12}: $role name: not the login in the no-reply address"
        found=1
      fi
    done
    # The raw object, so that a NUL byte does not cut the message short. The
    # headers end at the first empty line.
    object=$(git cat-file commit "$commit" | tr '\000' ' ') || return 2
    # git decodes a message by its encoding header, so its bytes may not show
    # what it says. Only UTF-8 is read as it is.
    # Every command here reads all of its input: one that stopped early would
    # fail the pipeline on a long message, and pipefail would hide the finding.
    headers=$(printf '%s\n' "$object" | sed -n '1,/^$/p') || return 2
    if printf '%s\n' "$headers" | grep '^encoding ' |
      grep -viE '^encoding utf-?8$' >/dev/null; then
      echo "commit ${commit:0:12}: encoding: not UTF-8"
      found=1
    fi
    message=$(printf '%s\n' "$object" | sed '1,/^$/d') || return 2
    path=0 email=0
    while IFS= read -r text; do
      has_home_path "$text" && path=1
      has_email "$text" && email=1
    done <<<"$message"
    if [ "$path" = 1 ]; then
      echo "commit ${commit:0:12}: message: machine-specific home directory path"
      found=1
    fi
    if [ "$email" = 1 ]; then
      echo "commit ${commit:0:12}: message: email address"
      found=1
    fi
    secret_rc=0
    if [ "${#message}" -gt "$MAX_MESSAGE" ]; then
      echo "commit ${commit:0:12}: message: longer than $MAX_MESSAGE bytes, so not scanned for secrets"
      found=1
    else
      message_secret "$message" || secret_rc=$?
    fi
    [ "$secret_rc" -le 1 ] || return 2
    if [ "$secret_rc" = 1 ]; then
      echo "commit ${commit:0:12}: message: secret"
      found=1
    fi
  done
  return $found
}

# gitleaks always reads a .gitleaksignore at the root of the tree it scans, and
# no flag turns that off, so there must be none. check_ignore_file HEAD
check_ignore_file() {
  local file=.gitleaksignore
  [ -e "$file" ] || [ -L "$file" ] || git cat-file -e "$1:$file" 2>/dev/null ||
    return 0
  echo "$file: not allowed: gitleaks would skip the findings it lists. Delete it."
  return 1
}

# check_secrets BASE HEAD
check_secrets() {
  local out rc=0
  # --text: without it git, and so gitleaks, skips binary files and files
  # marked -diff.
  out=$(gitleaks git --no-banner --no-color --redact --verbose \
    --config "$SELF_DIR/../../.gitleaks.toml" --ignore-gitleaks-allow \
    --log-opts="--diff-merges=remerge --text $1..$2" . 2>&1) || rc=1
  # Author and Email are dropped from the report for the same reason.
  printf '%s\n' "$out" | sed -E '/^(Author|Email):/d'
  # gitleaks exits 0 when its git command fails; only its log says so.
  if printf '%s\n' "$out" | grep -aqE "$GITLEAKS_ERROR_RE"; then
    echo "gitleaks reported an error; the secret scan is not complete." >&2
    return 2
  fi
  return $rc
}

check() {
  local base head top octopus secrets_rc=0 lines_rc=0 commits_rc=0
  local ignore_rc=0
  top=$(git rev-parse --show-toplevel) || return 2
  cd "$top" || return 2
  # Resolve first: gitleaks must never be handed a range git cannot read.
  base=$(git rev-parse --verify --quiet "$1^{commit}") || {
    echo "Unknown base revision '$1'." >&2
    return 2
  }
  head=$(git rev-parse --verify --quiet "$2^{commit}") || {
    echo "Unknown head revision '$2'." >&2
    return 2
  }
  # git shows no remerge diff for a merge of more than two parents.
  octopus=$(git rev-list --min-parents=3 "$base..$head") || return 2
  if [ -n "$octopus" ]; then
    echo "Cannot check a merge of more than two parents: $octopus" >&2
    return 2
  fi
  if ! command -v gitleaks >/dev/null; then
    echo "gitleaks is not on PATH; see CONTRIBUTING.md." >&2
    return 2
  fi
  check_ignore_file "$head" || ignore_rc=1
  check_lines "$base" "$head" || lines_rc=$?
  [ "$lines_rc" -le 1 ] || return 2
  check_commits "$base" "$head" || commits_rc=$?
  [ "$commits_rc" -le 1 ] || return 2
  check_secrets "$base" "$head" || secrets_rc=$?
  [ "$secrets_rc" -le 1 ] || return 2
  if [ "$secrets_rc" != 0 ] || [ "$lines_rc" != 0 ] || [ "$commits_rc" != 0 ]; then
    echo "Remove it from every commit of the branch (a later commit does not remove it from history)."
    echo "A secret that was pushed must also be revoked."
    return 1
  fi
  [ "$ignore_rc" = 0 ] || return 1
  echo "Repo check passed."
}

# SELF_DIR is overridden in a subshell on purpose, to make gitleaks fail.
# shellcheck disable=SC2030,SC2031
self_test() {
  local fails=0 u h r d w lw at token step
  command -v gitleaks >/dev/null || {
    echo "The self-test needs gitleaks on PATH; see CONTRIBUTING.md." >&2
    return 2
  }
  root=$(mktemp -d "${TMPDIR:-/tmp}/check-repo.XXXXXX") || return 2
  trap 'rm -rf "$root"' EXIT
  export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
  export GIT_AUTHOR_NAME=test GIT_AUTHOR_EMAIL=test@users.noreply.github.com
  export GIT_COMMITTER_NAME=test GIT_COMMITTER_EMAIL=test@users.noreply.github.com

  # Assembled here so that this file does not trip the check.
  u=/Users h=/home r=/root d=c w='C:' lw='c:' at=@
  token=ghp_
  token+=aB3dE6gH9jK2mN5pQ8sT1vW4yZ7cF0hJ3lM6

  fresh() { # a repository with one base commit, tagged "base"
    # shellcheck disable=SC2015 # C is broken, which exits: it runs only when a step fails
    cd "$root" && mkdir "$1" && cd "$1" && git init -q -b main . &&
      printf 'one\ntwo\n' >file.txt &&
      commit base && git tag base || broken "$1"
  }
  broken() { echo "FAIL: could not set up $1" >&2 && exit 2; }
  # shellcheck disable=SC2015 # C is broken, which exits: it runs only when a step fails
  commit() { git add -A && git commit -q --allow-empty -m "$1" || broken "$1"; }
  add() { printf '%s\n' "$1" >>file.txt && commit add; }
  expect() { # expect STATUS NAME [OUTPUT-SUBSTRING] [BASE]
    local out rc=0
    out=$(check "${4:-base}" HEAD 2>&1) || rc=$?
    if [ "$rc" != "$1" ] || [[ $out != *"${3:-}"* ]]; then
      echo "FAIL: $2 (exit $rc, wanted $1)"
      printf '%s\n' "$out" | sed 's/^/    /'
      fails=$((fails + 1))
    else
      echo "ok:   $2"
    fi
  }
  n=0
  t() { # t STATUS NAME LINE: one commit appending LINE
    n=$((n + 1))
    fresh "case$n" && add "$3" && expect "$1" "$2"
  }

  # Secrets.
  t 1 "secret" "value $token"
  t 0 "token prefix alone is not a secret" "value ghp_example"

  # Home directory paths.
  t 1 "macOS home" "see $u/alice/data"
  t 0 "macOS placeholder" "see $u/<name>/data"
  t 1 "Linux home" "dir=$h/alice"
  t 0 "variable home" "dir=\$HOME/data and ~/data"
  t 0 "home in a web address" "https://example.com$h/alice"
  t 0 "home in a relative path" "src$h/alice"
  t 1 "file URL" "file://$h/alice/x"
  t 1 "compiler flag" "cc -I$h/alice/include"
  t 1 "root home" "key in $r/.config"
  t 0 "root as a directory name" "the /rootfs/etc tree"
  t 1 "Windows home" "$w\\Users\\alice\\data"
  t 0 "Windows system directory" "$w\\Windows\\System32"
  t 1 "Windows home, escaped, lower case" "\"$lw\\\\users\\\\alice\""
  t 1 "Windows home, forward slashes" "$w/Users/alice"
  t 1 "Git Bash home" "cd /$d$u/alice"
  t 1 "WSL home" "cd /mnt/$d$u/alice"
  # Non-ASCII user names. "…" stands for a left-out name.
  t 1 "macOS home, non-ASCII name" "see $u/测试/data"
  t 1 "Linux home, non-ASCII name" "dir=$h/élodie"
  t 1 "root home, non-ASCII entry" "key in $r/测试"
  t 1 "Windows home, non-ASCII name" "$w\\Users\\测试\\Pictures\\frame.fits"
  t 1 "Git Bash home, non-ASCII name" "cd /$d$u/测试"
  t 1 "WSL home, non-ASCII name" "cd /mnt/$d$u/Élodie"
  t 0 "ellipsis placeholders" "$u/… $h/… $r/… $w\\Users\\… /mnt/$d$u/…"
  t 0 "non-ASCII name in a relative path" "src$h/测试"
  t 0 "Windows placeholder" "$w\\Users\\<名前> and $w\\Users\\%USERNAME%"

  # Email addresses.
  t 1 "email address" "mail alice${at}mail.com"
  t 0 "at sign without an address" "uses: actions/checkout${at}v4.2.2"
  t 0 "GitHub no-reply" "1+alice${at}users.noreply.github.com"
  t 0 "GitHub web no-reply" "noreply${at}github.com"
  t 1 "other github.com address" "alice${at}github.com"
  t 0 "example domains" "a${at}example.com b${at}mail.example.org c${at}EXAMPLE.NET d${at}host.example"
  t 0 "reserved top-level domains" "a${at}host.test b${at}host.invalid c${at}host.localhost"
  t 1 "look-alike of a reserved top-level domain" "alice${at}host.testing"
  t 1 "reserved name before a real domain" "alice${at}test.mail.io"
  t 1 "look-alike of an example domain" "alice${at}myexample.com"
  t 1 "example domain as a prefix" "alice${at}example.com.mail.io"
  t 1 "real address after an example one" "a${at}example.com, alice${at}mail.com"
  # RFC 5322 local parts: punctuation and quoted strings.
  for c in '!' '#' '$' '%' '&' "'" '*' '+' '-' '/' '=' '?' '^' '_' '`' '{' '|' '}' '~' '.'; do
    t 1 "local part ending in $c" "ops$c${at}mail.com"
  done
  t 0 "punctuated local parts, reserved domain" "ops!${at}example.com a{b}~${at}host.test"
  t 1 "quoted local part" "\"contact\"${at}mail.com"
  t 1 "quoted local part with a space and an escape" "to <\"a \\\" b\"${at}mail.com>"
  t 0 "quoted local part, reserved domain" "\"contact\"${at}example.com"
  t 0 "quoted local part with an escape, reserved domain" "<\"a \\\" b\"${at}example.com>"
  t 0 "at sign inside a quoted local part, reserved domain" "\"a${at}mail.com\"${at}example.com"
  t 1 "quoted address after an exempt one" "\"a\"${at}example.com, \"b\"${at}mail.com"
  t 0 "quoted strings around a scoped name" "{\"a\": \"${at}babel.core\"}"
  t 0 "quoted GitHub web no-reply" "email='noreply${at}github.com' \`noreply${at}github.com\`"
  t 1 "longer local part ending in noreply" "ops!noreply${at}github.com"
  t 1 "noreply after = is another mailbox" "ops=noreply${at}github.com"
  t 1 "noreply after * is another mailbox" "*noreply${at}github.com"
  t 1 "unpaired quote before noreply" "'noreply${at}github.com"
  t 1 "quotes inside a longer local part" "ops'noreply${at}github.com'"
  t 1 "longer local part before a quoted no-reply" "ops'noreply${at}github.com' 'noreply${at}github.com'"
  t 0 "delimited GitHub web no-reply" "<noreply${at}github.com> mailto:noreply${at}github.com \"noreply${at}github.com\" ('NoReply${at}GitHub.com')"

  # Where the finding is reported.
  fresh where && add "x $u/alice" &&
    expect 1 "file and line are printed" "file.txt:3: machine-specific"
  fresh spaces && mkdir "a dir" && echo "alice${at}mail.com" >"a dir/b.txt" && commit add &&
    expect 1 "path with a space" "a dir/b.txt:1: email"
  fresh plus && add "++ $u/alice" && expect 1 "added line that looks like a header"
  fresh binary && printf 'a\000b %s/alice\n' "$u" >image.fits && commit add &&
    expect 1 "binary file" "image.fits:1:"

  # Only added lines, in every commit.
  fresh old && add "x $u/alice" && git tag -f base >/dev/null && add three &&
    expect 0 "line already in the base"
  fresh removed && add "x $u/alice" && git tag -f base >/dev/null &&
    printf 'one\ntwo\n' >file.txt && commit remove && expect 0 "removed line"
  fresh history && add "x $u/alice" && printf 'one\ntwo\n' >file.txt && commit remove &&
    expect 1 "path added, then removed" "file.txt:3:"
  fresh leaked && add "value $token" && printf 'one\ntwo\n' >file.txt && commit remove &&
    expect 1 "secret added, then removed"

  fresh binsecret && printf 'a\000b\nvalue %s\n' "$token" >image.fits && commit add &&
    expect 1 "secret in a binary file"
  fresh nodiff && echo '*.dat -diff' >.gitattributes && echo "value $token" >x.dat &&
    commit add && expect 1 "secret in a file marked -diff"

  # Merges: only what the merge itself adds.
  merge_setup() { # main gains a line the branch does not have
    # shellcheck disable=SC2015 # C is broken, which exits: it runs only when a step fails
    fresh "$1" && git checkout -q -b topic && echo topic >topic.txt && commit topic &&
      git checkout -q main && echo "$2" >main.txt && commit main &&
      git tag -f base >/dev/null && git checkout -q topic &&
      git merge -q --no-ff --no-commit main >/dev/null 2>&1 || broken "$1"
  }
  merge_setup clean "x $u/alice" && git commit -q -m merge &&
    expect 0 "merging the base adds nothing"
  merge_setup evil fine && echo "x $u/alice" >>topic.txt && commit merge &&
    expect 1 "path added in a merge commit" "topic.txt:2:"
  merge_setup evilsecret fine && echo "value $token" >>topic.txt && commit merge &&
    expect 1 "secret added in a merge commit"

  # Allowlist.
  allow() { mkdir -p .github && printf '%s\n' "$1" >"$ALLOW_FILE" && commit allow; }
  fresh allowed && add "x $u/alice" && allow "file.txt # sample input" &&
    expect 0 "allowlisted path"
  fresh other && add "x $u/alice" && allow "file.tx # sample input" &&
    expect 1 "allowlist matches whole paths only"
  fresh noreason && add fine && allow "file.txt" && expect 2 "allowlist entry without a reason"
  fresh emptyreason && add fine && allow "file.txt #" && expect 2 "allowlist entry with an empty reason"
  # A rejected entry may itself be a secret, so it is named by line only.
  fresh noecho && add fine && allow $'# comment\n\n'"$token" && {
    rc=0
    out=$(check base HEAD 2>&1) || rc=$?
    if [ "$rc" = 2 ] && [[ $out == *"$ALLOW_FILE:3: "* && $out != *"$token"* ]]; then
      echo "ok:   rejected allowlist entry is not echoed"
    else
      # The output is left out: it may hold the entry.
      echo "FAIL: rejected allowlist entry is not echoed (exit $rc, wanted 2)"
      fails=$((fails + 1))
    fi
  }
  fresh stillsecret && add "value $token" && allow "file.txt # sample input" &&
    expect 1 "allowlist does not exempt a secret"

  # gitleaks' own suppressions are off.
  t 1 "secret with a gitleaks:allow comment" "value $token # gitleaks:allow"
  ignore() { # silence the secret that the latest commit added to file.txt
    echo "$(git rev-parse HEAD):file.txt:github-pat:3" >.gitleaksignore
  }
  fresh ignored && add "value $token" && ignore && commit ignore &&
    expect 1 "secret listed in a committed .gitleaksignore" ".gitleaksignore: not allowed"
  fresh untracked && add "value $token" && ignore &&
    expect 1 "secret listed in an untracked .gitleaksignore" ".gitleaksignore: not allowed"
  fresh emptyignore && : >.gitleaksignore && commit ignore &&
    expect 1 "adding .gitleaksignore fails by itself" ".gitleaksignore: not allowed"
  fresh headignore && : >.gitleaksignore && commit ignore && rm .gitleaksignore &&
    expect 1 ".gitleaksignore in HEAD but not on disk" ".gitleaksignore: not allowed"

  # Commit messages and the author and committer fields.
  unprinted() { # unprinted NAME FINDING MATCH: fails without printing MATCH
    local out rc=0
    out=$(check base HEAD 2>&1) || rc=$?
    if [ "$rc" = 1 ] && [[ $out == *"$2"* && $out != *"$3"* ]]; then
      echo "ok:   $1"
    else
      # The output is left out: it may hold the match.
      echo "FAIL: $1 (exit $rc, wanted 1 and '$2', without the match)"
      fails=$((fails + 1))
    fi
  }
  # The short ID of HEAD, as findings name it.
  id() { git rev-parse HEAD | cut -c1-12; }

  fresh author && GIT_AUTHOR_EMAIL="alice${at}mail.com" commit add &&
    unprinted "personal author address" \
      "commit $(id): author email: not a GitHub no-reply address" alice
  fresh committer && GIT_COMMITTER_EMAIL="alice${at}mail.com" commit add &&
    unprinted "personal committer address" \
      "commit $(id): committer email: not a GitHub no-reply address" alice
  fresh trailer && commit $'add\n\nReviewed-by: Someone <alice'"${at}mail.com>" &&
    unprinted "personal address in a message trailer" \
      "commit $(id): message: email address" alice
  fresh subject && commit "ask alice${at}mail.com" &&
    unprinted "personal address in a message subject" \
      "commit $(id): message: email address" alice
  fresh msgpath && commit $'add\n\nCopied from '"$u/alice/data" &&
    unprinted "home path in a message" \
      "commit $(id): message: machine-specific home directory path" alice
  fresh msgwindows && commit "$w\\Users\\alice" &&
    unprinted "Windows home path in a message" \
      "commit $(id): message: machine-specific home directory path" alice
  # git commit refuses a NUL byte; a commit object written by hand can hold one.
  # shellcheck disable=SC2015 # C is broken, which exits: it runs only when a step fails
  fresh msgnul && {
    nul=$({
      git cat-file commit HEAD | sed '/^$/,$d'
      printf '\nadd\000 %s/alice\n' "$u"
    } | git hash-object -t commit -w --stdin --literally) &&
      git reset -q --soft "$nul" || broken msgnul
    unprinted "home path after a NUL byte in a message" \
      "message: machine-specific home directory path" alice
  }

  # git decodes a message by its encoding header, so the bytes alone could hide
  # an address: in UTF-7, "+AEA-" is an at sign.
  fresh utf7 &&
    git -c i18n.commitEncoding=UTF-7 commit -q --allow-empty \
      -m 'contact alice+AEA-mail.com' &&
    unprinted "message in another encoding" \
      "commit $(id): encoding: not UTF-8" alice
  # Larger than a pipe's buffer: no reader of the commit may stop early.
  fresh longmsg && {
    awk 'BEGIN { print "add\n"; for (i = 0; i < 20000; i++) print "filler line" }' |
      git -c i18n.commitEncoding=ISO-8859-1 commit -q --allow-empty -F - ||
      broken longmsg
    expect 1 "other encoding on a long message" "encoding: not UTF-8"
  }
  # git writes no header for UTF-8, so these commit objects are written by hand.
  encoded() { # encoded STATUS NAME ENCODING: one commit with this header
    local object
    n=$((n + 1))
    # shellcheck disable=SC2015 # C is broken, which exits: it runs only when a step fails
    fresh "case$n" && add fine && object=$({
      git cat-file commit HEAD | sed '/^$/,$d'
      printf 'encoding %s\n\nadd\n' "$3"
    } | git hash-object -t commit -w --stdin) &&
      git reset -q --soft "$object" || broken "$2"
    expect "$1" "$2"
  }
  encoded 0 "UTF-8 encoding header" UTF-8
  encoded 0 "utf8 encoding header" utf8
  encoded 1 "other encoding header" ISO-8859-1
  # Only a GitHub no-reply address passes as author or committer.
  identity() { # identity STATUS NAME ADDRESS [AUTHOR-NAME [OUTPUT-SUBSTRING]]
    n=$((n + 1))
    fresh "case$n" && GIT_AUTHOR_NAME=${4-test} GIT_AUTHOR_EMAIL=$3 commit add &&
      expect "$1" "$2" "${5:-}"
  }
  identity 0 "no-reply author with a clean message" "1+alice${at}users.noreply.github.com" alice
  identity 0 "no-reply author without an ID" "alice${at}users.noreply.github.com" alice
  identity 0 "no-reply domain in another case" "1+alice${at}Users.NoReply.GitHub.com" alice
  identity 1 "reserved example address as author" "alice${at}example.com" alice "author email"
  identity 1 "other github.com address as author" "alice${at}github.com" alice "author email"
  identity 1 "look-alike of the no-reply domain" \
    "alice${at}users.noreply.github.com.mail.io" alice "author email"
  identity 1 "address before a no-reply one" \
    "alice${at}mail.com,1${at}users.noreply.github.com" alice "author email"
  identity 1 "author without an address" "alice" alice "author email"

  # The name must be the login in the no-reply address. The names that fail
  # here stand for a person's name, which must not be printed.
  misnamed() { # misnamed NAME FIELD ROLE-NAME ADDRESS: ROLE is AUTHOR or COMMITTER
    local role
    role=$(printf '%s' "$2" | tr '[:lower:]' '[:upper:]')
    n=$((n + 1))
    fresh "case$n" &&
      export "GIT_${role}_NAME=$3" "GIT_${role}_EMAIL=$4" && commit add &&
      unprinted "$1" "commit $(id): $2 name: not the login" "$3"
    export GIT_AUTHOR_NAME=test GIT_AUTHOR_EMAIL=test@users.noreply.github.com
    export GIT_COMMITTER_NAME=test GIT_COMMITTER_EMAIL=test@users.noreply.github.com
  }
  for role in author committer; do
    misnamed "$role name that is not the login" "$role" "Alice Liddell" \
      "1+alice${at}users.noreply.github.com"
    misnamed "$role name, address without an ID" "$role" "Alice Liddell" \
      "alice${at}users.noreply.github.com"
    misnamed "$role name that differs from the login in case" "$role" "Alice" \
      "1+alice${at}users.noreply.github.com"
    misnamed "$role name that holds the login" "$role" "alice Liddell" \
      "1+alice${at}users.noreply.github.com"
    misnamed "$role name that is the whole local part" "$role" "1+alice" \
      "1+alice${at}users.noreply.github.com"
    misnamed "$role name GitHub with a user's address" "$role" "GitHub" \
      "1+alice${at}users.noreply.github.com"
    misnamed "$role name noreply with the web address" "$role" "noreply" \
      "noreply${at}github.com"
  done
  misnamed "author name GitHub with the web address" author "GitHub" "noreply${at}github.com"
  misnamed "other committer name with the web address" committer "Alice Liddell" \
    "noreply${at}github.com"
  # A pattern in the login is compared as text.
  misnamed "name matching the login only as a pattern" author "someb" \
    "1+some[bot]${at}users.noreply.github.com"

  bot="1+some[bot]${at}users.noreply.github.com"
  fresh botcommit &&
    GIT_AUTHOR_NAME='some[bot]' GIT_AUTHOR_EMAIL=$bot \
      GIT_COMMITTER_NAME='some[bot]' GIT_COMMITTER_EMAIL=$bot commit add &&
    expect 0 "bot account with its no-reply address"
  fresh webmerge &&
    GIT_COMMITTER_NAME=GitHub GIT_COMMITTER_EMAIL="noreply${at}github.com" commit add &&
    expect 0 "web no-reply committer named GitHub"
  fresh oldname && GIT_AUTHOR_NAME="Alice Liddell" commit add && git tag -f base >/dev/null &&
    add three && expect 0 "name in a commit already in the base"

  # Secrets in messages, found with the rules used on added lines.
  secret_message() { # secret_message NAME MESSAGE
    n=$((n + 1))
    fresh "case$n" && commit "$2" &&
      unprinted "$1" "commit $(id): message: secret" "$token"
  }
  secret_message "secret in a message subject" "use $token"
  secret_message "secret in a message body" $'add\n\nvalue '"$token"
  secret_message "secret in a message with a gitleaks:allow comment" \
    "value $token # gitleaks:allow"
  # gitleaks skips input that starts like a binary file.
  secret_message "secret in a message starting like a program" "MZ $token"
  secret_message "secret in a message starting like a PDF" "%PDF $token"
  secret_message "secret in a message looking like a tar archive" \
    "$(printf '%0257d' 0)ustar"$'\n\n'"$token"
  # The furthest mark found: a disc image's, 32769 bytes in.
  secret_message "secret in a message looking like a disc image" \
    "$(printf '%032769d' 0)CD001"$'\n\n'"$token"
  # gitleaks reads in fragments and misses a secret split between two, so a
  # message too long to be read in one is rejected.
  filler() { printf "%0$1d" 0 | tr 0 x; }
  fresh msgsplit && commit "$(filler 84987) $token" &&
    unprinted "secret across a gitleaks fragment boundary" \
      "commit $(id): message: longer than 50000 bytes" "$token"
  secret_message "secret at the end of the longest message" \
    "$(filler $((49999 - ${#token}))) $token"
  fresh msglongest && commit "$(filler 50000)" && expect 0 "longest message"
  fresh msgtoolong && commit "$(filler 50001)" &&
    expect 1 "message one byte too long" "message: longer than 50000 bytes"
  fresh msgearlier && commit "use $token" && add three &&
    expect 1 "secret in an earlier commit's message" "message: secret"
  fresh msgold && commit "use $token" && git tag -f base >/dev/null && add three &&
    expect 0 "secret in a message already in the base"
  fresh msgprefix && commit "the ghp_ prefix alone" &&
    expect 0 "token prefix alone in a message"
  fresh msgallow && commit "use $token" && allow "file.txt # sample input" &&
    expect 1 "allowlist does not exempt a secret in a message" "message: secret"
  fresh msgerror && commit fine && {
    rc=0
    (SELF_DIR=$root/nosuch/a/b && check_commits base HEAD) >/dev/null 2>&1 || rc=$?
    if [ "$rc" = 2 ]; then
      echo "ok:   gitleaks failure during the message scan"
    else
      echo "FAIL: gitleaks failure during the message scan (exit $rc, wanted 2)"
      fails=$((fails + 1))
    fi
  }

  t 0 "clean commit" "fine"
  fresh msgexempt &&
    commit $'add\n\nSigned-off-by: a <1+a'"${at}users.noreply.github.com>"$'\nCc: b'"${at}example.com" &&
    expect 0 "exempt addresses in a message"

  # Every commit in the range, merges included, and none of the base's.
  fresh earlier && GIT_AUTHOR_EMAIL="alice${at}mail.com" commit add && add three &&
    expect 1 "address in an earlier commit" "author email"
  fresh oldmeta &&
    GIT_AUTHOR_EMAIL="alice${at}mail.com" commit "see $u/alice" &&
    git tag -f base >/dev/null && add three && expect 0 "commit already in the base"
  merge_setup mergemsg fine && git commit -q -m "merge $u/alice" &&
    unprinted "home path in a merge message" \
      "commit $(id): message: machine-specific home directory path" alice
  fresh allowmeta && commit "see $u/alice" && allow "file.txt # sample input" &&
    expect 1 "allowlist does not exempt a message" "message: machine-specific"

  # CI runs the base commit's script and configuration. This runs the step from
  # the workflow against a head that rewrites both to pass everything.
  step=$(awk '
    /^      - / { named = /name: Check added lines, commit messages and author fields$/; run = 0 }
    named && /^        run: \|$/ { run = 1; next }
    run && /^          / { print substr($0, 11) }
  ' "$SELF_DIR/../workflows/ci.yml")
  from_base() { # from_base STATUS NAME [OUTPUT-SUBSTRING...]
    local want=$1 name=$2 out rc=0 part missing=0
    shift 2
    out=$(BASE=$(git rev-parse base) HEAD=$(git rev-parse HEAD) RUNNER_TEMP=$root \
      bash -e -c "$step" 2>&1) || rc=$?
    for part in "$@"; do [[ $out == *"$part"* ]] || missing=1; done
    if [ -z "$step" ] || [ "$rc" != "$want" ] || [ "$missing" = 1 ]; then
      echo "FAIL: $name (exit $rc, wanted $want)"
      printf '%s\n' "$out" | sed 's/^/    /'
      fails=$((fails + 1))
    else
      echo "ok:   $name"
    fi
  }
  committed() { # a repository whose base holds the check itself
    # shellcheck disable=SC2015 # C is broken, which exits: it runs only when a step fails
    fresh "$1" && mkdir -p .github/scripts &&
      cp "$SELF_DIR/check-repo.sh" .github/scripts/ &&
      cp "$SELF_DIR/../../.gitleaks.toml" . && commit check &&
      git tag -f base >/dev/null || broken "$1"
  }
  weaken() {
    printf '#!/usr/bin/env bash\nexit 0\n' >.github/scripts/check-repo.sh
    printf '[extend]\nuseDefault = true\n[allowlist]\npaths = [".*"]\n' >.gitleaks.toml
    commit weaken
  }
  committed tampered && weaken && add "value $token" && add "x $u/alice" &&
    from_base 1 "a head that rewrites the check still fails" \
      "RuleID" "file.txt:4: machine-specific"
  committed harmless && add fine &&
    from_base 0 "the base's check passes a clean head" "Repo check passed."

  # The check fails closed.
  fresh badbase && expect 2 "unknown base" "Unknown base" nosuch
  # gitleaks exits 0 when its git command fails, here on an unreadable range.
  fresh giterror && {
    rc=0
    check_secrets nosuch HEAD >/dev/null 2>&1 || rc=$?
    if [ "$rc" = 2 ]; then
      echo "ok:   git failure during the secret scan"
    else
      echo "FAIL: git failure during the secret scan (exit $rc, wanted 2)"
      fails=$((fails + 1))
    fi
  }

  if [ "$fails" != 0 ]; then
    echo "$fails self-test case(s) failed."
    return 1
  fi
  echo "All self-test cases passed."
}

case ${1:-} in
  --self-test) self_test ;;
  *) check "${1:-origin/main}" "${2:-HEAD}" ;;
esac
