#!/bin/sh
# the test runs the script this way once, before the server runs it
[ "$1" = --warm-up ] && exit 0
here="$(dirname "$0")"
out=""
while [ $# -gt 0 ]; do
    case "$1" in
        --out) out="$2"; shift 2 ;;
        --python) shift 2 ;;
        *) shift ;;
    esac
done
echo "collect" >> "$here/collections"
n=$(wc -l < "$here/collections" | tr -d ' ')
if [ -f "$here/generate" ]; then
    echo "CASES = [1]" > "$here/../project/gen_cases.py"
fi
if [ -f "$here/spawn" ]; then
    sleep 300 &
    echo $! > "$here/spawned.$n"
fi
while [ -f "$here/hold" ]; do
    sleep 0.05
done
if [ -f "$here/answer.$n.json" ]; then
    cp "$here/answer.$n.json" "$out"
else
    cp "$here/answer.json" "$out"
fi
if [ -f "$here/speak" ]; then
    # shellcheck source=/dev/null
    . "$here/speak"
fi
