//! Esqueleto compartido de persistencia JSON versionada.
//!
//! Lo usan [`crate::progress`] y [`crate::history`]: clasificación del
//! fichero en disco ([`Origin`]), preservación de bytes antes de pisar
//! ([`preserve`], copia con fsync — nunca renombre) y guardado durable
//! ([`save`], sobre [`crate::util::write_durable`]). El formato de los datos
//! (clave `version`, decodificación del cuerpo) lo define cada módulo vía
//! [`Schema`]; aquí sólo vive la máquina de estados común.

use std::io::ErrorKind;
use std::path::Path;

use serde_json::{Map, Value};

use crate::util::write_durable;

/// Estado del fichero tal cual estaba en disco al cargar.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum Origin {
    /// No existía.
    #[default]
    Fresh,
    /// Formato antiguo válido (todavía con datos del usuario).
    Legacy,
    /// Esta misma versión, escrito aquí.
    Current,
    /// Existía pero era ilegible: los bytes se preservan antes de pisar.
    Corrupt,
    /// Escrito por una versión futura del formato: esta sesión no escribe.
    Locked,
}

/// Resultado de decodificar el cuerpo del formato.
///
/// `Clean`: el fichero íntegro decodifica sin sorpresas.
/// `Salvaged`: había datos válidos pero alguno ilegible — el clasificador
/// marcará [`Origin::Corrupt`] (los bytes completos se preservarán al primer
/// guardado) aunque los datos válidos sigan utilizándose.
pub(crate) enum Decoded<T> {
    Clean(T),
    Salvaged(T),
}

/// Contrato de decodificación de un fichero concreto. Las funciones son puras
/// (sobre los datos leídos) y la `None` final significa «cuerpo incompatible»
/// → el fichero entero se considera [`Origin::Corrupt`].
pub(crate) struct Schema<T> {
    /// Versión que escribe esta build. Una mayor implica [`Origin::Locked`].
    pub version: u64,
    /// Raíz alternativa del formato antiguo (para history: un array desnudo).
    pub legacy: fn(Vec<Value>) -> Option<Decoded<T>>,
    /// Objeto raíz con la versión esperada; muta para consumir las claves.
    pub current: fn(&mut Map<String, Value>) -> Option<Decoded<T>>,
}

/// Por encima de esto ni se intenta parsear (JSON gigante = corrupción).
const CAP: u64 = 4 * 1024 * 1024;

/// Clasifica el fichero y decodifica según `s`. Nunca escribe: el `Err` de
/// lectura (permisos/medio) significa bloqueado para toda la sesión.
#[cfg(test)]
/// Igual que [`load`] pero sobre bytes ya leídos (el nodo de prueba lo usa
/// para pasar ficheros sintéticos sin tocar disco).
pub(crate) fn load_bytes<T: Default>(bytes: &[u8], s: &Schema<T>) -> (T, Origin) {
    classify(bytes, s)
}

/// Clasifica y decodifica unos bytes concretos.
fn classify<T: Default>(b: &[u8], s: &Schema<T>) -> (T, Origin) {
    if b.len() as u64 > CAP {
        return (T::default(), Origin::Corrupt);
    }
    match serde_json::from_slice::<Value>(b) {
        // La versión se comprueba ANTES que el cuerpo: un formato futuro
        // bloquea aunque sus contenidos no decodifiquen como los nuestros.
        Ok(Value::Array(a)) => match (s.legacy)(a) {
            Some(Decoded::Clean(t)) => (t, Origin::Legacy),
            Some(Decoded::Salvaged(t)) => (t, Origin::Corrupt),
            None => (T::default(), Origin::Corrupt),
        },
        Ok(Value::Object(mut o)) => match o.get("version").and_then(Value::as_u64) {
            Some(v) if v > s.version => (T::default(), Origin::Locked),
            Some(v) if v == s.version => match (s.current)(&mut o) {
                Some(Decoded::Clean(t)) => (t, Origin::Current),
                Some(Decoded::Salvaged(t)) => (t, Origin::Corrupt),
                None => (T::default(), Origin::Corrupt),
            },
            // Versión perdida, cero o menor no reconocida: corrupto.
            _ => (T::default(), Origin::Corrupt),
        },
        _ => (T::default(), Origin::Corrupt),
    }
}

pub(crate) fn load<T: Default>(path: &Path, s: &Schema<T>) -> (T, Origin) {
    match std::fs::read(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => (T::default(), Origin::Fresh),
        // Permiso/medio: bloquea la escritura, no pierde nada.
        Err(_) => (T::default(), Origin::Locked),
        Ok(b) => classify(&b, s),
    }
}

/// Motivo del fracaso de un guardado (el llamador lo traduce a su mensaje).
#[derive(Debug)]
pub(crate) enum SaveErr {
    /// El fichero es de una versión futura: esta sesión no escribe.
    Locked,
    /// Fallo de E/S (preservación o escritura): todo queda como estaba.
    Io(std::io::Error),
}

/// Guarda `bytes` con el cuidado que pide el origen. Preserva el fichero
/// previo (copiándolo, no renombrándolo) si venía de un formato distinto o
/// ilegible; el origen pasa a [`Origin::Current`] sólo si la escritura dura
/// tuvo éxito. Con fallo, nada cambia y el intento se puede repetir.
pub(crate) fn save(path: &Path, origin: &mut Origin, bytes: &[u8]) -> Result<(), SaveErr> {
    // Invariante: no escribir algo que la próxima carga clasificaría corrupto.
    if bytes.len() as u64 > CAP {
        return Err(SaveErr::Io(std::io::Error::new(
            ErrorKind::FileTooLarge,
            "contenido por encima del tope",
        )));
    }
    match *origin {
        Origin::Locked => return Err(SaveErr::Locked),
        Origin::Legacy => preserve(path, "v1").map_err(SaveErr::Io)?,
        Origin::Corrupt => preserve(path, "corrupt").map_err(SaveErr::Io)?,
        Origin::Fresh | Origin::Current => {}
    }
    write_durable(path, bytes).map_err(SaveErr::Io)?;
    *origin = Origin::Current;
    Ok(())
}

/// Copia `path` a un sidecar `<base>.<tag>.bak[.<n>]` ANTES de que otra
/// operación lo pise. Es COPIA (no renombre): si esto falla, el original
/// sigue intacto. Si ya existe una copia idéntica, sólo asegura fsync; un
/// respaldo distinto nunca se pisa.
pub(crate) fn preserve(path: &Path, tag: &str) -> std::io::Result<()> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        // Nada que preservar (desapareció desde la carga): continuar.
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let base = path
        .file_name()
        .and_then(|x| x.to_str())
        .unwrap_or_default();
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
                return write_durable(&destino, &bytes);
            }
            Err(e) => return Err(e),
        }
    }
    Err(ErrorKind::AlreadyExists.into())
}

/// Borra los sidecars (respaldos y corruptos) de ese fichero.
pub(crate) fn remove_sidecars(path: &Path) {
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
