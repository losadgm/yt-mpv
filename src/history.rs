//! Diario de reproducciones (`history.json`), bajo la disciplina común de
//! [`crate::store`].
//!
//! Qué garantiza a partir de S4b (antes: un `load_json` silencioso podía
//! vaciar el historial por un JSON roto, sin aviso ni copia):
//!
//! * Envoltorio versionado `{version: 2, items: [...]}`; el formato 1 (array
//!   desnudo) sigue cargando y se copia a `<fichero>.v1.bak` antes de pisarlo.
//! * Ilegible en masa (JSON roto): los bytes completos se preservan en
//!   `<fichero>.corrupt` y la sesión continúa con historial vacío.
//! * Ítems parcialmente inválidos: los válidos cargan en orden, pero el
//!   fichero se marca corrupto para preservarse igual (nada se descarta en
//!   silencio).
//! * Versión futura: la sesión no escribe ([`store::Origin::Locked`]).
//! * Guardado durable y COMMIT A MEMORIA después de escribir: un fallo deja
//!   la memoria tal cual (el intento se repite en la próxima operación) y
//!   nunca bloquea la reproducción (se registra y se ignora).
//!
//! Los `id` siguen siendo cadenas simples: ensancharlos a identificadores
//! multi-fuente será otro paso con su propio cambio de versión.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::store::{self, Decoded, Origin, SaveErr};

/// El historial recuerda hasta este número de entradas.
pub const MAX_HISTORY: usize = 300;

/// Versión del formato escrito por esta build.
const VERSION: u64 = 2;

#[derive(Serialize, Deserialize, Clone, Default, Debug, PartialEq)]
#[serde(default)]
pub struct HistoryItem {
    pub id: String,
    pub title: String,
    pub channel: String,
    pub channel_id: String,
    pub duration: String,
}

/// Ítem válido: como mínimo un `id` no vacío (lo demás viene por defecto).
fn valido(v: &Value) -> Option<HistoryItem> {
    let it: HistoryItem = serde_json::from_value(v.clone()).ok()?;
    (!it.id.is_empty()).then_some(it)
}

fn dec_items(vals: &[Value]) -> Decoded<Vec<HistoryItem>> {
    let mut items = Vec::with_capacity(vals.len());
    let mut roto = false;
    for v in vals {
        match valido(v) {
            Some(it) => items.push(it),
            None => roto = true, // se descarta el ítem, se recuerda el daño
        }
    }
    if roto {
        Decoded::Salvaged(items)
    } else {
        Decoded::Clean(items)
    }
}

/// Formato 1: array desnudo de objetos-ítem.
fn legacy_journal(raw: Vec<Value>) -> Option<Decoded<Vec<HistoryItem>>> {
    Some(dec_items(&raw))
}

/// Formato 2: `{version, items: [...]}`. Sin `items` (o no-array): corrupto.
fn current_journal(o: &mut serde_json::Map<String, Value>) -> Option<Decoded<Vec<HistoryItem>>> {
    match o.remove("items") {
        Some(Value::Array(vals)) => Some(dec_items(&vals)),
        _ => None,
    }
}

const SCHEMA: store::Schema<Vec<HistoryItem>> = store::Schema {
    version: VERSION,
    legacy: legacy_journal,
    current: current_journal,
};

/// Estado del diario: los ítems y de dónde salió el fichero.
#[derive(Default)]
pub struct Journal {
    items: Vec<HistoryItem>,
    origin: Origin,
}

/// Serializa `items` al envoltorio v2.
fn bytes_de(items: &[HistoryItem]) -> Result<Vec<u8>, String> {
    let mut out = serde_json::Map::new();
    out.insert("version".into(), Value::from(VERSION));
    out.insert(
        "items".into(),
        serde_json::to_value(items).map_err(|e| e.to_string())?,
    );
    serde_json::to_vec_pretty(&Value::Object(out)).map_err(|e| e.to_string())
}

impl Journal {
    /// Carga y clasifica el fichero; nunca escribe.
    pub fn load_from(path: &Path) -> Journal {
        let (items, origin) = store::load(path, &SCHEMA);
        Journal { items, origin }
    }

    /// Persiste el estado ACTUAL de `self`. Éxito = fichero escrito durable y
    /// origen a «actual». Fallo = `Err` y NADA cambió (ni fichero ni origen):
    /// el llamado puede reintentar cuando quiera.
    pub fn persist(&mut self, path: &Path) -> Result<(), String> {
        let bytes = bytes_de(&self.items)?;
        store::save(path, &mut self.origin, &bytes).map_err(|e| match e {
            SaveErr::Locked => "el fichero es de una versión más nueva; no se escribe".into(),
            SaveErr::Io(e) => e.to_string(),
        })
    }

