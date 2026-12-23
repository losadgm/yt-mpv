#!/usr/bin/env bash
# Compila QuickJS-NG en target/quickjs/qjs (1,3 MB): el intérprete de
# JavaScript que yt-dlp usa con los vídeos que YouTube no da sin él. Va dentro
# del paquete para que nadie tenga que instalar Node.js o Deno.
set -euo pipefail

VERSION=0.18.0
SHA256=28bcd89aa3683fd2a946537e5ce3f11cc46b5cbf3383c7561aaef3df5ff9f1dd
URL="https://github.com/quickjs-ng/quickjs/archive/refs/tags/v$VERSION.tar.gz"

DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/target/quickjs"
[ "$(cat "$DIR/version" 2>/dev/null)" = "$VERSION" ] && [ -x "$DIR/qjs" ] && exit 0

mkdir -p "$DIR"
TARBALL="$DIR/quickjs-$VERSION.tar.gz"
[ -f "$TARBALL" ] || curl -fsSL -o "$TARBALL" "$URL"
echo "$SHA256  $TARBALL" | sha256sum --check --quiet || { rm -f "$TARBALL"; exit 1; }
tar xzf "$TARBALL" -C "$DIR"

cd "$DIR/quickjs-$VERSION"
"${CC:-cc}" -O2 -w -D_GNU_SOURCE -DQJS_BUILD_LIBC -o "$DIR/qjs" \
    qjs.c gen/repl.c gen/standalone.c quickjs.c libregexp.c libunicode.c dtoa.c quickjs-libc.c -lm -lpthread -ldl
strip "$DIR/qjs"
[ "$("$DIR/qjs" -e 'print(6*7)')" = 42 ]
cp LICENSE "$DIR/LICENSE"
echo "$VERSION" > "$DIR/version"
