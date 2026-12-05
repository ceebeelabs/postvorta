#!/usr/bin/env bash
# Builds and installs the pinned INDI release (ADR 0003) for the reference rig
# on macOS with Apple silicon: INDI core, the ZWO camera and filter wheel
# drivers with their vendor library, and EQMod. See docs/01-indi.md,
# "Building". Not checked on the reference rig.
#
# It never uses sudo, never runs brew, and writes only under --dir and
# --prefix. Missing dependencies are listed and nothing is built.
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: build-indi.sh --dir DIR --prefix PREFIX [--jobs N] [--dry-run]

  --dir DIR        work directory for the sources, build trees and
                   temporary files; DIR/build must not exist yet
  --prefix PREFIX  where to install; it must be writable without sudo
  --jobs N         parallel compile jobs (default: all logical cores)
  --dry-run        print the commands and run none of them

DIR and PREFIX may hold only letters, digits and . _ / + @ -
EOF
}

die() {
  echo "build-indi: $*" >&2
  exit 1
}

TAG=v2.2.6
# The commits that TAG resolves to. Change them only together with TAG, and
# then check the list of drivers switched off below against the new release.
CORE_COMMIT=ac03943d4cb5c54c8e87f07c3e560c788f8891a3
DRIVERS_COMMIT=69c258c96626728703cc781c081c58346a9342fb
CORE_URL=https://github.com/indilib/indi.git
DRIVERS_URL=https://github.com/indilib/indi-3rdparty.git

# Every other WITH_ option of indi-3rdparty's CMakeLists.txt at TAG. All are
# switched off; only WITH_ASICAM and WITH_EQMOD are on.
UNUSED_DRIVERS="AHP_GT AHP_XC ALTAIRCAM APOGEE ARMADILLO ASTARBOX ASTROASIS
ASTROLINK4 ASTROMECHFOC ATIK ATIK_EFW AVALON AVALONUD BEEFOCUS BNO_IMU
BRESSERCAM BRESSEREXOS2 CAUX CELESTRON_ORIGIN CLOUDWATCHER DREAMFOCUSER DSI
DUINO FFMV FISHCAMP FLI GIGE GPHOTO GPIO GPSD GPSNMEA ICM_IMU INOVAPLX
LIBCAMERA LIMESDR MALLINCAM MAXDOME MEADECAM MGEN MI NEXDOME NIGHTSCAPE NNCAM
NUT OCS OGMACAM OMEGONPROCAM OPENOGMA ORION_SSG3 PENTAX PLAYERONE QHY QSI
RADIOSIM ROLLOFFINO RTKLIB SBIG SCOPELINK SHELYAK SKYWALKER SPECTRACYBER
STARBOOK STARBOOK_TEN STARSHOOTG SVBONY SVBONYCAM SX TALON6 TICFOCUSER-NG
TOUPCAM TSCAM TYR WEATHER_MQTT WEBCAM WEEWX_JSON"

# Homebrew formulae for the libraries the selected parts need, with the names
# upstream's requisites-install.sh scripts use.
FORMULAE="cfitsio libnova libusb gsl jpeg fftw libev"

dir=
prefix=
jobs=
dry_run=0
while [ $# -gt 0 ]; do
  case $1 in
    --dir | --prefix | --jobs)
      if [ $# -lt 2 ] || [ -z "$2" ]; then die "$1 needs a value"; fi
      case $1 in
        --dir) dir=$2 ;;
        --prefix) prefix=$2 ;;
        --jobs) jobs=$2 ;;
      esac
      shift 2
      ;;
    --dry-run)
      dry_run=1
      shift
      ;;
    -h | --help)
      usage
      exit 0
      ;;
    *)
      usage >&2
      die "unknown argument: $1"
      ;;
  esac
done

if [ -z "$dir" ] || [ -z "$prefix" ]; then
  usage >&2
  die "--dir and --prefix are both required"
fi

