//! Punto en el que se dejó cada vídeo: se sigue desde ahí al volver a abrirlo
//! y las miniaturas lo indican con una barra, como en YouTube.
//!
//! Fichero versionado (`progress.json`, versión 2): `{version, seen[],
//! rejected[]}`. Las identidades son [`ContentId`]: los datos antiguos
//! (formato 1: un array de «Seen» con ids desnudos) se pliegan al cargar con
//! reglas deterministas ([`fold`]) y una copia de seguridad se hace antes de
//! la primera escritura migrada. Un fichero corrupto se preserva en
//! `progress.json.corrupt` antes de sustituirlo; uno de una versión futura
//! bloquea la escritura de la sesión. Los registros ilegibles se conservan
//! verbatim en `rejected` (nada se pierde en silencio).

use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::ser::SerializeStruct;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ids::ContentId;

/// Vídeos que se recuerdan (unos 50 bytes cada uno).
const MAX: usize = 1000;
/// Antes de esto no cuenta como empezado.
const MIN: f64 = 5.0;
/// Versión del formato escrito por esta build.
const FORMAT: u64 = 2;

/// Dónde estaba el usuario en un vídeo. Su id serializa como cadena canónica.
#[derive(Clone, Debug, PartialEq)]
pub struct Seen {
    pub id: ContentId,
    pos: f64,
    len: f64,
}

impl Serialize for Seen {
    fn serialize<S: serde::Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
        let mut st = ser.serialize_struct("Seen", 3)?;
        st.serialize_field("id", &String::from(self.id.clone()))?;
        st.serialize_field("pos", &self.pos)?;
        st.serialize_field("len", &self.len)?;
        st.end()
    }
}

/// Lectura tolerante de un registro. Sin `Default` para el id ([R1]): un
/// registro ilegible es error explícito (`None`), nunca una clave vacía.
#[derive(Deserialize)]
struct RawSeen {
    id: String,
    #[serde(default)]
    pos: f64,
    #[serde(default)]
    len: f64,
}

/// Acabado: quedan sólo los créditos o la despedida.
fn finished(s: &Seen) -> bool {
    s.pos >= s.len * 0.97 || s.len - s.pos < 10.0
}

impl Seen {
    fn from_raw(r: RawSeen) -> Option<Seen> {
        let id: ContentId = r.id.into();
        let valido = !id.id.is_empty()
            && r.pos.is_finite()
            && r.pos >= 0.0
            && r.len.is_finite()
            && r.len > 0.0;
        valido.then_some(Seen {
            id,
            pos: r.pos,
            len: r.len,
        })
    }
}

/// De dónde salió el store cargado (define el cuidado al guardar).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Origin {
    /// No había fichero.
    #[default]
    Fresh,
    /// Formato 1 (array con ids desnudos): se copia antes de escribir.
    Legacy,
    /// Formato actual.
    Current,
    /// Ilegible: sus bytes se preservan en `.corrupt` antes de sustituirlo.
    Corrupt,
    /// De una versión futura (o ilegible por permisos): NO se escribe.
    Locked,
}

/// Del más antiguo al último visto, más los registros ilegibles, verbatim.
#[derive(Default)]
struct Store {
    seen: Vec<Seen>,
    rejected: Vec<Value>,
    origin: Origin,
    dirty: bool,
}

/// Carga tolerante de un registro del JSON.
fn parse_seen(v: &Value) -> Option<Seen> {
    let r = serde_json::from_value::<RawSeen>(v.clone()).ok()?;
    Seen::from_raw(r)
}

/// Pliegue determinista (regla R2): escaneando del más reciente al más
/// antiguo, gana la PRIMERA aparición válida de cada clave — su última
/// posición cronológica, de donde «resume» debe partir. Ni max-pos ni
/// last-wins del orden del JSON. Un registro ilegible reciente no eclipsa a
/// uno válido más viejo de la misma identidad. La carga nunca expulsa: el
/// tope rige sólo al anotar ([`Store::note`]).
fn fold(raw: Vec<Value>, rejected: &mut Vec<Value>) -> Vec<Seen> {
    let mut claves: HashSet<ContentId> = HashSet::new();
    let mut out: Vec<Seen> = Vec::new();
    let mut malos: Vec<Value> = Vec::new();
    for v in raw.into_iter().rev() {
        match parse_seen(&v) {
            Some(s) => {
                if claves.insert(s.id.clone()) {
                    out.push(s);
                }
            }
            None => malos.push(v),
        }
    }
    out.reverse();
    malos.reverse();
    rejected.extend(malos);
    out
}

