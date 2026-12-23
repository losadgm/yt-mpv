#!/usr/bin/env bash
# Puerta anti-engorde: compara binario, librerías enlazadas y dependencias
# contra el baseline congelado (BASELINE.env). Falla si una métrica clave
# crece más del umbral (2%) sin revisión consciente.
#
# Uso: scripts/gate_baseline.sh [--freeze]
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
BASE=BASELINE.env

cargo build --release --locked --quiet
BIN=target/release/yt-mpv
AHORA_SIZE=$(stat -c%s "$BIN")
AHORA_LIBS=$(ldd "$BIN" | awk '/=> \/?\//{print $1}' | sort -u)
AHORA_NLIBS=$(echo "$AHORA_LIBS" | wc -l)
AHORA_DEPS=$(cargo tree -e normal --prefix none 2>/dev/null | grep -vc '^$\|^yt-mpv')

if [ "${1:-}" = "--freeze" ]; then
  cat > "$BASE" <<EOT
BINARIO_BYTES=$AHORA_SIZE
N_LIBS=$AHORA_NLIBS
N_DEPS=$AHORA_DEPS
SHA256=$(sha256sum "$BIN" | cut -d' ' -f1)
GIT=$(git rev-parse --short HEAD)
EOT
  ldd "$BIN" | awk '/=> \/?\//{print $1}' | sort -u > baseline_libs.txt
  echo "Baseline congelado ($BASE):"
  cat "$BASE"
  exit 0
fi

[ -f "$BASE" ] || { echo "No hay baseline: ejecuta '$0 --freeze' primero."; exit 2; }
source "$BASE"
fallos=0
chk () {
  local name=$1 cur=$2 old=$3 max
  max=$(( old + old/50 ))
  if [ "$cur" -gt "$max" ]; then
    echo "FAIL $name crecio >2%: $old -> $cur (permitido hasta $max)"; fallos=1
  else
    echo "OK   $name: $old -> $cur"
  fi
}
chk BINARIO_BYTES "$AHORA_SIZE" "$BINARIO_BYTES"
chk N_LIBS        "$AHORA_NLIBS" "$N_LIBS"
chk N_DEPS        "$AHORA_DEPS"  "$N_DEPS"
# Libs nuevas enlazadas: requieren revisión (aviso, no fallo).
comm -13 baseline_libs.txt <(echo "$AHORA_LIBS" | sort) | sed 's/^/NUEVA_LIB /'
exit $fallos
