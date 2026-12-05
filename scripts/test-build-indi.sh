#!/usr/bin/env bash
# Offline tests of build-indi.sh. Every outside tool is a stand-in, so nothing
# is downloaded or compiled: this checks the script's own decisions and the
# commands it issues, not that INDI builds.
#
# The assertion helpers are called through "check", which shellcheck cannot see.
# shellcheck disable=SC2317,SC2329
set -u

script=$(cd "$(dirname "$0")" && pwd)/build-indi.sh
bash_path=$(command -v bash)
tmp=${TMPDIR:-/tmp}
root=$(mktemp -d "${tmp%/}/build-indi-test.XXXXXX") || exit 1
trap 'rm -rf "$root"' EXIT

core=ac03943d4cb5c54c8e87f07c3e560c788f8891a3
drivers=69c258c96626728703cc781c081c58346a9342fb
other=0000000000000000000000000000000000000000

bin=$root/bin
mkdir "$bin"
for tool in awk cat getconf grep mkdir paste sed sort; do
  ln -s "$(command -v "$tool")" "$bin/$tool"
done

# stand_in NAME: a command on the restricted PATH, its body on stdin.
stand_in() {
  { echo "#!$bash_path"; cat; } >"$bin/$1"
  chmod +x "$bin/$1"
}

stand_in uname <<'EOF'
case $1 in -s) echo "${FAKE_SYSTEM:-Darwin}" ;; -m) echo "${FAKE_MACHINE:-arm64}" ;; esac
EOF
for tool in xcode-select make pkg-config; do
  stand_in "$tool" <<'EOF'
exit 0
EOF
done
for tool in sudo brew; do
  stand_in "$tool" <<'EOF'
echo "${0##*/} $*" >>"$LOG"
exit 1
EOF
done
stand_in git <<EOF
echo "git \$*" >>"\$LOG"
if [ "\$1" = clone ]; then
  mkdir -p "\${!#}"
  exit 0
fi
case "\$2 \$3 \${5:-}" in
  */indi\ rev-parse\ refs/tags/*) echo "\${FAKE_CORE_TAG:-$core}" ;;
  */indi\ rev-parse\ HEAD) echo "\${FAKE_CORE_HEAD:-$core}" ;;
  */indi-3rdparty\ rev-parse\ refs/tags/*) echo "\${FAKE_DRIVERS_TAG:-$drivers}" ;;
  */indi-3rdparty\ rev-parse\ HEAD) echo "\${FAKE_DRIVERS_HEAD:-$drivers}" ;;
  *\ status\ *) printf '%s' "\${FAKE_CHANGES:-}" ;;
  *) exit 1 ;;
esac
EOF
stand_in cmake <<'EOF'
echo "cmake $* [TMPDIR=${TMPDIR:-} DESTDIR=${DESTDIR:-}]" >>"$LOG"
case $1 in
  -S)
    mkdir -p "$4"
    for arg; do
      case $arg in -DCMAKE_INSTALL_PREFIX=*) echo "${arg#*=}" >"$4/prefix" ;; esac
    done
    ;;
  --install)
    prefix=$(cat "$2/prefix")
    mkdir -p "$prefix/include/libindi" "$prefix/share/indi"
    case ${2##*/} in
      indi-core)
        echo '#define INDI_VERSION "2.2.6"' >"$prefix/include/libindi/indiversion.h"
        echo "$prefix/bin/indiserver" >"$2/install_manifest.txt"
        ;;
      indi-3rdparty-libs)
        for name in libASICamera2.dylib libASICamera2.1.dylib libASICamera2.1.41.dylib \
          libEFWFilter.dylib libEFWFilter.1.dylib libEFWFilter.1.7.0.dylib; do
          echo "$prefix/lib/$name"
        done >"$2/install_manifest.txt"
        ;;
      indi-3rdparty)
        echo '<version>2.8</version>' >"$prefix/share/indi/indi_asi.xml"
        echo '<version>1.5</version>' >"$prefix/share/indi/indi_eqmod.xml"
        for name in indi_asi_ccd indi_asi_wheel indi_eqmod_telescope; do
          [ "$name" = "${FAKE_SKIPPED:-}" ] || echo "$prefix/bin/$name"
        done >"$2/install_manifest.txt"
        ;;
    esac
    ;;
