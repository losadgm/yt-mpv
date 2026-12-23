//! Miniaturas y avatares: se descargan y decodifican en hilos aparte y se
//! guardan comprimidas en una caché en memoria para volver atrás sin
//! descargarlas de nuevo.

use std::collections::{HashMap, VecDeque};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};

use image::imageops::FilterType;
use image::DynamicImage;
use slint::{Rgb8Pixel, Rgba8Pixel, SharedPixelBuffer};

const WORKERS: usize = 6;
/// Unas 300 miniaturas JPEG de 320×180 (o miles de avatares pequeños).
const CACHE_BYTES: usize = 5 << 20;
/// Las miniaturas se muestran a ~300 px; no hace falta guardar más.
const MAX_WIDTH: u32 = 480;

/// Píxeles decodificados (se pueden enviar entre hilos; `slint::Image` no).
#[derive(Clone)]
pub enum Pixels {
    Rgb(SharedPixelBuffer<Rgb8Pixel>),
    Rgba(SharedPixelBuffer<Rgba8Pixel>),
}

impl Pixels {
    pub fn into_image(self) -> slint::Image {
        match self {
            Pixels::Rgb(b) => slint::Image::from_rgb8(b),
            Pixels::Rgba(b) => slint::Image::from_rgba8(b),
        }
    }
}

type Wanted = Box<dyn Fn() -> bool + Send>;
/// Recibe None si no se ha podido descargar o decodificar.
type Done = Box<dyn FnOnce(Option<Pixels>) + Send>;

#[derive(Clone, Copy, PartialEq)]
enum Shape {
    /// Reducida a `MAX_WIDTH` si es más ancha.
    Plain,
    /// Para una tarjeta apaisada (ver `widen`).
    Wide,
    /// Tal cual: una hoja de fotogramas de un storyboard.
    Sheet,
}

struct Job {
    url: String,
    shape: Shape,
    wanted: Wanted,
    done: Done,
}

#[derive(Default)]
struct Cache {
    data: HashMap<String, Arc<Vec<u8>>>,
    order: VecDeque<String>,
    bytes: usize,
}

struct Loader {
    tx: Mutex<mpsc::Sender<Job>>,
    cache: Mutex<Cache>,
}

fn loader() -> &'static Loader {
    static LOADER: OnceLock<Loader> = OnceLock::new();
    LOADER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Job>();
        let rx = Arc::new(Mutex::new(rx));
        for _ in 0..WORKERS {
            let rx = rx.clone();
            std::thread::spawn(move || loop {
                let job = match rx.lock().unwrap().recv() {
                    Ok(j) => j,
                    Err(_) => return,
                };
                if !(job.wanted)() {
                    continue;
                }
                let px = bytes(&job.url).and_then(|data| decode(&data, job.shape));
                if (job.wanted)() {
                    (job.done)(px);
                }
            });
        }
        Loader {
            tx: Mutex::new(tx),
            cache: Mutex::default(),
        }
    })
}

fn bytes(url: &str) -> Option<Arc<Vec<u8>>> {
    let l = loader();
    if let Some(b) = l.cache.lock().unwrap().data.get(url) {
        return Some(b.clone());
    }
    let data = Arc::new(match url.strip_prefix("file://") {
        // Las de los vídeos descargados (ver `library`).
        Some(path) => std::fs::read(path).ok()?,
        None if crate::net::offline() => return None,
        None => crate::youtube::fetch_bytes(url).ok()?,
    });
    let mut c = l.cache.lock().unwrap();
    if c.data.insert(url.to_string(), data.clone()).is_none() {
        c.order.push_back(url.to_string());
        c.bytes += data.len();
        while c.bytes > CACHE_BYTES {
            let Some(old) = c.order.pop_front() else {
                break;
            };
            if let Some(d) = c.data.remove(&old) {
                c.bytes -= d.len();
            }
        }
    }
    Some(data)
}

fn decode(data: &[u8], shape: Shape) -> Option<Pixels> {
    let mut img = image::load_from_memory(data).ok()?;
    if shape != Shape::Sheet && img.width() > MAX_WIDTH {
        img = img.thumbnail(MAX_WIDTH, MAX_WIDTH * 4);
    }
    if shape == Shape::Wide {
        img = widen(img);
    }
    let (w, h) = (img.width(), img.height());
    Some(if img.color().has_alpha() {
        Pixels::Rgba(SharedPixelBuffer::clone_from_slice(
            img.to_rgba8().as_raw(),
            w,
            h,
        ))
    } else {
        Pixels::Rgb(SharedPixelBuffer::clone_from_slice(
            img.to_rgb8().as_raw(),
            w,
            h,
        ))
    })
}

