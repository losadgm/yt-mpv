#!/usr/bin/env bash
# Construye el paquete .deb de YT-MPV en target/debian/.
#
# Uso: packaging/build-deb.sh
# Variables opcionales: MAINTAINER="Nombre <correo>"
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

NAME=yt-mpv
VERSION="$(sed -n 's/^version *= *"\(.*\)"/\1/p' Cargo.toml | head -1)"
ARCH="$(dpkg --print-architecture)"
MAINTAINER="${MAINTAINER:-YT-MPV <yt-mpv@localhost>}"
OUT="$ROOT/target/debian"
PKG="$OUT/${NAME}_${VERSION}_${ARCH}"

echo "==> Compilando (release)"
cargo build --release --locked
packaging/build-qjs.sh

echo "==> Preparando el árbol del paquete"
rm -rf "$PKG"
install -Dm755 "target/release/$NAME" "$PKG/usr/bin/$NAME"
install -Dm755 target/quickjs/qjs "$PKG/usr/lib/$NAME/qjs"
install -Dm644 "data/$NAME.desktop" "$PKG/usr/share/applications/$NAME.desktop"
install -Dm644 "data/$NAME.svg" "$PKG/usr/share/icons/hicolor/scalable/apps/$NAME.svg"
install -Dm644 packaging/copyright "$PKG/usr/share/doc/$NAME/copyright"
gzip -9n -c packaging/changelog > "$PKG/usr/share/doc/$NAME/changelog.gz"
chmod 644 "$PKG/usr/share/doc/$NAME/changelog.gz"

echo "==> Calculando dependencias"
# dpkg-shlibdeps necesita un debian/control; se usa uno temporal.
# libmpv se excluye: según la distribución la da «libmpv2» o el propio «mpv»
# (deb-multimedia), así que se declara a mano con ambas alternativas.
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
mkdir -p "$TMP/debian"
printf 'Source: %s\n\nPackage: %s\nArchitecture: any\n' "$NAME" "$NAME" > "$TMP/debian/control"
SHLIBS="$(cd "$TMP" && dpkg-shlibdeps -O --ignore-missing-info -xmpv -xlibmpv2 "$PKG/usr/bin/$NAME" "$PKG/usr/lib/$NAME/qjs" 2>"$TMP/shlibdeps.err" \
    | sed -n 's/^shlibs:Depends=//p')" || { echo "dpkg-shlibdeps falló (¿falta dpkg-dev?):" >&2; cat "$TMP/shlibdeps.err" >&2; exit 1; }
# python3-secretstorage (recomendado): yt-dlp lo usa para leer la sesión de
# YouTube de Chrome y derivados al iniciar sesión con Google.
# ffmpeg: une vídeo y audio y convierte formatos. python3: ejecuta yt-dlp, que
# descarga la propia app (el de los repositorios es demasiado antiguo).
# La ventana (winit) y OpenGL cargan sus librerías con dlopen, así que
# dpkg-shlibdeps no las ve: sin ellas la app se cierra al arrancar (pasó en un
# Debian 13 con XFCE sin libxkbcommon-x11).
GUI_LIBS="libxkbcommon0, libxkbcommon-x11-0, libx11-6, libx11-xcb1, libxcb1, libxcursor1, libxi6, libxrender1, libegl1, libgl1, libwayland-client0, libwayland-egl1"
DEPENDS="libmpv2 (>= 0.35) | mpv (>= 0.35), ffmpeg, python3, $GUI_LIBS${SHLIBS:+, $SHLIBS}"

SIZE="$(du -sk --exclude=DEBIAN "$PKG" | cut -f1)"
mkdir -p "$PKG/DEBIAN"
cat > "$PKG/DEBIAN/control" <<EOF
Package: $NAME
Version: $VERSION
Architecture: $ARCH
Maintainer: $MAINTAINER
Installed-Size: $SIZE
Depends: $DEPENDS
Recommends: xdg-desktop-portal-gtk | xdg-desktop-portal-backend, python3-secretstorage, pkexec
Breaks: yt-dlp (<< 2025.11)
Section: video
Priority: optional
Description: reproductor y descargador ligero de vídeos de YouTube
 YT-MPV reproduce vídeos de YouTube con mpv integrado en la ventana y
 permite descargarlos como vídeo o audio en los formatos disponibles,
 usando yt-dlp.
 .
 La interfaz (Slint) sigue el tema GTK, las fuentes, los iconos y el
 modo claro/oscuro del escritorio. yt-dlp se descarga y actualiza desde la
 propia aplicación, sin permisos de administrador, y no hace falta
 instalar Node.js ni ningún otro intérprete de JavaScript.
EOF
(cd "$PKG" && find usr -type f -exec md5sum {} + | sort -k2) > "$PKG/DEBIAN/md5sums"
chmod 644 "$PKG/DEBIAN/control" "$PKG/DEBIAN/md5sums"

echo "==> Construyendo el .deb"
dpkg-deb --root-owner-group --build -Zxz "$PKG" "$OUT/" >/dev/null
DEB="$OUT/${NAME}_${VERSION}_${ARCH}.deb"
echo "Paquete: $DEB ($(du -h "$DEB" | cut -f1))"
echo "Instalar con: sudo apt install \"$DEB\""