esac
EOF

passed=0
failed=0
case_name=

# new_case NAME: a fresh work directory, prefix, Homebrew prefix and log.
new_case() {
  case_name=$1
  case_dir=$root/case$((passed + failed))-$RANDOM
  work=$case_dir/work
  prefix=$case_dir/prefix
  brew=$case_dir/brew
  LOG=$case_dir/log
  mkdir -p "$case_dir"
  for formula in cfitsio libnova libusb gsl jpeg fftw libev; do
    mkdir -p "$brew/opt/$formula"
  done
  : >"$LOG"
}

# build [VAR=VALUE...] -- ARGS: run the script; sets $output and $status.
build() {
  local settings=()
  while [ "$1" != -- ]; do
    settings+=("$1")
    shift
  done
  shift
  output=$(cd "$case_dir" && env PATH="$bin" LOG="$LOG" HOMEBREW_PREFIX="$brew" \
    DESTDIR="$case_dir/elsewhere" ${settings[@]+"${settings[@]}"} \
    "$bash_path" "$script" "$@" 2>&1)
  status=$?
}

# check DESCRIPTION COMMAND...
check() {
  local what=$1
  shift
  if "$@"; then
    passed=$((passed + 1))
  else
    failed=$((failed + 1))
    echo "FAIL: $case_name: $what"
    printf '%s\n' "$output" | sed 's/^/  | /'
  fi
}
says() { grep -qF -- "$1" <<<"$output"; }
silent_on() { ! says "$1"; }
logged() { grep -qF -- "$1" "$LOG"; }
not_logged() { ! logged "$1"; }
absent() { [ ! -e "$1" ]; }

new_case "dry run"
build FAKE_SYSTEM=Linux -- --dir "$work" --prefix "$prefix" --jobs 3 --dry-run
check "succeeds on any system" [ "$status" = 0 ]
check "clones core" says "+ git clone --depth 1 --branch v2.2.6 https://github.com/indilib/indi.git $work/indi"
check "clones drivers" says "+ git clone --depth 1 --branch v2.2.6 https://github.com/indilib/indi-3rdparty.git $work/indi-3rdparty"
check "loopback flag" says "-DCMAKE_CXX_FLAGS=-DSSH_TUNNEL"
check "ZWO on" says "-DWITH_ASICAM=ON"
check "EQMod on" says "-DWITH_EQMOD=ON"
check "others off" says "-DWITH_QHY=OFF"
check "jobs" says "--parallel 3"
check "installs three trees" [ "$(grep -c '^+ cmake --install ' <<<"$output")" = 3 ]
check "no sudo" silent_on sudo
check "no brew command" silent_on "+ brew"
check "runs nothing" [ ! -s "$LOG" ]
check "creates no work directory" absent "$work"
check "creates no prefix" absent "$prefix"

new_case "complete run"
build -- --dir "$work" --prefix "$prefix"
check "succeeds" [ "$status" = 0 ]
check "verifies core" says "Verified $work/indi: v2.2.6 is $core"
check "verifies drivers" says "Verified $work/indi-3rdparty: v2.2.6 is $drivers"
check "INDI version" says "INDI core        2.2.6"
check "ZWO version" says "ZWO drivers      2.8"
check "EQMod version" says "EQMod driver     1.5"
check "camera SDK" says "libASICamera2.1.41.dylib"
check "wheel SDK" says "libEFWFilter.1.7.0.dylib"
check "temporary files stay in --dir" logged "[TMPDIR=$work/tmp DESTDIR=]"
check "no DESTDIR from the caller" not_logged "DESTDIR=$case_dir"
check "never sudo" not_logged "sudo "
check "never brew" not_logged "brew install"
# jpeg is keg-only: CMake finds it only if its own directory is searched.
check "searches the jpeg keg in all three trees" \
  [ "$(grep -cF -- "-DCMAKE_PREFIX_PATH=$prefix;$brew/opt/jpeg;$brew " "$LOG")" = 3 ]