    /// Alta con deduplicación (conserva la duración previa si la nueva viene
    /// vacía) y truncado al máximo. COMMIT a memoria sólo si escribió bien.
    pub fn add(&mut self, mut item: HistoryItem, path: &Path) {
        if item.id.is_empty() || item.title.is_empty() {
            return;
        }
        let mut trial = self.items.clone();
        if let Some(pos) = trial.iter().position(|x| x.id == item.id) {
            let old = trial.remove(pos);
            if item.duration.is_empty() {
                item.duration = old.duration;
            }
        }
        trial.insert(0, item);
        trial.truncate(MAX_HISTORY);
        // Se escribe el fichero candidato SIN tocar la memoria todavía:
        let mut staged = Journal {
            items: trial,
            origin: self.origin,
        };
        match staged.persist(path) {
            Ok(()) => *self = staged,
            Err(e) => crate::dbg_log(&format!("historial sin guardar: {e}")),
        }
    }

    /// Completa la duración de un id (sólo si no tenía), guardando tras cambiar.
    pub fn set_duration(&mut self, id: &str, duration: &str, path: &Path) {
        let mut trial = self.items.clone();
        let mut changed = false;
        for x in trial.iter_mut() {
            if x.id == id && x.duration.is_empty() {
                x.duration = duration.into();
                changed = true;
                break;
            }
        }
        if !changed {
            return;
        }
        let mut staged = Journal {
            items: trial,
            origin: self.origin,
        };
        match staged.persist(path) {
            Ok(()) => *self = staged,
            Err(e) => crate::dbg_log(&format!("historial sin guardar: {e}")),
        }
    }

    /// Vacía el diario por el mismo camino de preservación; limpia la memoria
    /// (y los sidecars) sólo si el fichero quedó realmente vacío.
    pub fn clear(&mut self, path: &Path) {
        let mut staged = Journal {
            items: Vec::new(),
            origin: self.origin,
        };
        match staged.persist(path) {
            Ok(()) => {
                *self = staged;
                store::remove_sidecars(path);
            }
            Err(e) => crate::dbg_log(&format!("historial sin borrar: {e}")),
        }
    }
}

fn history_path() -> PathBuf {
    crate::util::app_data_dir().join("history.json")
}

/// Acceso exclusivo global (igual que progreso: se carga a la primera).
fn with<R>(f: impl FnOnce(&mut Journal) -> R) -> R {
    static JOURNAL: Mutex<Option<Journal>> = Mutex::new(None);
    let mut guard = JOURNAL.lock().unwrap();
    let journal = guard.get_or_insert_with(|| Journal::load_from(&history_path()));
    f(journal)
}

/// Copia para pintar la lista (la UI no retiene el candado).
pub fn snapshot() -> Vec<HistoryItem> {
    with(|j| j.items.clone())
}

/// Da de alta una reproducción; un fallo de escritura se registra y no
/// bloquea la reproducción.
pub fn add(item: HistoryItem) {
    with(|j| j.add(item, &history_path()));
}

/// Completa la duración cuando llega la de yt-dlp.
pub fn set_duration(id: &str, duration: &str) {
    with(|j| j.set_duration(id, duration, &history_path()));
}

