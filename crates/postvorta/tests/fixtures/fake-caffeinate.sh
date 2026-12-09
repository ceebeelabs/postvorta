#!/bin/sh
# A stand-in for caffeinate(8), written for these tests. It is run through a
# link in the directory that holds its records. It notes each start in `runs`,
# as its process ID and its arguments, then waits like `caffeinate -w`: for as
# long as the process named by its last argument lives. A file `exit-now` makes
# it end at once with status 3. A file `outlive` makes it ignore that process
# and wait for the file to go.

here=${0%/*}
echo "$$ $*" >>"$here/runs"
[ -e "$here/exit-now" ] && exit 3
while [ -e "$here/outlive" ]; do /bin/sleep 0.1; done 2>/dev/null
for watched; do :; done
while kill -0 "$watched" 2>/dev/null; do /bin/sleep 0.1; done