/// Un vídeo vertical en una tarjeta apaisada: en 16:9, con los lados
/// rellenos con la propia imagen difuminada y oscurecida (como hace YouTube
/// en algunas). Vale para las verticales (los Shorts) y para las que YouTube
/// da con franjas negras a los lados. Las demás quedan igual.
fn widen(img: DynamicImage) -> DynamicImage {
    let (w, h) = (img.width(), img.height());
    let content = if h > w {
        img
    } else {
        // Franjas negras: columnas enteras casi negras en los dos lados.
        let rgb = img.to_rgb8();
        let dark = |x: u32| {
            (0..h)
                .step_by(3)
                .all(|y| rgb.get_pixel(x, y).0.iter().all(|&c| c < 24))
        };
        let left = (0..w / 2).find(|&x| !dark(x)).unwrap_or(0);
        let right = (w / 2..w).rev().find(|&x| !dark(x)).map_or(w, |x| x + 1);
        let inner = right.saturating_sub(left);
        // Sólo si es claramente un vídeo vertical o cuadrado con franjas
        // (no una escena oscura).
        if left < w / 8 || w - right < w / 8 || inner * 10 > h * 14 {
            return img;
        }
        img.crop_imm(left, 0, inner, h)
    };
    let height = content.height().min(MAX_WIDTH * 9 / 16);
    let width = height * 16 / 9;
    // El fondo: la imagen recortada a 16:9 en pequeño, difuminada y
    // ampliada (un difuminado grande, barato), y algo más oscura.
    let mut out = content
        .resize_to_fill(32, 18, FilterType::Triangle)
        .blur(1.2)
        .resize_exact(width, height, FilterType::Triangle)
        .brighten(-40)
        .to_rgb8();
    let front = content
        .resize(width, height, FilterType::Triangle)
        .to_rgb8();
    image::imageops::overlay(
        &mut out,
        &front,
        ((width - front.width()) / 2).into(),
        ((height - front.height()) / 2).into(),
    );
    DynamicImage::ImageRgb8(out)
}

/// Pide una imagen; `done` se llama desde otro hilo si se obtiene y todavía
/// interesa (`wanted`: no se ha salido de la página ni quedado lejos).
pub fn request(
    url: &str,
    wanted: impl Fn() -> bool + Send + 'static,
    done: impl FnOnce(Pixels) + Send + 'static,
) {
    send(url, Shape::Plain, Box::new(wanted), if_some(done));
}

/// Como `request`, para una tarjeta apaisada (ver `widen`).
pub fn request_wide(
    url: &str,
    wanted: impl Fn() -> bool + Send + 'static,
    done: impl FnOnce(Pixels) + Send + 'static,
) {
    send(url, Shape::Wide, Box::new(wanted), if_some(done));
}

/// Una hoja de storyboard entera, sin reducir: sus fotogramas se recortan al
/// mostrarlos (ver `seek_hover`). También avisa si falla.
pub fn request_sheet(
    url: &str,
    wanted: impl Fn() -> bool + Send + 'static,
    done: impl FnOnce(Option<Pixels>) + Send + 'static,
) {
    send(url, Shape::Sheet, Box::new(wanted), Box::new(done));
}

fn if_some(done: impl FnOnce(Pixels) + Send + 'static) -> Done {
    Box::new(|px| {
        if let Some(px) = px {
            done(px);
        }
    })
}

fn send(url: &str, shape: Shape, wanted: Wanted, done: Done) {
    if url.is_empty() {
        return;
    }
    let _ = loader().tx.lock().unwrap().send(Job {
        url: url.to_string(),
        shape,
        wanted,
        done,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};

    /// Verticales y con franjas negras, a 16:9; una escena oscura, igual.
    #[test]
    fn widen_vertical() {
        let vertical = DynamicImage::ImageRgb8(RgbImage::from_pixel(270, 480, Rgb([200, 40, 40])));
        let out = widen(vertical);
        assert_eq!((out.width(), out.height()), (480, 270));
        // El centro, la imagen; los lados, su color más oscuro.
        let (c, side) = (
            out.to_rgb8().get_pixel(240, 135).0,
            out.to_rgb8().get_pixel(10, 135).0,
        );
        assert_eq!(c, [200, 40, 40]);
        assert!(side[0] < 200 && side[0] > 100, "{side:?}");

        let mut barred = RgbImage::new(320, 180);
        for x in 110..210 {
            for y in 0..180 {
                barred.put_pixel(x, y, Rgb([30, 200, 30]));
            }
        }
        let out = widen(DynamicImage::ImageRgb8(barred));
        assert!(out.to_rgb8().get_pixel(5, 90).0[1] > 60, "lados rellenos");

        let mut dark = RgbImage::new(320, 180);
        for x in 10..310 {
            dark.put_pixel(x, 90, Rgb([90, 90, 90]));
        }
        let out = widen(DynamicImage::ImageRgb8(dark.clone()));
        assert_eq!(out.to_rgb8().as_raw(), dark.as_raw());
    }
}
