#!/usr/bin/env bash
# Checks that an installed Mustercode works: `mustercode` is on the PATH.
set -euo pipefail
unset MUSTERCODE_SESSION
export MUSTERCODE_DIR=${MUSTERCODE_DIR:-$HOME/mc-try}
mkdir -p "$MUSTERCODE_DIR"
mustercode --version
# Finds libraries that are missing. The window itself needs a screen.
if [ "$(uname)" = Linux ]; then
    ! ldd "$(command -v mustercode-window)" | grep 'not found'
    libraries=$(ldconfig -p)
    for library in libvulkan.so.1 libfontconfig.so.1 libwayland-client.so.0; do
        grep -q "$library" <<<"$libraries" || { echo "$library is missing"; exit 1; }
    done
fi
session=$(mustercode new --here --detach)
mustercode send "$session" $'echo it-$((40+2))-works %OS%\r'
for _ in $(seq 50); do
    if mustercode read "$session" | grep -qE 'it-42-works|works Windows_NT'; then
        mustercode close "$session"
        echo "it works"
        exit 0
    fi
    sleep 0.2
done
mustercode read "$session"
echo "the terminal showed no answer" >&2
exit 1