# absolute PATH: PATH made absolute, without trailing slashes. Upstream's CMake
# files pass paths to a shell unquoted, so unusual characters are refused.
absolute() {
  local path=$1
  [[ $path =~ ^[A-Za-z0-9._/+@-]+$ ]] || die "unsupported character in path: $path"
  while [[ $path == ./?* ]]; do path=${path#./}; done
  [[ $path == /* ]] || path=$PWD/$path
  [[ $path =~ ^[A-Za-z0-9._/+@-]+$ ]] || die "unsupported character in path: $path"
  while [[ $path == */ ]]; do path=${path%/}; done
  [ -n "$path" ] || die "the root directory cannot be used"
  # CMake rewrites such paths, and the installed files could not be matched.
  local rewritten='//|/\.\.?/'
  [[ ! $path/ =~ $rewritten ]] || die "give the path without '.', '..' or '//': $path"
  printf '%s\n' "$path"
}

dir=$(absolute "$dir")
prefix=$(absolute "$prefix")

if [ -z "$jobs" ]; then
  jobs=$(getconf _NPROCESSORS_ONLN)
fi
[[ $jobs =~ ^[1-9][0-9]*$ ]] || die "--jobs must be a positive number"

core_src=$dir/indi
drivers_src=$dir/indi-3rdparty
core_build=$dir/build/indi-core
libs_build=$dir/build/indi-3rdparty-libs
drivers_build=$dir/build/indi-3rdparty
brew_prefix=${HOMEBREW_PREFIX:-/opt/homebrew}

# run COMMAND...: print the command, and run it unless this is a dry run.
run() {
  printf '+'
  printf ' %q' "$@"
  printf '\n'
  [ "$dry_run" = 1 ] || "$@"
}

check_platform() {
  local system machine
  system=$(uname -s)
  machine=$(uname -m)
  if [ "$system" != Darwin ] || [ "$machine" != arm64 ]; then
    die "this script is for macOS on Apple silicon; this is $system on $machine"
  fi
}

check_dependencies() {
  local missing='' tool formula
  xcode-select -p >/dev/null 2>&1 ||
    missing="$missing
  Xcode Command Line Tools"
  for tool in git cmake make pkg-config; do
    command -v "$tool" >/dev/null 2>&1 || missing="$missing
  command: $tool"
  done
  for formula in $FORMULAE; do
    [ -d "$brew_prefix/opt/$formula" ] || missing="$missing
  Homebrew formula: $formula (looked in $brew_prefix/opt)"
  done
  [ -z "$missing" ] || die "missing dependencies; install them and run again:$missing"
}

# An INDI installed elsewhere can shadow the headers of the one being built:
# indi-3rdparty adds these include directories ahead of the prefix.
check_other_installs() {
  local root
  for root in /usr/local "$brew_prefix"; do
    [ "$root" = "$prefix" ] && continue
    [ ! -e "$root/include/libindi" ] ||
      die "another INDI installation has headers in $root/include/libindi; the build could pick them up"
  done
}

check_prefix_writable() {
  local path=$prefix
  while [ ! -e "$path" ]; do
    path=${path%/*}
    [ -n "$path" ] || path=/
  done
  if [ ! -d "$path" ] || [ ! -w "$path" ]; then
    die "cannot write to $path without sudo; choose another --prefix"
  fi
}

# verify_source SOURCE COMMIT: the tag and the checked-out files are COMMIT.
verify_source() {
  local source=$1 want=$2 tagged head changes
  tagged=$(git -C "$source" rev-parse --verify "refs/tags/$TAG^{commit}") ||
    die "$source has no tag $TAG; remove that directory and run again"
  [ "$tagged" = "$want" ] ||
    die "$source: tag $TAG resolves to $tagged, expected $want"
  head=$(git -C "$source" rev-parse --verify HEAD) || die "$source: cannot read HEAD"
  [ "$head" = "$want" ] || die "$source: checked out $head, expected $want"
  changes=$(git -C "$source" status --porcelain) || die "$source: git status failed"
  [ -z "$changes" ] || die "$source has local changes; remove that directory and run again"
}

# fetch SOURCE URL COMMIT: clone unless already there, then verify.
fetch() {
  local source=$1 url=$2 want=$3
  if [ "$dry_run" = 1 ] || [ ! -e "$source" ]; then
    run git clone --depth 1 --branch "$TAG" "$url" "$source"
  fi
  if [ "$dry_run" = 1 ]; then
    echo "# would verify that $source is at $TAG, commit $want, without changes"
  else
    verify_source "$source" "$want"
    echo "Verified $source: $TAG is $want"
  fi
}

# build SOURCE BUILD OPTION...: configure, compile and install one tree, with
# the options upstream's build scripts use and the prefix searched first.
# Homebrew's jpeg is keg-only, so its own directory has to be searched too.
build() {
  local source=$1 tree=$2
  shift 2
  run cmake -S "$source" -B "$tree" -G "Unix Makefiles" \
    "-DCMAKE_INSTALL_PREFIX=$prefix" \
    "-DCMAKE_PREFIX_PATH=$prefix;$brew_prefix/opt/jpeg;$brew_prefix" \
    -DCMAKE_OSX_ARCHITECTURES=arm64 \
    -DFIX_WARNINGS=ON \
    "$@"
  run cmake --build "$tree" --parallel "$jobs"
  run cmake --install "$tree"
}

# installed BUILD FILE: that tree's install step put FILE under the prefix.
# indi-3rdparty can finish without error after skipping a driver.
installed() {
  grep -qxF "$prefix/$2" "$1/install_manifest.txt" ||
    die "the build finished but did not install $prefix/$2"
}

driver_version() {
  local file=$prefix/share/indi/$1 version
  version=$(sed -n 's:.*<version>\(.*\)</version>.*:\1:p' "$file" | sort -u)
  [ -n "$version" ] || die "no version in $file"
  printf '%s\n' "$version" | paste -s -d ' ' -
}

library_file() {
  local file
  file=$(sed -n "s:^$prefix/lib/\(lib$1\.[0-9][0-9.]*\.dylib\)\$:\1:p" \
    "$libs_build/install_manifest.txt")
  [ -n "$file" ] || die "the build did not install lib$1"
  # The manifest lists the versioned file and its shorter links.
  printf '%s\n' "$file" | awk 'length > n { n = length; name = $0 } END { print name }'
}

report_versions() {
  local header=$prefix/include/libindi/indiversion.h core asi eqmod camera wheel
  core=$(sed -n 's/^#define INDI_VERSION "\(.*\)"$/\1/p' "$header")
  [ -n "$core" ] || die "no version in $header"
  asi=$(driver_version indi_asi.xml)
  eqmod=$(driver_version indi_eqmod.xml)
  camera=$(library_file ASICamera2)
  wheel=$(library_file EFWFilter)
  cat <<EOF

Built and installed under $prefix
  indi             $TAG $CORE_COMMIT
  indi-3rdparty    $TAG $DRIVERS_COMMIT
  INDI core        $core
  ZWO drivers      $asi
  EQMod driver     $eqmod
  ZWO camera SDK   $camera
  ZWO wheel SDK    $wheel

Start the server with:
  PATH=$prefix/bin:\$PATH indiserver -r 0 -v indi_eqmod_telescope indi_asi_ccd indi_asi_wheel
EOF
}

if [ "$dry_run" = 0 ]; then
  check_platform
  check_dependencies
  check_other_installs
  check_prefix_writable
  # A cache from an earlier run can keep paths to another prefix or compiler.
  [ ! -e "$dir/build" ] ||
    die "$dir/build exists; remove it so that the build starts from scratch"
fi

# Settings from the caller's shell that would change what is built or where
# it is installed.
unset DESTDIR CMAKE_PREFIX_PATH CMAKE_GENERATOR INDI_ROOT MAKEFLAGS \
  CC CXX CFLAGS CXXFLAGS CPPFLAGS LDFLAGS GIT_DIR GIT_WORK_TREE

run mkdir -p "$dir/tmp"
run export "TMPDIR=$dir/tmp"

fetch "$core_src" "$CORE_URL" "$CORE_COMMIT"
fetch "$drivers_src" "$DRIVERS_URL" "$DRIVERS_COMMIT"

# SSH_TUNNEL makes indiserver listen on the loopback address only (ADR 0003).
build "$core_src" "$core_build" \
  -DCMAKE_CXX_FLAGS=-DSSH_TUNNEL \
  -DINDI_BUILD_EXAMPLES=OFF

drivers_off=()
for name in $UNUSED_DRIVERS; do
  drivers_off+=("-DWITH_$name=OFF")
done

# The vendor libraries must be installed before the drivers are configured.
build "$drivers_src" "$libs_build" -DBUILD_LIBS=ON \
  -DWITH_ASICAM=ON -DWITH_EQMOD=ON "${drivers_off[@]}"
build "$drivers_src" "$drivers_build" -DBUILD_LIBS=OFF \
  -DWITH_ASICAM=ON -DWITH_EQMOD=ON "-DINDI_DATA_DIR=$prefix/share/indi" "${drivers_off[@]}"

if [ "$dry_run" = 1 ]; then
  echo "# would check the installed files and print the versions built"
  exit 0
fi

installed "$core_build" bin/indiserver
installed "$drivers_build" bin/indi_asi_ccd
installed "$drivers_build" bin/indi_asi_wheel
installed "$drivers_build" bin/indi_eqmod_telescope
report_versions