new_case "relative directories"
build -- --dir ./work --prefix prefix/ --dry-run
check "succeeds" [ "$status" = 0 ]
check "made absolute" says "-DCMAKE_INSTALL_PREFIX=$prefix "

for setting in FAKE_CORE_TAG FAKE_CORE_HEAD FAKE_DRIVERS_TAG FAKE_DRIVERS_HEAD; do
  new_case "wrong commit ($setting)"
  build "$setting=$other" -- --dir "$work" --prefix "$prefix"
  check "stops" [ "$status" != 0 ]
  check "names the commit" says "$other"
  check "builds nothing" not_logged "cmake "
done

new_case "changed source"
build "FAKE_CHANGES= M CMakeLists.txt" -- --dir "$work" --prefix "$prefix"
check "stops" [ "$status" != 0 ]
check "says why" says "has local changes"
check "builds nothing" not_logged "cmake "

new_case "existing build directory"
mkdir -p "$work/build"
build -- --dir "$work" --prefix "$prefix"
check "stops" [ "$status" != 0 ]
check "says why" says "$work/build exists"
check "runs nothing" [ ! -s "$LOG" ]

new_case "missing dependencies"
rmdir "$brew/opt/libnova" "$brew/opt/libev"
mv "$bin/pkg-config" "$root/pkg-config"
build -- --dir "$work" --prefix "$prefix"
mv "$root/pkg-config" "$bin/pkg-config"
check "stops" [ "$status" != 0 ]
check "lists the command" says "command: pkg-config"
check "lists the first formula" says "Homebrew formula: libnova"
check "lists the second formula" says "Homebrew formula: libev"
check "runs nothing" [ ! -s "$LOG" ]
check "creates no work directory" absent "$work"

new_case "wrong platform"
build FAKE_MACHINE=x86_64 -- --dir "$work" --prefix "$prefix"
check "stops" [ "$status" != 0 ]
check "says why" says "Apple silicon"
check "runs nothing" [ ! -s "$LOG" ]

new_case "other INDI installation"
mkdir -p "$brew/include/libindi"
build -- --dir "$work" --prefix "$prefix"
check "stops" [ "$status" != 0 ]
check "says where" says "$brew/include/libindi"
check "runs nothing" [ ! -s "$LOG" ]

new_case "prefix not writable"
: >"$case_dir/file"
build -- --dir "$work" --prefix "$case_dir/file/prefix"
check "stops" [ "$status" != 0 ]
check "says why" says "without sudo"
check "runs nothing" [ ! -s "$LOG" ]

new_case "skipped driver"
build FAKE_SKIPPED=indi_asi_wheel -- --dir "$work" --prefix "$prefix"
check "stops" [ "$status" != 0 ]
check "names the driver" says "did not install $prefix/bin/indi_asi_wheel"
check "reports no versions" silent_on "Built and installed"

new_case "bad arguments"
build -- --dir "$work"
check "needs a prefix" [ "$status" != 0 ]
build -- --dir "$work" --prefix
check "needs a value" [ "$status" != 0 ]
build -- --dir "$case_dir/with space" --prefix "$prefix" --dry-run
check "refuses spaces" says "unsupported character"
build -- --dir "$work" --prefix "$case_dir/a/../b" --dry-run
check "refuses .." says "without '.', '..'"
build -- --dir "$work" --prefix / --dry-run
check "refuses the root" says "root directory"
build -- --dir "$work" --prefix "$prefix" --jobs 0 --dry-run
check "refuses zero jobs" says "positive number"
check "ran nothing" [ ! -s "$LOG" ]

echo "build-indi tests: $passed passed, $failed failed"
[ "$failed" = 0 ]