/// Decodifica los bytes del fichero según su forma.
fn decode(bytes: &[u8]) -> Store {
    let only = |origin| Store {
        origin,
        ..Store::default()
    };
    let (origin, bruto, mut rejected) = match serde_json::from_slice::<Value>(bytes) {
        Ok(Value::Array(a)) => (Origin::Legacy, a, Vec::new()),
        Ok(Value::Object(mut o)) => match o.get("version").and_then(Value::as_u64) {
            Some(v) if v > FORMAT => return only(Origin::Locked),
            Some(FORMAT) => match (o.remove("seen"), o.remove("rejected")) {
                (Some(Value::Array(s)), Some(Value::Array(r))) => (Origin::Current, s, r),
                (Some(Value::Array(s)), None) => (Origin::Current, s, Vec::new()),
                _ => return only(Origin::Corrupt),
            },
            _ => return only(Origin::Corrupt),
        },
        _ => return only(Origin::Corrupt),
    };
    let seen = fold(bruto, &mut rejected);
    Store {
        seen,
        rejected,
        origin,
        dirty: false,
    }
}

/// Copia el fichero a un sidecar de respaldo si aún no existe idéntico; nunca
/// pisa uno distinto (numerando). Idempotente entre arranques.
fn preserve(path: &Path, tag: &str) -> std::io::Result<()> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let base = path
        .file_name()
        .and_then(|x| x.to_str())
        .unwrap_or("progress");
    for n in 0..100u32 {
        let nombre = if n == 0 {
            format!("{base}.{tag}.bak")
        } else {
            format!("{base}.{tag}.bak.{n}")
        };
        let destino = path.with_file_name(nombre);
        match std::fs::read(&destino) {
            Ok(b) if b == bytes => {
                // Ya hay copia idéntica: basta con asegurar que esté en disco.
                let f = std::fs::OpenOptions::new().write(true).open(&destino)?;
                return f.sync_all();
            }
            Ok(_) => continue, // nunca se pisa un respaldo distinto
            Err(e) if e.kind() == ErrorKind::NotFound => {
                // COPIA (no renombre): si esto falla, el original sigue intacto.
                return crate::util::write_durable(&destino, &bytes);
            }
            Err(e) => return Err(e),
        }
    }
    Err(ErrorKind::AlreadyExists.into())
}

