//! Punto en el que se dejó cada vídeo: se sigue desde ahí al volver a abrirlo
//! y las miniaturas lo indican con una barra, como en YouTube.

use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::util::{load_json, save_json};

/// Vídeos que se recuerdan (unos 50 bytes cada uno).
const MAX: usize = 1000;
/// Antes de esto no cuenta como empezado.
const MIN: f64 = 5.0;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Seen {
    id: String,
    pos: f64,
    len: f64,
}

impl Seen {
    /// Acabado: quedan sólo los créditos o la despedida.
    fn finished(&self) -> bool {
        self.pos >= self.len * 0.97 || self.len - self.pos < 10.0
    }
}

/// Del más antiguo al último visto.
#[derive(Default)]
struct Store {
    seen: Vec<Seen>,
    dirty: bool,
}

impl Store {
    fn find(&self, id: &str) -> Option<&Seen> {
        self.seen.iter().rev().find(|s| s.id == id)
    }

    fn note(&mut self, id: &str, pos: f64, len: f64) {
        if pos < MIN || len < 2.0 * MIN || self.find(id).is_some_and(|s| (s.pos - pos).abs() < 1.0)
        {
            return;
        }
        self.seen.retain(|s| s.id != id);
        self.seen.push(Seen {
            id: id.to_string(),
            pos: pos.round(),
            len: len.round(),
        });
        if self.seen.len() > MAX {
            self.seen.remove(0);
        }
        self.dirty = true;
    }

    fn resume(&self, id: &str) -> Option<f64> {
        self.find(id).filter(|s| !s.finished()).map(|s| s.pos)
    }

    fn fraction(&self, id: &str) -> f32 {
        self.find(id).map_or(0.0, |s| {
            if s.finished() {
                1.0
            } else {
                (s.pos / s.len) as f32
            }
        })
    }
}

fn path() -> PathBuf {
    crate::util::app_data_dir().join("progress.json")
}

fn with<R>(f: impl FnOnce(&mut Store) -> R) -> R {
    static STORE: Mutex<Option<Store>> = Mutex::new(None);
    f(STORE.lock().unwrap().get_or_insert_with(|| Store {
        seen: load_json(&path()),
        dirty: false,
    }))
}

/// Anota por dónde va un vídeo (en memoria; ver `save`).
pub fn note(id: &str, pos: f64, len: f64) {
    with(|s| s.note(id, pos, len));
}

/// Guarda lo anotado, si ha cambiado algo.
pub fn save() {
    with(|s| {
        if std::mem::take(&mut s.dirty) {
            save_json(&path(), &s.seen);
        }
    });
}

/// Segundo desde el que seguir (None: desde el principio).
pub fn resume(id: &str) -> Option<f64> {
    with(|s| s.resume(id))
}

/// Parte vista: 0 sin empezar, 1 acabado.
pub fn fraction(id: &str) -> f32 {
    with(|s| s.fraction(id))
}

pub fn clear() {
    with(|s| {
        *s = Store {
            seen: Vec::new(),
            dirty: true,
        }
    });
    save();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_and_finish() {
        let mut s = Store::default();
        s.note("a", 3.0, 600.0); // recién abierto: no cuenta
        assert_eq!((s.resume("a"), s.fraction("a")), (None, 0.0));
        s.note("a", 300.0, 600.0);
        assert_eq!((s.resume("a"), s.fraction("a")), (Some(300.0), 0.5));
        s.note("a", 595.0, 600.0);
        assert_eq!((s.resume("a"), s.fraction("a")), (None, 1.0));
        // Abrir de nuevo uno acabado no lo desmarca hasta que se ve un poco.
        s.note("a", 2.0, 600.0);
        assert_eq!(s.fraction("a"), 1.0);
        for i in 0..MAX {
            s.note(&i.to_string(), 60.0, 600.0);
        }
        assert_eq!((s.seen.len(), s.fraction("a")), (MAX, 0.0));
    }
}
