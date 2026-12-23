//! Vista previa al dejar el puntero sobre un vídeo, como en YouTube. En las
//! búsquedas YouTube da una animación (WebP de 320×180, unos 150 KB); si no la
//! hay, se alternan los tres fotogramas sueltos del vídeo (hq1-3.jpg, unos
//! 7 KB cada uno). Se decodifica un fotograma cada vez, en otro hilo y sólo
//! mientras el puntero sigue encima: en memoria, el archivo y un fotograma.

use std::io::Cursor;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use image::AnimationDecoder;
use slint::SharedPixelBuffer;

use crate::thumbs::Pixels;

static CURRENT: AtomicU64 = AtomicU64::new(0);
/// Como mucho (si el puntero se queda quieto encima mucho rato).
const MAX: Duration = Duration::from_secs(60);
/// Cada cuánto cambia el fotograma suelto.
const STILL: Duration = Duration::from_millis(800);

/// Corta la vista previa en curso.
pub fn stop() {
    CURRENT.fetch_add(1, Ordering::Relaxed);
}

/// ¿Sigue en marcha la vista previa `id` (la que recibe `show`)?
pub fn running(id: u64) -> bool {
    CURRENT.load(Ordering::Relaxed) == id
}

/// Empieza la vista previa del vídeo; `show` recibe cada fotograma (con el
/// identificador de la vista previa, ver `running`) desde otro hilo.
pub fn start(video_id: &str, animated: &str, show: impl Fn(u64, Pixels) + Send + 'static) {
    let id = CURRENT.fetch_add(1, Ordering::Relaxed) + 1;
    let (video_id, animated) = (video_id.to_string(), animated.to_string());
    std::thread::spawn(move || {
        let started = Instant::now();
        let alive = || running(id) && started.elapsed() < MAX;
        // Si la tarjeta no la traía, se busca.
        let animated = if animated.is_empty() {
            crate::youtube::animated_preview(&video_id).unwrap_or_default()
        } else {
            animated
        };
        if !animated.is_empty() && alive() {
            if let Ok(data) = crate::youtube::fetch_bytes(&animated) {
                if play_webp(&data, &alive, |px| show(id, px)) {
                    return;
                }
            }
        }
        // Fotogramas sueltos, recortados a 16:9 (vienen con franjas negras).
        let frames: Vec<Pixels> = ["hq1", "hq2", "hq3"]
            .iter()
            .take_while(|_| alive())
            .filter_map(|n| {
                crate::youtube::fetch_bytes(&format!("https://i.ytimg.com/vi/{video_id}/{n}.jpg"))
                    .ok()
            })
            .filter_map(|b| image::load_from_memory(&b).ok())
            .map(|img| {
                let (w, h) = (img.width(), img.height());
                let ch = (w * 9 / 16).min(h);
                let rgb = img.crop_imm(0, (h - ch) / 2, w, ch).to_rgb8();
                Pixels::Rgb(SharedPixelBuffer::clone_from_slice(
                    rgb.as_raw(),
                    rgb.width(),
                    rgb.height(),
                ))
            })
            .collect();
        if frames.len() < 2 {
            return;
        }
        for px in frames.iter().cycle() {
            if !alive() {
                return;
            }
            show(id, px.clone());
            std::thread::sleep(STILL);
        }
    });
}

/// Reproduce la animación en bucle mientras `alive`. `false`: no se pudo leer.
fn play_webp(data: &[u8], alive: &dyn Fn() -> bool, show: impl Fn(Pixels)) -> bool {
    let mut played = false;
    while alive() {
        let Ok(decoder) = image::codecs::webp::WebPDecoder::new(Cursor::new(data)) else {
            return played;
        };
        for frame in decoder.into_frames() {
            let Ok(frame) = frame else { break };
            if !alive() {
                return true;
            }
            let (num, den) = frame.delay().numer_denom_ms();
            let delay =
                Duration::from_millis(u64::from(num / den.max(1))).max(Duration::from_millis(40));
            let buf = frame.into_buffer();
            show(Pixels::Rgba(SharedPixelBuffer::clone_from_slice(
                buf.as_raw(),
                buf.width(),
                buf.height(),
            )));
            played = true;
            std::thread::sleep(delay);
        }
        if !played {
            break;
        }
    }
    played
}