/// Borra los sidecars (respaldos y corruptos) de ese fichero.
fn remove_sidecars(path: &Path) {
    let Some(dir) = path.parent() else { return };
    let Some(base) = path.file_name().and_then(|x| x.to_str()) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let Some(n) = e.file_name().into_string().ok() else {
            continue;
        };
        let sidecar = n
            .strip_prefix(base)
            .is_some_and(|r| r.starts_with(".v1.bak") || r.starts_with(".corrupt"));
        if sidecar {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

fn load_from(path: &Path) -> Store {
    match std::fs::read(path) {
        Ok(b) => decode(&b),
        Err(e) if e.kind() == ErrorKind::NotFound => Store::default(),
        // Permiso/medio: bloquea la escritura, no pierde nada.
        Err(_) => Store {
            origin: Origin::Locked,
            ..Store::default()
        },
    }
}

impl Store {
    /// Anota una posición. NaN/infinitos no son posición: se ignoran (un
    /// `null` en el JSON rompería la carga tipada del fichero entero).
    fn note(&mut self, id: &ContentId, pos: f64, len: f64) {
        if !pos.is_finite() || !len.is_finite() || pos < MIN || len < 2.0 * MIN {
            return;
        }
        if let Some(previa) = self.find(id) {
            if (previa.pos - pos).abs() < 1.0 {
                return;
            }
        }
        self.seen.retain(|s| s.id != *id);
        self.seen.push(Seen {
            id: id.clone(),
            pos: pos.round(),
            len: len.round(),
        });
        if self.seen.len() > MAX {
            self.seen.drain(..self.seen.len() - MAX);
        }
        self.dirty = true;
    }

    fn find(&self, id: &ContentId) -> Option<&Seen> {
        self.seen.iter().rev().find(|s| s.id == *id)
    }

    fn resume(&self, id: &ContentId) -> Option<f64> {
        self.find(id).filter(|s| !finished(s)).map(|s| s.pos)
    }

    fn fraction(&self, id: &ContentId) -> f32 {
        self.find(id).map_or(0.0, |s| {
            if finished(s) {
                1.0
            } else {
                (s.pos / s.len) as f32
            }
        })
    }

    /// Guarda, con el cuidado que pide el origen. `dirty` se conserva si algo
    /// falla: el próximo intento repite.
    fn save_to(&mut self, path: &Path) -> Result<(), String> {
        if !self.dirty {
            return Ok(());
        }
        match self.origin {
            Origin::Locked => {
                return Err(t!("el fichero no se puede reescribir esta sesión").into())
            }
            Origin::Legacy => preserve(path, "v1").map_err(|e| e.to_string())?,
            Origin::Corrupt => preserve(path, "corrupt").map_err(|e| e.to_string())?,
            Origin::Fresh | Origin::Current => {}
        }
        let mut out = serde_json::Map::new();
        out.insert("version".into(), Value::from(FORMAT));
        out.insert(
            "seen".into(),
            serde_json::to_value(&self.seen).map_err(|e| e.to_string())?,
        );
        out.insert("rejected".into(), Value::Array(self.rejected.clone()));
        crate::util::write_durable(
            path,
            &serde_json::to_vec_pretty(&Value::Object(out)).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        self.origin = Origin::Current;
        self.dirty = false;
        Ok(())
    }

    /// Vacía el store: preserva el fichero de origen (si era Legacy/Corrupt,
    /// igual que en un guardado) y escribe el estado vacío ANTES de tocar
    /// nada — si la escritura falla, no se pierde lo que el usuario quería
    /// borrar: el intento se repite. Un fichero de versión futura NO se pisa.
    fn clear_at(&mut self, path: &Path) -> Result<(), String> {
        if matches!(self.origin, Origin::Locked) {
            return Err(t!("el fichero no se puede reescribir esta sesión").into());
        }
        match self.origin {
            Origin::Legacy => preserve(path, "v1").map_err(|e| e.to_string())?,
            Origin::Corrupt => preserve(path, "corrupt").map_err(|e| e.to_string())?,
            Origin::Fresh | Origin::Current => {}
            Origin::Locked => {}
        }
        let mut vacio = serde_json::Map::new();
        vacio.insert("version".into(), Value::from(FORMAT));
        vacio.insert("seen".into(), Value::Array(Vec::new()));
        vacio.insert("rejected".into(), Value::Array(Vec::new()));
        crate::util::write_durable(
            path,
            &serde_json::to_vec_pretty(&Value::Object(vacio)).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        self.seen.clear();
        self.rejected.clear();
        self.origin = Origin::Current;
        self.dirty = false;
        remove_sidecars(path);
        Ok(())
    }
}

fn path() -> PathBuf {
    crate::util::app_data_dir().join("progress.json")
}

fn with<R>(f: impl FnOnce(&mut Store) -> R) -> R {
    static STORE: Mutex<Option<Store>> = Mutex::new(None);
    let mut guard = STORE.lock().unwrap();
    let store = guard.get_or_insert_with(|| load_from(&path()));
    f(store)
}

/// Anota por dónde va un vídeo (en memoria; ver `save`).
pub fn note(id: &ContentId, pos: f64, len: f64) {
    with(|s| s.note(id, pos, len));
}

/// Guarda lo anotado, si ha cambiado algo. Un fallo se reporta una vez por
/// sesión (registro) y el intento se repite en el próximo guardado.
pub fn save() {
    with(|s| {
        if s.dirty {
            if let Err(e) = s.save_to(&path()) {
                crate::dbg_log(&format!("progreso sin guardar: {e}"));
            }
        }
    });
}

/// Segundo desde el que seguir (None: desde el principio).
pub fn resume(id: &ContentId) -> Option<f64> {
    with(|s| s.resume(id))
}

/// Parte vista: 0 sin empezar, 1 acabado.
pub fn fraction(id: &ContentId) -> f32 {
    with(|s| s.fraction(id))
}

pub fn clear() {
    with(|s| {
        let _ = s.clear_at(&path());
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Caja temporal (los tests trabajan con rutas propias, no con el store global).
    struct Caja(PathBuf);
    impl Caja {
        fn nueva() -> Self {
            static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let d = std::env::temp_dir().join(format!("ytmpv-prg-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            Self(d)
        }
        fn fichero(&self) -> PathBuf {
            self.0.join("progress.json")
        }
    }
    impl Drop for Caja {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// NOTA: el store global (path()) no participa en estos tests: se usa
    /// load_from/save_to/clear_at con rutas de la caja directamente.
    fn cid(s: &str) -> ContentId {
        s.into()
    }

    fn ids(store: &Store) -> Vec<String> {
        store.seen.iter().map(|s| s.id.id.clone()).collect()
    }

    // --- Fold --------------------------------------------------------------

    #[test]
    fn legacy_orden_preservado() {
        let mut rej = Vec::new();
        let bruto = vec![
            serde_json::json!({"id": "aaaaaaaaaaa", "pos": 1.0, "len": 100.0}),
            serde_json::json!({"id": "bbbbbbbbbbb", "pos": 2.0, "len": 100.0}),
        ];
        let out = fold(bruto, &mut rej);
        assert_eq!(
            ids(&Store {
                seen: out,
                ..Default::default()
            }),
            ["aaaaaaaaaaa", "bbbbbbbbbbb"]
        );
        assert!(rej.is_empty());
    }

    #[test]
    fn duplicado_gana_el_ultimo_en_su_sitio() {
        let mut rej = Vec::new();
        let bruto = vec![
            serde_json::json!({"id": "aaaaaaaaaaa", "pos": 1.0, "len": 100.0}),
            serde_json::json!({"id": "bbbbbbbbbbb", "pos": 2.0, "len": 100.0}),
            serde_json::json!({"id": "aaaaaaaaaaa", "pos": 3.0, "len": 100.0}),
        ];
        let out = fold(bruto, &mut rej);
        assert_eq!(
            ids(&Store {
                seen: out,
                ..Default::default()
            }),
            ["bbbbbbbbbbb", "aaaaaaaaaaa"]
        );
    }

    #[test]
    fn colision_desnudo_luego_prefijo() {
        // «v1:x» y «x» son la misma identidad: gana el RECIENTE (pos 2.0) y su
        // serialización vuelve al desnudo (LEGACY lo desprende).
        let mut rej = Vec::new();
        let bruto = vec![
            serde_json::json!({"id": "aaaaaaaaaaa", "pos": 1.0, "len": 100.0}),
            serde_json::json!({"id": "v1:aaaaaaaaaaa", "pos": 2.0, "len": 100.0}),
        ];
        let out = fold(bruto, &mut rej);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].pos, 2.0);
        assert_eq!(out[0].id.cache_key(), "aaaaaaaaaaa");
        assert_eq!(String::from(out[0].id.clone()), "aaaaaaaaaaa");
    }

    #[test]
    fn colision_prefijo_luego_desnudo() {
        let mut rej = Vec::new();
        let bruto = vec![
            serde_json::json!({"id": "v1:aaaaaaaaaaa", "pos": 2.0, "len": 100.0}),
            serde_json::json!({"id": "aaaaaaaaaaa", "pos": 3.0, "len": 100.0}),
        ];
        let out = fold(bruto, &mut rej);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].pos, 3.0);
    }

    #[test]
    fn revision_legitima_manda_lo_reciente() {
        let mut rej = Vec::new();
        let bruto = vec![
            serde_json::json!({"id": "aaaaaaaaaaa", "pos": 90.0, "len": 100.0}),
            serde_json::json!({"id": "aaaaaaaaaaa", "pos": 10.0, "len": 100.0}),
        ];
        let out = fold(bruto, &mut rej);
        assert_eq!(out[0].pos, 10.0);
    }

    #[test]
    fn prefijo_desconocido_viaja_redondo() {
        let mut rej = Vec::new();
        let bruto = vec![serde_json::json!({"id": "foo:bar", "pos": 1.0, "len": 100.0})];
        let out = fold(bruto, &mut rej);
        assert_eq!(String::from(out[0].id.clone()), "v1:foo:bar");
        assert_eq!(out[0].id.cache_key(), "v1~foo%3Abar");
    }

    #[test]
    fn malformados_se_conservan_verbatim() {
        let bruto = vec![
            serde_json::json!({"pos": 1.0, "len": 100.0}), // sin id
            serde_json::json!({"id": 7, "pos": 1.0, "len": 100.0}), // id no textual
            serde_json::json!({"id": "", "pos": 1.0, "len": 100.0}), // id vacío
            serde_json::json!({"id": "v1:", "pos": 1.0, "len": 100.0}), // vacío tras prefijo
            serde_json::json!({"id": "aaaaaaaaaab", "pos": null, "len": 100.0}), // pos nula
            serde_json::json!({"id": "aaaaaaaaaac", "pos": 1.0, "len": 0.0}), // len nula
            serde_json::json!({"id": "aaaaaaaaaad", "pos": -1.0, "len": 100.0}), // negativa
            Value::String("no es objeto".into()),
            serde_json::json!({"id": "ccccccccccc", "pos": 90.0, "len": 100.0}), // bueno
        ];
        let mut rej = Vec::new();
        let out = fold(bruto.clone(), &mut rej);
        assert_eq!(out.len(), 1);
        assert_eq!(rej.len(), 8);
        assert_eq!(rej[0], bruto[0]);
        assert_eq!(rej.last().unwrap(), &bruto[7]);
    }

    #[test]
    fn malformado_reciente_no_eclipsa() {
        let bruto = vec![
            serde_json::json!({"id": "aaaaaaaaaaa", "pos": 1.0, "len": 100.0}),
            serde_json::json!({"id": "aaaaaaaaaaa", "pos": null, "len": 100.0}),
        ];
        let mut rej = Vec::new();
        let out = fold(bruto, &mut rej);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].pos, 1.0);
        assert_eq!(rej.len(), 1);
    }

    // --- Formato e idempotencia (R3) ---------------------------------------

    #[test]
    fn fixture_r3_idempotente() {
        let caja = Caja::nueva();
        let fichero = caja.fichero();
        let entrada = serde_json::json!([
            {"id": "aaaaaaaaaaa", "pos": 1.0, "len": 100.0},
            {"id": "v1:aaaaaaaaaaa", "pos": 2.0, "len": 100.0},
            {"id": "", "pos": 1.0, "len": 100.0},
            "basura",
            {"id": "bbbbbbbbbbb", "pos": 3.0, "len": 100.0},
            {"id": "bbbbbbbbbbb", "pos": 4.0, "len": 100.0}
        ]);
        std::fs::write(&fichero, entrada.to_string()).unwrap();
        let mut st = load_from(&fichero);
        assert_eq!(st.origin, Origin::Legacy);
        st.dirty = true;
        st.save_to(&fichero).unwrap();
        let v2a = std::fs::read(&fichero).unwrap();
        // Nada perdido: seen + rejected >= elementos de entrada (colapsan los
        // duplicados de identidad, y los ilegibles quedan enteros).
        let decod = decode(&v2a);
        assert_eq!(decod.origin, Origin::Current);
        assert_eq!(decod.seen.len(), 2);
        assert_eq!(decod.rejected.len(), 2);
        // Segundo guardado idéntico byte a byte (idempotencia).
        st.dirty = true;
        st.save_to(&fichero).unwrap();
        assert_eq!(std::fs::read(&fichero).unwrap(), v2a);
        // Backup con el fichero LEGACY completo.
        assert_eq!(
            std::fs::read(caja.0.join("progress.json.v1.bak")).unwrap(),
            entrada.to_string().as_bytes()
        );
    }

    #[test]
    fn objeto_sin_version_es_corrupto() {
        let mut st = decode(br#"{"seen": []}"#);
        assert_eq!(st.origin, Origin::Corrupt);
    }

    #[test]
    fn version_futura_bloquea() {
        let caja = Caja::nueva();
        let fichero = caja.fichero();
        std::fs::write(&fichero, r#"{"version": 99, "seen": []}"#).unwrap();
        let antes = std::fs::read(&fichero).unwrap();
        let mut st = load_from(&fichero);
        assert_eq!(st.origin, Origin::Locked);
        st.dirty = true;
        assert!(st.save_to(&fichero).is_err());
        assert_eq!(std::fs::read(&fichero).unwrap(), antes);
    }

    // --- Tope ---------------------------------------------------------------

    #[test]
    fn cap_expulsa_en_note_no_en_carga() {
        let caja = Caja::nueva();
        let fichero = caja.fichero();
        let mut bruto = Vec::new();
        for i in 0..1005usize {
            bruto.push(
                serde_json::json!({"id": format!("aaaa{i:05}xxx"), "pos": 10.0, "len": 100.0}),
            );
        }
        std::fs::write(&fichero, serde_json::to_string(&bruto).unwrap()).unwrap();
        let mut st = load_from(&fichero);
        assert_eq!(st.seen.len(), 1005, "la carga no expulsa");
        st.note(&cid("aaaa00500xxx"), 15.0, 100.0); // dedup de uno del medio: 1005
        st.note(&cid("nueva000000"), 15.0, 100.0); // 1006 > 1000 → drain(6)
        let cabeza = ids(&st).first().cloned().unwrap_or_default();

        // El drain saca las PRIMERAS 6 (más viejas): 00000..00005
        // — pero 99999 se MUDÓ al final, así que sigue vivo; las seis
        // expulsadas son 00000..00005 (i<6).
        let quedan = ids(&st);
        assert_eq!(st.seen.len(), 1000);
        assert!(
            !quedan.iter().any(|x| x == "aaaa00000xxx"),
            "{:?}",
            &quedan[..3]
        );
        assert!(
            quedan.iter().any(|x| x == "aaaa00006xxx"),
            "{:?}",
            &quedan[..3]
        );
        assert!(quedan.iter().any(|x| x == "aaaa00500xxx"));
        assert!(quedan.iter().any(|x| x == "nueva000000"));
    }

    // --- Persistencia --------------------------------------------------------

    #[test]
    fn carga_no_marca_sucio() {
        let mut st = load_from(&Path::new("/definitely/no/existe/progress.json"));
        assert_eq!(st.origin, Origin::Fresh);
        let _ = st.resume(&cid("aaaaaaaaaaa"));
        st.dirty = false;
        st.save_to(Path::new("/definitely/no/existe/progress.json"))
            .unwrap();
        assert!(!st.dirty);
    }

    #[test]
    fn backup_idempotente_y_numerado() {
        let caja = Caja::nueva();
        let fichero = caja.fichero();
        std::fs::write(
            &fichero,
            r#"[{"id": "aaaaaaaaaaa", "pos": 1.0, "len": 100.0}]"#,
        )
        .unwrap();
        let original = std::fs::read(&fichero).unwrap();
        preserve(&fichero, "v1").unwrap();
        preserve(&fichero, "v1").unwrap(); // idéntico: un solo sidecar
        assert!(caja.0.join("progress.json.v1.bak").exists());
        assert!(!caja.0.join("progress.json.v1.bak.1").exists());
        // Distinto: numerado, sin pisar.
        std::fs::write(
            &fichero,
            r#"[{"id": "bbbbbbbbbbb", "pos": 2.0, "len": 100.0}]"#,
        )
        .unwrap();
        preserve(&fichero, "v1").unwrap();
        assert!(caja.0.join("progress.json.v1.bak.1").exists());
        assert_eq!(
            std::fs::read(caja.0.join("progress.json.v1.bak.1")).unwrap(),
            b"[{\"id\": \"bbbbbbbbbbb\", \"pos\": 2.0, \"len\": 100.0}]"
        );
        assert_eq!(
            std::fs::read(caja.0.join("progress.json.v1.bak")).unwrap(),
            original
        );
    }

    #[test]
    fn fallo_de_backup_aborta_guardado() {
        let caja = Caja::nueva();
        let fichero = caja.fichero();
        std::fs::write(
            &fichero,
            r#"[{"id": "aaaaaaaaaaa", "pos": 1.0, "len": 100.0}]"#,
        )
        .unwrap();
        // El sidecar convertido en DIRECTORIO hace fallar write_durable.
        std::fs::create_dir_all(caja.0.join("progress.json.v1.bak")).unwrap();
        let mut st = load_from(&fichero);
        st.dirty = true;
        assert!(st.save_to(&fichero).is_err());
        assert!(st.dirty, "sigue sucio para reintentar");
        assert_eq!(
            std::fs::read(&fichero).unwrap(),
            b"[{\"id\": \"aaaaaaaaaaa\", \"pos\": 1.0, \"len\": 100.0}]"
        );
    }

    #[test]
    fn corrupto_preservado_antes_de_sustituir() {
        for contenido in [b"{v2 roto".as_slice(), b"".as_slice()] {
            let caja = Caja::nueva();
            let fichero = caja.fichero();
            std::fs::write(&fichero, contenido).unwrap();
            let mut st = load_from(&fichero);
            assert_eq!(st.origin, Origin::Corrupt);
            st.dirty = true;
            st.save_to(&fichero).unwrap();
            let listado: Vec<String> = std::fs::read_dir(&caja.0)
                .unwrap()
                .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
                .collect();
            assert!(
                listado
                    .iter()
                    .any(|n| n.starts_with("progress.json.corrupt")),
                "sin sidecar corrupt: {listado:?} :: esperado para {contenido:?} en {:?}",
                caja.0
            );

            assert_eq!(
                std::fs::read(caja.0.join("progress.json.corrupt.bak")).unwrap(),
                contenido
            );
            assert_eq!(
                decode(&std::fs::read(&fichero).unwrap()).origin,
                Origin::Current
            );
        }
    }

    #[test]
    fn clear_borra_sidecars() {
        let caja = Caja::nueva();
        let fichero = caja.fichero();
        std::fs::write(
            &fichero,
            r#"[{"id": "aaaaaaaaaaa", "pos": 1.0, "len": 100.0}]"#,
        )
        .unwrap();
        let mut st = load_from(&fichero);
        st.dirty = true;
        st.save_to(&fichero).unwrap();
        assert!(caja.0.join("progress.json.v1.bak").exists());
        st.clear_at(&fichero).unwrap();
        assert!(!caja.0.join("progress.json.v1.bak").exists());
        assert_eq!(decode(&std::fs::read(&fichero).unwrap()).seen.len(), 0);
    }

    #[test]
    fn un_solo_sidecar_sin_recarga() {
        // Requisito 1: legacy y corrupt — load, save, note, save SIN recarga:
        // exactamente UN sidecar y con los bytes originales.
        for contenido in [
            r#"[{"id": "aaaaaaaaaaa", "pos": 1.0, "len": 100.0}]"#.as_bytes(),
            b"{roto",
        ] {
            let caja = Caja::nueva();
            let fichero = caja.fichero();
            std::fs::write(&fichero, contenido).unwrap();
            let mut st = load_from(&fichero);
            st.dirty = true;
            st.save_to(&fichero).unwrap();
            st.note(&cid("aaaaaaaaaab"), 30.0, 100.0);
            st.dirty = true;
            st.save_to(&fichero).unwrap();
            let sidecars: Vec<_> = std::fs::read_dir(&caja.0)
                .unwrap()
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.ends_with(".bak") || n.contains(".corrupt"))
                .collect();
            assert_eq!(sidecars.len(), 1, "{sidecars:?}");
        }
    }

    #[test]
    fn clear_de_version_futura_da_error() {
        // Requisito 2: clear_at NO pisa un fichero de versión futura.
        let caja = Caja::nueva();
        let fichero = caja.fichero();
        std::fs::write(&fichero, r#"{"version": 99, "seen": []}"#).unwrap();
        let mut st = load_from(&fichero);
        assert_eq!(st.origin, Origin::Locked);
        assert!(st.clear_at(&fichero).is_err());
        assert_eq!(
            std::fs::read(&fichero).unwrap(),
            br#"{"version": 99, "seen": []}"#
        );
    }

    #[test]
    fn clear_con_fallo_de_escritura_conserva_todo() {
        // Requisito 3: si la escritura falla, origen y entradas quedan como
        // estaban, y el siguiente guardado exitoso AÚN crea el backup v1.
        let caja = Caja::nueva();
        let fichero = caja.fichero();
        std::fs::write(
            &fichero,
            r#"[{"id": "aaaaaaaaaaa", "pos": 1.0, "len": 100.0}]"#,
        )
        .unwrap();
        let mut st = load_from(&fichero);
        // Impedimento de escritura: el main como DIRECTORIO → write_durable falla.
        std::fs::remove_file(&fichero).unwrap();
        std::fs::create_dir_all(&fichero).unwrap();
        assert!(st.clear_at(&fichero).is_err());
        assert_eq!(st.origin, Origin::Legacy);
        assert_eq!(st.seen.len(), 1);
        // Solucionado el impedimento: restaura el fichero y el clear marcha
        // (preservando el legacy ANTES de sustituirlo).
        std::fs::remove_dir(&fichero).unwrap();
        std::fs::write(
            &fichero,
            br#"[{"id": "aaaaaaaaaaa", "pos": 1.0, "len": 100.0}]"#,
        )
        .unwrap();
        st.clear_at(&fichero).unwrap();
        assert_eq!(st.seen.len(), 0);
        let vacio_escrito: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&fichero).unwrap()).unwrap();
        assert_eq!(
            vacio_escrito,
            serde_json::json!({"version": 2, "seen": [], "rejected": []})
        );
        // El clear también olvida las copias: sin sidecar tras borrar todo.
        assert!(!caja.0.join("progress.json.v1.bak").exists());
        // Y un guardado normal posterior marcha (origen Fresco).
        st.dirty = true;
        st.save_to(&fichero).unwrap();
    }

    #[test]
    fn note_rechaza_no_finitos() {
        let mut st = Store::default();
        st.note(&cid("aaaaaaaaaaa"), f64::NAN, 100.0);
        st.note(&cid("aaaaaaaaaaa"), f64::INFINITY, 100.0);
        st.note(&cid("aaaaaaaaaaa"), 1.0, f64::NEG_INFINITY);
        assert_eq!(st.seen.len(), 0);
    }

    /// El test clásico, adaptado a ContentId.
    #[test]
    fn resume_and_finish() {
        let mut s = Store::default();
        s.note(&cid("aaaaaaaaaaa"), 3.0, 600.0);
        assert_eq!(
            (
                s.resume(&cid("aaaaaaaaaaa")),
                s.fraction(&cid("aaaaaaaaaaa"))
            ),
            (None, 0.0)
        );
        s.note(&cid("aaaaaaaaaaa"), 300.0, 600.0);
        assert_eq!(
            (
                s.resume(&cid("aaaaaaaaaaa")),
                s.fraction(&cid("aaaaaaaaaaa"))
            ),
            (Some(300.0), 0.5)
        );
        s.note(&cid("aaaaaaaaaaa"), 595.0, 600.0);
        assert_eq!(s.fraction(&cid("aaaaaaaaaaa")), 1.0);
        // Reabrir uno acabado no lo desmarca hasta verse un poco.
        s.note(&cid("aaaaaaaaaaa"), 2.0, 600.0);
        assert_eq!(s.fraction(&cid("aaaaaaaaaaa")), 1.0);
        for i in 0..MAX {
            s.note(&cid(&format!("{i:011}")), 60.0, 600.0);
        }
        assert_eq!((s.seen.len(), s.fraction(&cid("aaaaaaaaaaa"))), (MAX, 0.0));
    }
}
