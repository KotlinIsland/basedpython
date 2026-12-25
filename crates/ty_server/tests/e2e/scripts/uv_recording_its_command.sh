#!/bin/sh
# the test runs the script this way once, before the server runs it
[ "$1" = --warm-up ] && exit 0
{ pwd -P; printf '%s\n' "$@"; } > "$(dirname "$0")/recorded"
