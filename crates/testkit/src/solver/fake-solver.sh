#!/bin/sh
# The fake solver program; mod.rs beside it says what it does. It is run
# through a link in the directory that holds its script and its records.
# Programs are named by path so that it works with any PATH.

here=${0%/*}

fail() {
    echo "fake solver: $1" >&2
    exit 64
}

# Makes the next free numbered directory in $1 and leaves its number in n.
claim() {
    n=1
    until /bin/mkdir "$1/$n" 2>/dev/null; do
        [ -d "$1/$n" ] || fail "cannot create $1/$n"
        n=$((n + 1))
    done
}

# exec keeps one process, so that killing it leaves none holding the output.
hang() {
    exec /bin/sleep 600
}

claim "$here/calls"
call=$here/calls/$n
# The process id, which stays the program's own through exec: a test asks
# whether an earlier call's process is still there.
echo "$$" >"$call/pid" || fail "cannot record the process id"
if [ $# -gt 0 ]; then
    printf '%s\0' "$@" >"$call/partial"
else
    : >"$call/partial"
fi || fail "cannot record the arguments"
# Renamed into place, so that a reader never sees half of them.
/bin/mv "$call/partial" "$call/arguments" || fail "cannot record the arguments"

help=
[ $# -eq 0 ] && help=yes
base=
previous=
for argument in "$@"; do
    [ "$argument" = -h ] && help=yes
    [ "$previous" = -o ] && base=$argument
    previous=$argument
done

if [ -n "$help" ]; then
    [ -e "$here/help-hangs" ] && hang
    exec /bin/cat "$here/help"
fi

# The script in force when the call starts; a later script leaves this one's
# directories as they are.
[ -f "$here/current" ] || fail "no run is scripted"
read -r script <"$here/current" || fail "cannot read the current script"
script=$here/scripts/$script
claim "$script/solves"
# Past the end of the script, the last run repeats.
while [ ! -d "$script/runs/$n" ]; do
    n=$((n - 1))
done
run=$script/runs/$n

# Four MiB to stdout and then four MiB to stderr, far past a pipe's buffer:
# a client that does not drain both stalls here.
if [ -e "$here/flood" ]; then
    /bin/dd if=/dev/zero bs=65536 count=64 2>/dev/null
    { /bin/dd if=/dev/zero bs=65536 count=64 2>/dev/null; } >&2
fi

[ -f "$here/stderr" ] && /bin/cat "$here/stderr" >&2

if [ -f "$run/ini" ]; then
    [ -n "$base" ] || fail "no -o, so nowhere to write the .ini"
    /bin/cat "$run/ini" >"$base.ini" || fail "cannot write $base.ini"
fi
[ -e "$run/hang" ] && hang
read -r code <"$run/code" || fail "cannot read the exit code"
exit "$code"
