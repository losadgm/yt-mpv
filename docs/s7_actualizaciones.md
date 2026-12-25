# Evidencia: actualización desde una versión publicada (S7)

Fecha: 2026-12-25. Repo `losadgm/yt-mpv`, versión publicada `v0.3.8`.

## Montaje

- Copia del binario 0.3.7 sacada del árbol antes del cambio (`/tmp/s`), en un
  directorio propio (`/tmp/upd/yt-mpv`) para no tocar el árbol.
- `yt-mpv --version` sobre esa copia: `YT-MPV 0.3.7`.
- App arrancada con `Xvfb :99` y `dbus-run-session`, como en el resto de pruebas.

## Lo que pasa

1. A los pocos segundos de abrir, la app pregunta a GitHub y encuentra la 0.3.8.
   El menú pasa a ofrecer, en azul, «Reiniciar con la versión 0.3.8», y el icono
   del menú lleva un punto azul.
2. El fichero en disco cambia solo: 20.371.624 B → 20.395.448 B (el artefacto de
   la versión publicada, no el compilado local). El `.deb` no entra aquí porque
   el binario suelto se cambia solo; con el paquete se avisa en el escritorio.
3. Al pulsar «Reiniciar con la versión 0.3.8» se abre el programa nuevo:
   `/proc/<pid>/exe --version` → `YT-MPV 0.3.8`, con su ventana.

## Comprobaciones de la cadena

- La suma que se compara es el `digest` SHA-256 que publica la API de GitHub
  para el artefacto; si no cuadra, no se cambia nada.
- Antes de cambiar el fichero se ejecuta el nuevo con `--version` y se exige que
  conteste `YT-MPV <versión nueva>`: si no, se queda el que había.
- En Linux el cambio es un `rename` sobre el propio binario en marcha; el `.anterior`
  sólo se usa en Windows, donde el fichero en uso no se puede reemplazar.

## Reproducir

```sh
mkdir -p /tmp/upd && cp <copia de la versión vieja> /tmp/upd/yt-mpv
cd /tmp/upd && DISPLAY=:99 dbus-run-session -- ./yt-mpv
# menú ⋮ → «Reiniciar con la versión …»
```
