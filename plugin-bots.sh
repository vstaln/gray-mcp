#!/bin/sh
here="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
sys="$(uname -s)"
case "$sys" in
MINGW* | MSYS* | CYGWIN*) rel="x86_64-pc-windows-msvc/gray-bots.exe" ;;
Darwin*)
    case "$(uname -m)" in
    arm64) rel="aarch64-apple-darwin/gray-bots" ;;
    *) rel="x86_64-apple-darwin/gray-bots" ;;
    esac ;;
*)
    case "$(uname -m)" in
    aarch64 | arm64) rel="aarch64-unknown-linux-musl/gray-bots" ;;
    *) rel="x86_64-unknown-linux-musl/gray-bots" ;;
    esac ;;
esac
if [ -x "$here/$rel" ]; then exec "$here/$rel" "$@"; fi
for cand in "$here/target/release/gray-bots.exe" "$here/target/release/gray-bots" "$here/target/debug/gray-bots.exe" "$here/target/debug/gray-bots"; do
    if [ -x "$cand" ]; then exec "$cand" "$@"; fi
done
echo "gray-bots binary not found in $here" >&2
exit 1
