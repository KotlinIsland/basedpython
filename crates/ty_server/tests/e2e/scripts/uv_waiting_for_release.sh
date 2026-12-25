#!/bin/sh
# the test runs the script this way once, before the server runs it
[ "$1" = --warm-up ] && exit 0
touch started
i=0
while [ ! -e release ] && [ "$i" -lt 12000 ]; do
    sleep 0.01
    i=$((i + 1))
done
exit 1
