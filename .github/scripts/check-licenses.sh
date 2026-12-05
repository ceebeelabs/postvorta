#!/usr/bin/env bash
# Checks that every dependency's license is accepted by deny.toml, using
# cargo-deny (see CONTRIBUTING.md for the version to install).
#
# Usage:
#   check-licenses.sh              check the workspace
#   check-licenses.sh --self-test  offline test against generated packages
#
# Exit status: 0 clean, nonzero if a license is rejected or the check could
# not run.
set -u -o pipefail

REPO_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd) || exit 2

command -v cargo-deny >/dev/null || {
  echo "The license check needs cargo-deny; see CONTRIBUTING.md." >&2
  exit 2
}

# deny DIR [CARGO-DENY OPTION...]: check the licenses of the package or
# workspace in DIR against the repository's deny.toml.
deny() {
  local dir=$1
  shift
  # Not "cargo deny": cargo would take a copy in its own bin folder over the
  # one first on PATH, when that folder is not on PATH.
  cargo-deny --manifest-path "$dir/Cargo.toml" --config "$REPO_ROOT/deny.toml" \
    "$@" check licenses
}

# package DIR NAME LICENSE: a package with no code. An empty LICENSE leaves the
# field out.
package() {
  mkdir -p "$1/src" && : >"$1/src/lib.rs" || exit 2
  {
    printf '[package]\nname = "%s"\nversion = "0.0.0"\nedition = "2024"\n' "$2"
    [ -z "$3" ] || printf 'license = "%s"\n' "$3"
  } >"$1/Cargo.toml"
}

# fixture DIR LICENSE-OF-DEPENDENCY SECTION: an accepted workspace in DIR/root
# with one path dependency, listed under SECTION. The dependency lies outside
# the workspace's folder: inside it, cargo would make it a member, and the
# case would not test how a dependency is treated.
fixture() {
  package "$1/root" root "MIT OR Apache-2.0"
  package "$1/dep" dep "$2"
  printf '\n[%s]\ndep = { path = "../dep" }\n\n[workspace]\n' "$3" >>"$1/root/Cargo.toml"
}

self_test() {
  local fails=0 name license section want out got
  tmp=$(mktemp -d "${TMPDIR:-/tmp}/check-licenses.XXXXXX") || return 2
  trap 'rm -rf "$tmp"' EXIT

  # name | license of the dependency | section | expected result
  while IFS='|' read -r name license section want; do
    fixture "$tmp/$name" "$license" "$section"
    if out=$(deny "$tmp/$name/root" --offline 2>&1); then
      got=accept
    # Only a license finding counts as a rejection, not a check that broke.
    elif grep -qE '^error\[(rejected|unlicensed)\]' <<<"$out"; then
      got=reject
    else
      got=error
    fi
    if [ "$got" = "$want" ]; then
      echo "ok: $name: $got"
    else
      echo "FAIL: $name: expected $want, got $got"
      printf '%s\n' "$out"
      fails=$((fails + 1))
    fi
  done <<'CASES'
mit|MIT|dependencies|accept
either|GPL-3.0-only OR MIT|dependencies|accept
gpl|GPL-3.0-only|dependencies|reject
lgpl|LGPL-2.1-or-later|dependencies|reject
both|MIT AND GPL-3.0-only|dependencies|reject
unlisted|MPL-2.0|dependencies|reject
unlicensed||dependencies|reject
dev-gpl|GPL-3.0-only|dev-dependencies|reject
build-gpl|GPL-3.0-only|build-dependencies|reject
other-target-gpl|GPL-3.0-only|target.'cfg(windows)'.dependencies|reject
CASES

  if [ "$fails" != 0 ]; then
    echo "$fails self-test case(s) failed."
    return 1
  fi
  echo "All self-test cases passed."
}

case ${1-} in
  --self-test) self_test ;;
  "") deny "$REPO_ROOT" --locked ;;
  *)
    echo "Usage: check-licenses.sh [--self-test]" >&2
    exit 2
    ;;
esac
