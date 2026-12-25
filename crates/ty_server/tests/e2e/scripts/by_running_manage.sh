#!/bin/sh
# the test runs the script this way once, before the server runs it
[ "$1" = --warm-up ] && exit 0
[ "$1" = collect-tests ] && exit 0
{ pwd -P; printf '%s\n' "$@"; } > "$(dirname "$0")/recorded"
echo "Migrations for 'app':"
echo "  app/migrations/0001_initial.py"
exit 0
