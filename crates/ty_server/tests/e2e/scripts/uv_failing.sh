#!/bin/sh
# the test runs the script this way once, before the server runs it
[ "$1" = --warm-up ] && exit 0
printf '%s\n' "$*" >> "$(dirname "$0")/uv-ran"
exit 1
