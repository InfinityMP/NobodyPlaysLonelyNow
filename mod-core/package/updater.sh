#!/bin/sh
# The updater on Linux, shipped as <id>-updater.sh. online/update.c starts this script (sh <id>-updater.sh --version
# ...); the work is the program beside it, <id>-updater (src/updater/updater.c). A zip taken apart by hand may have lost
# the program's mode: it is given back here.
here=$(cd "$(dirname "$0")" && pwd) || exit 6
program="$here/$(basename "$0" .sh)"
[ -x "$program" ] || chmod +x "$program" || exit 6
exec "$program" "$@"