/// Borra el historial (fichero y copias).
pub fn clear() {
    with(|j| j.clear(&history_path()));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ytmpv_hist_{tag}_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&d);
        d.join("history.json")
    }

    fn limpia(f: &Path) {
        let _ = std::fs::remove_dir_all(f.parent().unwrap());
    }

    fn it(id: &str) -> HistoryItem {
        HistoryItem {
            id: id.into(),
            title: format!("Título {id}"),
            channel: "Canal".into(),
            channel_id: "UCx".into(),
            duration: "3:21".into(),
        }
    }

    // 1) Formato 1 carga (clasificado a Corrupt si algún ítem es inválido) y
    //    el primer guardado crea v2 dejando copia del fichero original.
    #[test]
    fn legado_migra_con_copia() {
        let f = tmp("legado");
        std::fs::write(&f, r#"[{"id":"a","title":"A"}]"#).unwrap();
        let mut j = Journal::load_from(&f);
        assert_eq!(j.items.len(), 1);
        assert_eq!(j.origin, Origin::Legacy);
        j.add(it("b"), &f);
        assert_eq!(j.items[0].id, "b"); // commit en memoria tras escribir
        let v2 = std::fs::read_to_string(&f).unwrap();
        assert!(v2.contains("\"version\": 2") && v2.contains("\"b\""));
        let bak = f.with_file_name("history.json.v1.bak");
        assert_eq!(
            std::fs::read_to_string(&bak).unwrap(),
            r#"[{"id":"a","title":"A"}]"#
        );
        limpia(&f);
    }

    // 2) Ítems mezclados: los válidos cargan en orden, origen corrupto y la
    //    siguiente escritura preserva el fichero mezclado completo.
    #[test]
    fn mezcla_salva_validos_y_preserva() {
        let f = tmp("mezcla");
        let original = r#"[{"id":"a","title":"A"},"basura",42]"#;
        std::fs::write(&f, original).unwrap();
        let mut j = Journal::load_from(&f);
        assert_eq!(j.items.len(), 1);
        assert_eq!(j.items[0].id, "a");
        assert_eq!(j.origin, Origin::Corrupt);
        j.add(it("n"), &f);
        let bak = f.with_file_name("history.json.corrupt.bak");
        assert_eq!(std::fs::read_to_string(&bak).unwrap(), original);
        let v2 = std::fs::read_to_string(&f).unwrap();
        assert!(v2.contains("\"n\"")); // la sesión siguió operativa
        limpia(&f);
    }

    // 3) Versión futura: no revela ítems (no podemos fiarnos) y NO escribe.
    #[test]
    fn version_futura_bloquea_escritura() {
        let f = tmp("futura");
        let original = r#"{"version":99,"items":[{"id":"a","title":"A"}]}"#;
        std::fs::write(&f, original).unwrap();
        let mut j = Journal::load_from(&f);
        assert!(j.items.is_empty());
        assert_eq!(j.origin, Origin::Locked);
        let e = j.persist(&f).unwrap_err();
        assert!(e.contains("versión"), "{e}");
        assert_eq!(std::fs::read_to_string(&f).unwrap(), original);
        limpia(&f);
    }

    // 4) JSON roto: preserva byte a byte, sigue usable (vacío) y un fallo de
    //    escritura posterior NO altera la memoria (commit tras escribir).
    #[test]
    fn corrupto_preserva_y_memoria_intacta_en_fallo() {
        let f = tmp("roto");
        let original = "{version:2, items: [ ";
        std::fs::write(&f, original).unwrap();
        let mut j = Journal::load_from(&f);
        assert!(j.items.is_empty());
        assert_eq!(j.origin, Origin::Corrupt);
        let mut j2 = Journal::load_from(&f); // segunda vista para el caso fallo
        j2.items = vec![it("n")];
        let escribir_ok = j2.persist(&f);
        assert!(escribir_ok.is_ok());
        let bak = f.with_file_name("history.json.corrupt.bak");
        assert_eq!(std::fs::read_to_string(&bak).unwrap(), original);
        // Origen locked simulado: la memoria queda tal cual en un fallo.
        let mut jl = Journal::load_from(&f);
        jl.origin = Origin::Locked;
        let antes = jl.items.clone();
        jl.add(it("x"), &f);
        assert_eq!(jl.items, antes); // memoria sin cambios
        limpia(&f);
    }

    // 5) Alta deduplica conservando la duración previa, trunca al máximo y el
    //    borrado exitoso deja {v2, []} sin sidecars.
    #[test]
    fn alta_dedupe_trunca_y_borra_limpio() {
        let f = tmp("alta");
        let mut j = Journal::default();
        assert_eq!(j.origin, Origin::Fresh);
        let mut a = it("x");
        a.duration = String::new();
        j.add(a, &f);
        assert_eq!(j.items.len(), 1);
        let mut b = it("x");
        b.duration = "9:99".into();
        j.add(b, &f);
        assert_eq!(j.items.len(), 1);
        assert_eq!(j.items[0].duration, "9:99"); // la nueva sobrevive al dedupe
                                                 // Truncado: al insertar 2 nuevos cae el más viejo.
        j.items = (0..MAX_HISTORY)
            .rev()
            .map(|n| it(&format!("v{n}")))
            .collect();
        j.origin = Origin::Current;
        j.add(it("nuevo"), &f);
        assert_eq!(j.items.len(), MAX_HISTORY);
        assert_eq!(j.items[0].id, "nuevo");
        assert_eq!(j.items.last().unwrap().id, "v1"); // cayó "v0"
                                                      // Borrado: fichero vacío v2 y sin copias de ningún tipo.
        j.clear(&f);
        let ondisk = std::fs::read_to_string(&f).unwrap();
        assert!(ondisk.contains("\"items\": []"), "{ondisk}");
        assert!(j.items.is_empty() && j.origin == Origin::Current);
        let dir = f.parent().unwrap();
        let quedan: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().into_string().unwrap())
            .filter(|n| n != "history.json")
            .collect();
        assert!(quedan.is_empty(), "{quedan:?}");
        limpia(&f);
    }

    // 6) Tope de tamaño: un guardado cuyo resultado superaría el tope se
    //    rechaza ANTES de tocar nada (ni sidecar, ni fichero, ni memoria).
    #[test]
    fn tope_de_tamano_rechaza_sin_efectos() {
        let f = tmp("tope");
        let mut j = Journal::default();
        let enorme = HistoryItem {
            id: "x".repeat(5_000_000), // serializado muy por encima de 4 MiB
            ..it("x")
        };
        let antes = j.items.clone();
        j.add(enorme, &f);
        assert_eq!(j.items, antes); // memoria intacta
        assert!(!f.exists()); // ni fichero
        let quedan: Vec<_> = std::fs::read_dir(f.parent().unwrap())
            .unwrap()
            .flatten()
            .collect();
        assert!(quedan.is_empty(), "{quedan:?}"); // ni sidecar
        limpia(&f);
    }
}
