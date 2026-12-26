# YT-MPV

Reproductor y descargador ligero de vídeos de YouTube para Linux, con mpv dentro de la
ventana. Cliente no oficial: no pertenece a YouTube ni a Google. Proyecto personal sin ánimo
de lucro.

```sh
cargo run --release              # abrir la aplicación
cargo run --release -- ENLACE    # abrirla con un vídeo
cargo test                       # pruebas
```

![La página de inicio](screenshots_manual/ytmpv_ui.png)

## Qué hace

- Busca en YouTube, o abre el enlace que se le pegue.
- Reproduce con mpv: calidad, velocidad, capítulos, directos y una miniatura del momento al
  pasar por la barra.
- Descarga vídeo, solo audio o un formato concreto, y los subtítulos aparte en `.srt`.
- Inicio, Shorts, Suscripciones, Historial y Descargados en la barra lateral, con los canales
  que sigues.
- Subtítulos traducidos y con el aspecto que se elija.
- La interfaz sigue el tema GTK, las fuentes, los iconos y el modo claro u oscuro del
  escritorio. Está en español y en inglés.

La cuenta de Google es opcional. Se conecta con un código en <https://google.com/device>, o
con la sesión de un navegador del equipo, que hace falta para los vídeos con restricción de
edad o para miembros. De ese navegador solo se copian las cookies de youtube.com.

## Lo que necesita

Para usarla, en Debian, Ubuntu y derivadas: `libmpv2` 0.35 o posterior, `ffmpeg` y `python3`.
El `.deb` los instala solo. yt-dlp lo descarga la propia aplicación, sin permisos de
administrador, y lo pone al día una vez al día.

Para compilarla, Rust 1.92 o posterior y:

```sh
sudo apt install build-essential libmpv-dev libfontconfig1-dev dpkg-dev
```

`packaging/build-deb.sh` deja el paquete en `target/debian/`. Lleva dentro QuickJS-NG, que
yt-dlp usa con algunos vídeos: se baja y se compila la primera vez.

## Dónde se guarda cada cosa

| Carpeta | Qué hay |
| --- | --- |
| `~/.config/yt-mpv` | Los ajustes, en `config.json`, y la sesión de la cuenta, que solo puede leer tu usuario |
| `~/.local/share/yt-mpv` | El historial, por dónde ibas en cada vídeo y el yt-dlp descargado |
| `~/.cache/yt-mpv` | Lo que se puede borrar sin perder nada, y `error.log` si no llega a arrancar |

Los vídeos van a la carpeta de descargas del sistema, o a la que se elija en el panel.

## Instalar y actualizar

El repositorio es público, y cada versión está en
[Publicadas](https://github.com/losadgm/yt-mpv/releases/latest):

- **Debian, Ubuntu y derivadas**: el `.deb`, con `sudo apt install ./yt-mpv_*_amd64.deb`.
- **Otros Linux**: `yt-mpv-linux-x86_64`, tras darle permiso de ejecución. Necesita `libmpv.so.2`,
  y no lleva QuickJS-NG.

- **macOS (Apple Silicon)**: `yt-mpv-macos-aarch64`, con `brew install mpv` antes.

Se compilan en Ubuntu 24.04: hace falta un sistema igual de nuevo, como Debian 13. De momento
no hay versión para Windows: el código usa cosas de Unix —permisos, `os::unix`, grupos
de procesos— y además falta la librería de enlace de libmpv.

Al abrirla y cada hora, la aplicación mira si hay versión nueva. El programa suelto se
actualiza solo, y la nueva se usa al volver a abrirlo. Con el `.deb` hace falta la
contraseña del sistema: avisa en el escritorio y se instala al pulsar el aviso o desde el
menú. No necesita cuenta de GitHub.

En el menú, «Buscar actualizaciones» lo mira en el momento. «Actualizar yt-dlp» es otra cosa:
solo cambia yt-dlp.

## Publicar una versión

1. Cambiar `version` en `Cargo.toml` y contar lo nuevo en `CHANGELOG.md`.
2. `git commit`, `git tag vX.Y.Z` y `git push origin main vX.Y.Z`.

GitHub compila, prueba y publica. Linux es obligatorio; macOS y Windows se intentan y una caída
suya no impide publicar (Windows hoy no compila: la aplicación es de Unix).

## Partes

- `src/main.rs`: la ventana y lo que une todo. `src/nav.rs`, las páginas.
- `src/mpv.rs`, `src/video.rs` y `src/stream.rs`: la reproducción.
- `src/ytdlp.rs` y `src/worker.py`: yt-dlp, para reproducir y descargar.
- `src/youtube.rs` y `src/source`: las páginas de YouTube, como una fuente entre varias posibles.
- `src/update.rs`: las versiones nuevas de la aplicación.
- `ui`: la interfaz, en Slint. `lang`: las traducciones, que se ponen al día con
  `python3 lang/update-po.py`.
- `vendor/glutin-winit`: copia con un cambio, para que en X11 se prefiera EGL.

Atajos: Ctrl+L va al buscador; Ctrl con +, - y 0 cambia el tamaño; Espacio o K, pausa; J y L,
10 segundos atrás o adelante; M silencia y F pone la pantalla completa.

Los iconos de `ui/icons` son de adwaita-icon-theme, del proyecto GNOME (CC-BY-SA-3.0 o LGPL-3).
