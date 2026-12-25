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

## Vuelta atrás

Antes de cambiar nada se deja una copia dura del binario que había en `<programa>.anterior`, y se
pisa en cada actualización. Esa copia **no** se borra al arrancar: si la versión nueva arranca pero
luego falla, todavía se puede volver. Tampoco se actualiza a sí misma si se ejecuta a mano, para no
perder la buena.

## Comprobaciones de la cadena

- La suma que se compara es el `digest` SHA-256 que publica la API de GitHub
  para el artefacto; si no cuadra, no se cambia nada.
- Antes de cambiar el fichero se ejecuta el nuevo con `--version` y se exige que
  conteste `YT-MPV <versión nueva>`: si no, se queda el que había.
- El contenido se sincroniza a disco (`sync_all`) antes del cambio: un corte de luz justo
  después no deja un programa a medias.
- En Linux el cambio es un `rename` sobre el propio binario en marcha. En Windows primero se
  aparta el fichero en uso (por eso el `.anterior` también hace de hueco) y se reintenta durante
  dos segundos, que es lo que tardan los antivirus en soltarlo.
- El programa nuevo tiene 10 s para contestar al `--version`; si no contesta, no se cambia nada.

## Reproducir

```sh
mkdir -p /tmp/upd && cp <copia de la versión vieja> /tmp/upd/yt-mpv
cd /tmp/upd && DISPLAY=:99 dbus-run-session -- ./yt-mpv
# menú ⋮ → «Reiniciar con la versión …»
```

Probado así con 0.3.10 → 0.3.11 → 0.3.12: se crea la copia, se reinicia con la nueva y la copia
sigue ahí después del reinicio.
