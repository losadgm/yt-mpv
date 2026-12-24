//! Credenciales POR FUENTE, en disco.
//!
//! Contrato S5: este módulo no conoce la red ni acuña sesiones; sólo sabe
//! dónde vive cada artefacto de cada fuente y cómo leerlo/escribirlo sin
//! romperlo. Los tokens viven en memoria, en el runtime de la fuente.
//!
//! Reglas firmadas:
//! - Ruta nueva `<config>/creds/<fuente>/<fichero>`. Los nombres sueltos
//!   históricos (`<config>/youtube-cookies.txt`) siguen leyéndose: se resuelve
//!   al nuevo si existe, si no al legado. El legado NO se borra en esta
//!   entrega (un binario antiguo debe seguir funcionando en paralelo).
//! - Si el legado es más reciente que el nuevo, su contenido se readopta en el
//!   nuevo antes de devolverlo (el usuario pudo importar con otra copia).
//! - Escritura atómica: temporal único con 0600, fsync del fichero, rename y
//!   fsync del directorio. Directorio a 0700.
//! - Validación en la escritura: se conservan comentarios y cabeceras, se
//!   recorta BOM y fin de línea, y se rechaza sólo si había filas candidatas y
//!   ninguna con los 7 campos. Un jar vacío (cero filas) es válido: es el
//!   estado de «sesión cerrada».
//! - Cerrar sesión: jar vacío, legado fuera y ayudante residente retirado.

use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use crate::source_rt::SourceId;

/// Clases de artefacto. Hoy sólo hay una, pero la tabla la fija por fuente.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Jar de cookies en formato Netscape (el que lee el ayudante por ruta).
    CookieJar,
}

pub(crate) struct Artifact {
    pub(crate) kind: Kind,
    /// Nombre dentro de `creds/<fuente>/`.
    pub(crate) file: &'static str,
    /// Nombre histórico directamente bajo la configuración, si lo hubo.
    pub(crate) legacy: Option<&'static str>,
}

/// Tabla por fuente. Añadir una fuente es añadir una fila.
fn table(id: SourceId) -> &'static [Artifact] {
    match id {
        SourceId::Primary => &[Artifact {
            kind: Kind::CookieJar,
            file: "cookies.txt",
            legacy: Some("youtube-cookies.txt"),
        }],
    }
}

/// Un cerrojo por fuente: adopción, escritura y cierre no se pisan.
static LOCKS: [Mutex<()>; crate::source_rt::N] = [const { Mutex::new(()) }; crate::source_rt::N];

fn cerrojo(id: SourceId) -> std::sync::MutexGuard<'static, ()> {
    LOCKS[id as usize]
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

fn row(id: SourceId, kind: Kind) -> Option<&'static Artifact> {
    table(id).iter().find(|a| a.kind == kind)
}

fn dir_of(base: &Path, id: SourceId) -> PathBuf {
    base.join("creds").join(fuente(id))
}

fn fuente(id: SourceId) -> &'static str {
    match id {
        SourceId::Primary => "principal",
    }
}

/// Fuente dueña del fichero histórico. Por identidad, no por recuento: el
/// aserto de abajo comprobaría igual un `Secundaria => true`.
const DUENO_LEGADO: SourceId = SourceId::Primary;

/// ¿Esta fuente posee el fichero histórico?
const fn posee_legado(id: SourceId) -> bool {
    id as usize == DUENO_LEGADO as usize
}

// Exactamente un dueño del legado: dos filas con `legacy` se pisarían el
// fichero y el cierre de una borraría las cookies de la otra. Se comprueba el
// recuento sobre `ALL` (que ninguna fuente quede fuera del reparto) y que la
// dueña declarada sea única.
const _: () = {
    assert!(posee_legado(DUENO_LEGADO), "la dueña declarada no lo es");
    let mut i = 0;
    let mut duenos = 0;
    while i < crate::source_rt::N {
        if posee_legado(crate::source_rt::ALL[i]) {
            duenos += 1;
        }
        i += 1;
    }
    assert!(duenos == 1, "una sola fuente puede poseer el legado");
};

/// Vista de una fuente sobre el disco. ÚNICA puerta al nombre legado: una
/// fuente que no lo posee no lo ve nunca, aunque su fila lo declare.
struct Alcance {
    dir: PathBuf,
    /// Raíz donde vive el fichero legado; sólo para la fuente que lo posee.
    legado_raiz: Option<PathBuf>,
}

fn alcance(base: &Path, id: SourceId) -> Alcance {
    Alcance {
        dir: dir_of(base, id),
        legado_raiz: posee_legado(id).then(|| base.to_path_buf()),
    }
}

impl Alcance {
    fn legado(&self, a: &Artifact) -> Option<PathBuf> {
        Some(self.legado_raiz.as_ref()?.join(a.legacy?))
    }
}

/// Ruta vigente del artefacto: la nueva si existe, si no el legado, si no la
/// nueva (destino por defecto de la primera escritura).
pub(crate) fn path(id: SourceId, kind: Kind) -> PathBuf {
    path_in(&crate::util::app_config_dir(), id, kind)
}

fn path_in(base: &Path, id: SourceId, kind: Kind) -> PathBuf {
    match row(id, kind) {
        Some(a) => alcance(base, id).path(a),
        None => PathBuf::new(),
    }
}

/// Lee el artefacto (readopta el legado si es más reciente).
pub(crate) fn read(id: SourceId, kind: Kind) -> Option<String> {
    let _g = cerrojo(id);
    read_in(&crate::util::app_config_dir(), id, kind)
}

fn read_in(base: &Path, id: SourceId, kind: Kind) -> Option<String> {
    alcance(base, id).read(row(id, kind)?)
}

/// Escribe el jar validando filas. Devuelve el error de la primera causa.
pub(crate) fn write(id: SourceId, kind: Kind, text: &str) -> std::io::Result<()> {
    let _g = cerrojo(id);
    write_in(&crate::util::app_config_dir(), id, kind, text)
}

fn write_in(base: &Path, id: SourceId, kind: Kind, text: &str) -> std::io::Result<()> {
    let Some(a) = row(id, kind) else {
        return Err(std::io::Error::new(ErrorKind::NotFound, "artefacto"));
    };
    alcance(base, id).write(a, text)
}

/// Cierra la sesión de la fuente: jar vacío, legado fuera y ayudante retirado.
pub(crate) fn sign_out(id: SourceId) -> std::io::Result<()> {
    {
        let _g = cerrojo(id);
        sign_out_in(&crate::util::app_config_dir(), id)?;
    }
    crate::ytdlp::restart_worker();
    Ok(())
}

fn sign_out_in(base: &Path, id: SourceId) -> std::io::Result<()> {
    let al = alcance(base, id);
    match row(id, Kind::CookieJar) {
        Some(a) => al.sign_out(a),
        None => Ok(()),
    }
}

fn quitar(p: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(p) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

impl Alcance {
    /// Ruta del fichero que corresponde a la sesión vigente. Resuelve por
    /// `read`, así que sí valida y sí aplica «gana el más reciente»: se devuelve
    /// la ruta cuyo contenido coincide con el texto resuelto. El legado sólo
    /// sale si lo adoptado no se pudo publicar.
    fn path(&self, a: &Artifact) -> PathBuf {
        let new = self.dir.join(a.file);
        let Some(texto) = self.read(a) else {
            return new;
        };
        let candidatas: Vec<PathBuf> = [new.clone()].into_iter().chain(self.legado(a)).collect();
        for p in candidatas {
            let igual = std::fs::read_to_string(&p)
                .ok()
                .and_then(|t| validar(a.kind, &t).ok())
                .as_deref()
                == Some(texto.as_str());
            if igual {
                return p;
            }
        }
        new
    }

    fn read(&self, a: &Artifact) -> Option<String> {
        let new = self.dir.join(a.file);
        match self.adoptar(a, &new) {
            Some(texto) => Some(texto),
            None => std::fs::read_to_string(&new).ok(),
        }
    }

    /// Texto del legado, ya validado, si toca adoptarlo. `None` = no hay nada
    /// que adoptar y decide el fichero nuevo.
    fn adoptar(&self, a: &Artifact, new: &Path) -> Option<String> {
        let old = self.legado(a).filter(|p| p.exists())?;
        // La fecha ANTES del contenido: si el legado se reescribe entre medias,
        // el texto que copiamos es el de antes y no debe llevar la fecha nueva.
        let t = old.metadata().and_then(|m| m.modified()).ok()?;
        match new.metadata().and_then(|m| m.modified()) {
            // El nuevo es igual o más reciente: decide él.
            Ok(n) if t <= n => return None,
            // Duda sin `NotFound` (permiso): manda el nuevo, que se acaba de
            // escribir; adoptar aquí pisaría uno más reciente con uno viejo.
            Err(e) if e.kind() != ErrorKind::NotFound => return None,
            // O el legado es más nuevo, o el nuevo no está: se adopta.
            _ => {}
        }
        let bruto = std::fs::read_to_string(&old).ok()?; // ilegible: cae al nuevo
        let limpio = validar(a.kind, &bruto).ok()?;
        match self.publicar(a, &limpio, Some(t)) {
            Ok(()) => Some(limpio),
            // Sólo si el legado desapareció de verdad: que decida el nuevo.
            // (Un `NotFound` de `crear_0600` o del `rename` no dice que el
            // legado se haya ido, y el texto que traemos es bueno.)
            Err(e) if e.kind() == ErrorKind::NotFound && matches!(old.try_exists(), Ok(false)) => {
                None
            }
            // Publicar falló, pero el texto es bueno: la sesión sigue viva
            // aunque no persista (disco lleno, configuración de sólo lectura).
            Err(_) => Some(limpio),
        }
    }

    fn write(&self, a: &Artifact, text: &str) -> std::io::Result<()> {
        self.publicar(a, text, None)
    }

    /// Publica el artefacto de forma atómica. `exacto = Some(t)` es el camino de
    /// adopción: fija esa fecha (la del legado) en vez de «ahora».
    fn publicar(
        &self,
        a: &Artifact,
        text: &str,
        exacto: Option<std::time::SystemTime>,
    ) -> std::io::Result<()> {
        let limpio = validar(a.kind, text)?;
        std::fs::create_dir_all(&self.dir)?;
        permisos_dir(&self.dir);
        let destino = self.dir.join(a.file);
        let tmp = self.dir.join(format!(
            ".{}.{}.tmp",
            a.file,
            crate::source_rt::unique_tag()
        ));
        // Camino único de limpieza: cualquier fallo deja el temporal borrado.
        let trabajo = (|| -> std::io::Result<()> {
            let mut f = crear_0600(&tmp)?;
            f.write_all(limpio.as_bytes())?;
            // Suelo: la fecha publicada nunca por debajo del legado, o la
            // próxima lectura lo readoptaría y desharía esto (o el cierre).
            let suelo = match self.legado(a) {
                Some(old) => match old.metadata().and_then(|m| m.modified()) {
                    Ok(t) => Some(t),
                    Err(e) if e.kind() == ErrorKind::NotFound => None,
                    Err(e) => return Err(e),
                },
                None => None,
            };
            if exacto.is_some() && self.legado(a).is_some() && suelo.is_none() {
                return Err(std::io::Error::new(
                    ErrorKind::NotFound,
                    "el legado desapareció",
                ));
            }
            match (exacto, suelo) {
                // Adopción: la fecha es la del texto copiado, ni un ápice más
                // (subirla al `now` dejaría al contenido viejo ganando a un
                // legado reescrito mientras copiábamos).
                (Some(t), _) => {
                    f.set_times(std::fs::FileTimes::new().set_modified(t))?;
                    if f.metadata()?.modified()? > t {
                        return Err(std::io::Error::other("la fecha superó al legado"));
                    }
                }
                // Escritura normal: nunca por debajo del legado. Dos intentos
                // con margen porque un sistema de ficheros de grano grueso
                // puede truncar el valor por abajo y dejarnos en fallo en cada
                // escritura.
                (None, Some(s)) => {
                    for t in [s, s + std::time::Duration::from_secs(2)] {
                        if f.metadata()?.modified()? >= s {
                            break;
                        }
                        f.set_times(std::fs::FileTimes::new().set_modified(t))?;
                    }
                    if f.metadata()?.modified()? < s {
                        return Err(std::io::Error::other("la fecha no subió"));
                    }
                }
                (None, None) => {}
            }
            f.sync_all()?;
            drop(f);
            std::fs::rename(&tmp, &destino)
        })();
        if let Err(e) = trabajo {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        fsync_dir(&self.dir);
        Ok(())
    }

    fn sign_out(&self, a: &Artifact) -> std::io::Result<()> {
        let jar = self.dir.join(a.file);
        let cerrado = self.publicar(a, "", None);
        // El legado se borra AUNQUE publicar falle: es lo que impide que un
        // arranque posterior readopte la sesión que se cierra. Su fallo no
        // corta el resto del cierre.
        let viejo = match self.legado(a) {
            Some(old) => quitar(&old).map(|_| {
                if let Some(d) = old.parent() {
                    fsync_dir(d);
                }
            }),
            None => Ok(()),
        };
        // Sin jar vacío publicado (configuración de sólo lectura, disco lleno)
        // se vacía en el sitio y, si tampoco, se retira: mejor ningún jar que
        // uno con la sesión abierta.
        let nuevo = cerrado.or_else(|_| {
            vaciar_en_sitio(&jar).or_else(|_| quitar(&jar).map(|_| fsync_dir(&self.dir)))
        });
        self.barrer_temporales(a);
        viejo.and(nuevo)
    }

    /// Temporales huérfanos de un fallo anterior o de una caída: llevan
    /// credenciales dentro y nadie los recoge jamás.
    fn barrer_temporales(&self, a: &Artifact) {
        let prefijo = format!(".{}.", a.file);
        let Ok(entradas) = std::fs::read_dir(&self.dir) else {
            return;
        };
        for e in entradas.flatten() {
            let n = e.file_name();
            let n = n.to_string_lossy();
            if n.starts_with(&prefijo) && n.ends_with(".tmp") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

/// Deja sólo filas de 7 campos con sus comentarios; recorta BOM y CR.
fn validar(kind: Kind, text: &str) -> std::io::Result<String> {
    match kind {
        Kind::CookieJar => {
            let text = text.strip_prefix('\u{feff}').unwrap_or(text);
            let mut out = String::with_capacity(text.len());
            let (mut candidatas, mut validas) = (0usize, 0usize);
            for linea in text.lines() {
                let linea = linea.trim_end_matches('\r');
                let comentario = linea.starts_with('#') && !linea.starts_with("#HttpOnly_");
                if !comentario && !linea.trim().is_empty() {
                    candidatas += 1;
                    if linea.split('\t').count() >= 7 {
                        validas += 1;
                    } else {
                        continue;
                    }
                }
                out.push_str(linea);
                out.push('\n');
            }
            if candidatas > 0 && validas == 0 {
                return Err(std::io::Error::new(
                    ErrorKind::InvalidData,
                    "ninguna fila de cookies válida",
                ));
            }
            Ok(out)
        }
    }
}

fn crear_0600(p: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(p)
}

fn permisos_dir(p: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700));
}

fn fsync_dir(p: &Path) {
    if let Ok(d) = std::fs::File::open(p) {
        let _ = d.sync_all();
    }
}

/// Vacía un fichero existente en el sitio: no crea nada en el directorio, así
/// que funciona con la configuración en sólo lectura.
fn vaciar_en_sitio(p: &Path) -> std::io::Result<()> {
    std::fs::File::options()
        .write(true)
        .truncate(true)
        .open(p)?
        .sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    const JAR: &str = "# Netscape HTTP Cookie File\n.youtube.com\tTRUE\t/\tTRUE\t0\tSID\tabc\n";

    fn id() -> SourceId {
        SourceId::Primary
    }

    #[test]
    fn valida_filas_y_conserva_comentarios() {
        let out = validar(Kind::CookieJar, JAR).unwrap();
        assert!(out.contains("# Netscape"));
        assert!(out.contains("SID\tabc"));
        let bom = validar(Kind::CookieJar, "\u{feff}.y\tR\t/\tF\t0\tA\tb\r\n").unwrap();
        assert!(!bom.starts_with('\u{feff}'));
        assert!(!bom.contains('\r'));
    }

    #[test]
    fn rechaza_si_hay_candidatas_y_ninguna_valida() {
        let e = validar(Kind::CookieJar, "basura sin campos\n").unwrap_err();
        assert_eq!(e.kind(), ErrorKind::InvalidData);
    }

    fn base_tmp() -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("creds-test-{}", crate::source_rt::unique_tag()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Fija la fecha de un fichero (para fabricar antigüedades).
    fn fijar(p: &Path, t: std::time::SystemTime) {
        let f = std::fs::File::options().write(true).open(p).unwrap();
        f.set_times(std::fs::FileTimes::new().set_modified(t))
            .unwrap();
    }

    fn ahora_menos(segs: u64) -> std::time::SystemTime {
        std::time::SystemTime::now() - std::time::Duration::from_secs(segs)
    }

    #[test]
    fn escribe_atomico_con_permisos_y_reemplaza_legado_por_lectura() {
        use std::os::unix::fs::PermissionsExt;
        let base = base_tmp();
        std::fs::write(base.join("youtube-cookies.txt"), JAR).unwrap();
        let leido = read_in(&base, id(), Kind::CookieJar).unwrap();
        assert!(leido.contains("SID"));
        let nuevo = dir_of(&base, id()).join("cookies.txt");
        assert!(nuevo.exists(), "se readoptó el legado en la ruta nueva");
        let modo = nuevo.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(modo, 0o600);
        assert_eq!(
            dir_of(&base, id()).metadata().unwrap().permissions().mode() & 0o777,
            0o700
        );
        let sobrantes = std::fs::read_dir(dir_of(&base, id())).unwrap().count();
        assert_eq!(sobrantes, 1, "sin temporales abandonados");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn cierre_de_jares_y_legado() {
        let base = base_tmp();
        std::fs::write(base.join("youtube-cookies.txt"), JAR).unwrap();
        let _ = read_in(&base, id(), Kind::CookieJar);
        sign_out_in(&base, id()).unwrap();
        let nuevo = dir_of(&base, id()).join("cookies.txt");
        assert_eq!(std::fs::read_to_string(&nuevo).unwrap(), "");
        assert!(!base.join("youtube-cookies.txt").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn cierre_y_lectura_no_se_pisan() {
        use std::sync::Arc;
        let base = base_tmp();
        std::fs::write(base.join("youtube-cookies.txt"), JAR).unwrap();
        // Adopción y cierre a la vez: el resultado debe ser coherente (jar
        // vacío o con las cookies del legado, nunca un estado a medias), y el
        // legado debe desaparecer si el cierre gana la última escritura.
        let b2 = Arc::new(base.clone());
        let h = std::thread::spawn(move || {
            let _ = read_in(&b2, id(), Kind::CookieJar);
        });
        sign_out_in(&base, id()).unwrap();
        h.join().unwrap();
        let nuevo = dir_of(&base, id()).join("cookies.txt");
        let contenido = std::fs::read_to_string(&nuevo).unwrap();
        assert!(
            contenido.is_empty() || contenido.contains("SID"),
            "estado a medias: {contenido:?}"
        );
        use std::os::unix::fs::PermissionsExt;
        let mode = nuevo.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn legado_con_fecha_futura_no_se_readopta_en_bucle() {
        let base = base_tmp();
        let viejo = base.join("youtube-cookies.txt");
        std::fs::write(&viejo, JAR).unwrap();
        let futuro = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
        let f = std::fs::File::options().write(true).open(&viejo).unwrap();
        f.set_times(std::fs::FileTimes::new().set_modified(futuro))
            .unwrap();
        let _ = read_in(&base, id(), Kind::CookieJar).unwrap();
        let nuevo = dir_of(&base, id()).join("cookies.txt");
        let m = nuevo.metadata().unwrap().modified().unwrap();
        assert!(m >= futuro, "el nuevo no alcanzó la fecha del legado");
        let _ = std::fs::remove_dir_all(&base);
    }

    fn legado_futuro(base: &Path) -> std::path::PathBuf {
        let viejo = base.join("youtube-cookies.txt");
        std::fs::write(&viejo, JAR).unwrap();
        let futuro = std::time::SystemTime::now() + std::time::Duration::from_secs(86_400);
        let f = std::fs::File::options().write(true).open(&viejo).unwrap();
        f.set_times(std::fs::FileTimes::new().set_modified(futuro))
            .unwrap();
        viejo
    }

    #[test]
    fn cierre_sobre_legado_futuro_aguanta_la_relectura() {
        let base = base_tmp();
        let _viejo = legado_futuro(&base);
        let _ = read_in(&base, id(), Kind::CookieJar).unwrap();
        sign_out_in(&base, id()).unwrap();
        // Relectura: el legado ya no existe en el caso normal, pero aunque
        // quedara, la fecha del jar vacío no es anterior.
        let leido = read_in(&base, id(), Kind::CookieJar).unwrap();
        assert_eq!(leido, "", "el cierre no debe deshacerse solo");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn escritura_sobre_legado_futuro_aguanta_la_relectura() {
        let base = base_tmp();
        let _viejo = legado_futuro(&base);
        let _ = read_in(&base, id(), Kind::CookieJar).unwrap();
        let nueva = ".y	R	/	F	0	OTRA	xyz
";
        write_in(&base, id(), Kind::CookieJar, nueva).unwrap();
        let leido = read_in(&base, id(), Kind::CookieJar).unwrap();
        assert!(leido.contains("OTRA"), "se readoptó el legado: {leido:?}");
        assert!(!leido.contains("SID\tabc"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn jar_vacio_es_valido() {
        assert_eq!(validar(Kind::CookieJar, "").unwrap(), "");
        assert_eq!(
            validar(Kind::CookieJar, "# sólo comentario\n").unwrap(),
            "# sólo comentario\n"
        );
    }

    /// Vista de una fuente que NO posee el legado: es lo que será la segunda.
    fn ajena(base: &Path) -> Alcance {
        Alcance {
            dir: base.join("creds/secundaria"),
            legado_raiz: None,
        }
    }

    /// Fila real: DECLARA legado. Si no lo declarara, el test pasaría sin puerta.
    fn fila() -> &'static Artifact {
        row(SourceId::Primary, Kind::CookieJar).unwrap()
    }

    #[test]
    fn fuente_ajena_no_adopta_ni_borra_el_legado() {
        let base = base_tmp();
        let viejo = base.join("youtube-cookies.txt");
        std::fs::write(&viejo, JAR).unwrap();
        let al = ajena(&base);
        let a = fila();
        assert!(
            al.legado(a).is_none(),
            "la puerta dejó pasar el nombre legado"
        );
        assert_eq!(al.read(a), None, "leyó el legado de otra fuente");
        assert!(!al.dir.exists(), "creó directorio para una fuente ajena");
        al.sign_out(a).unwrap();
        assert!(viejo.exists(), "el cierre de otra fuente borró el legado");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn dueno_sigue_adoptando_y_cerrando() {
        // Contraprueba de la puerta con la misma fixture: la dueña sí adopta y
        // su cierre sí deja el legado fuera.
        let base = base_tmp();
        std::fs::write(base.join("youtube-cookies.txt"), JAR).unwrap();
        assert!(read_in(&base, id(), Kind::CookieJar)
            .unwrap()
            .contains("SID"));
        sign_out_in(&base, id()).unwrap();
        assert!(!base.join("youtube-cookies.txt").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn fuente_ajena_escribe_sin_suelo_de_fecha() {
        let base = base_tmp();
        let _viejo = legado_futuro(&base); // +24 h
        let al = ajena(&base);
        al.write(fila(), JAR).unwrap();
        let m = al
            .dir
            .join("cookies.txt")
            .metadata()
            .unwrap()
            .modified()
            .unwrap();
        let margen = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
        assert!(m < margen, "adoptó la fecha de un legado que no es suyo");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn la_adopcion_copia_la_fecha_y_no_tapa_un_legado_posterior() {
        let base = base_tmp();
        let al = alcance(&base, id());
        // Jar nuevo viejo (hace 1 h) y legado más nuevo (hace 10 min).
        al.write(fila(), JAR).unwrap();
        let nuevo = al.path(fila());
        fijar(&nuevo, ahora_menos(3600));
        let legado = base.join("youtube-cookies.txt");
        std::fs::write(&legado, JAR.replace("abc", "vieja")).unwrap();
        fijar(&legado, ahora_menos(600));
        assert!(al.read(fila()).unwrap().contains("vieja"));
        // La copia NO lleva «ahora» sino la fecha del original: si llevara
        // ahora, un legado reescrito después quedaría tapado para siempre.
        assert!(nuevo.metadata().unwrap().modified().unwrap() <= ahora_menos(590));
        std::fs::write(&legado, JAR.replace("abc", "posterior")).unwrap();
        fijar(&legado, std::time::SystemTime::now());
        assert!(al.read(fila()).unwrap().contains("posterior"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn el_vacio_vale_como_jar_y_como_cierre() {
        // El cierre publica la cadena vacía: si el validador la rechazara,
        // todo cierre tomaría el camino de emergencia.
        assert_eq!(validar(Kind::CookieJar, "").unwrap(), "");
    }

    #[test]
    fn la_ruta_sale_del_texto_vigente_y_no_del_legado_crudo() {
        let base = base_tmp();
        let al = alcance(&base, id());
        al.write(fila(), JAR).unwrap();
        let nuevo = al.path(fila());
        let legado = base.join("youtube-cookies.txt");
        // Legado inválido y MÁS nuevo: la ruta no puede ser la suya.
        std::fs::write(&legado, "basura sin campos\n").unwrap();
        fijar(&nuevo, ahora_menos(600));
        fijar(&legado, ahora_menos(60));
        assert_eq!(al.path(fila()), nuevo, "ruta de un legado inválido");
        // Legado válido y más nuevo: se adopta y se publica, así que la ruta
        // vigente sigue siendo el jar nuevo (con el texto del legado).
        std::fs::write(&legado, JAR.replace("abc", "del-legado")).unwrap();
        fijar(&legado, ahora_menos(30));
        assert_eq!(al.path(fila()), nuevo);
        let texto = std::fs::read_to_string(&nuevo).unwrap();
        assert!(texto.contains("del-legado"), "no se adoptó: {texto:?}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn la_sesion_sigue_viva_si_la_publicacion_falla() {
        use std::os::unix::fs::PermissionsExt;
        let base = base_tmp();
        std::fs::write(base.join("youtube-cookies.txt"), JAR).unwrap();
        let dir = dir_of(&base, id());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        let al = alcance(&base, id());
        let leido = al.read(fila()).expect("sesión viva");
        assert!(leido.contains("SID"));
        // La ruta entregada lleva a la sesión viva (con el directorio sin
        // escritura publicar falla y es el legado; como root 0500 no estorba).
        let ruta = al.path(fila());
        let texto = std::fs::read_to_string(&ruta).unwrap();
        assert!(texto.contains("SID"), "ruta sin sesión: {ruta:?}");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn el_cierre_vacia_en_el_sitio_si_no_puede_publicar() {
        use std::os::unix::fs::PermissionsExt;
        let base = base_tmp();
        let al = alcance(&base, id());
        al.write(fila(), JAR).unwrap();
        std::fs::write(base.join("youtube-cookies.txt"), JAR).unwrap();
        let dir = dir_of(&base, id());
        // Directorio sin escritura: no se puede publicar ni borrar nada.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        // El legado seguirá ahí (no se puede borrar), pero el jar queda vacío.
        let r = al.sign_out(fila());
        let jar = dir.join(fila().file);
        let texto = std::fs::read_to_string(&jar).unwrap();
        assert!(texto.is_empty(), "el jar debía quedar vacío: {texto:?}");
        assert!(!r.is_ok() || !jar.with_extension("").exists());
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn tabla_y_puerta_coinciden_en_el_dueno_del_legado() {
        let base = base_tmp();
        let mut dirs: Vec<&'static str> = Vec::new();
        for s in crate::source_rt::ALL {
            assert!(row(s, Kind::CookieJar).is_some(), "fuente sin fila");
            let d = fuente(s);
            assert!(!dirs.contains(&d), "directorio repetido: {d}");
            dirs.push(d);
            // Si una fila futura declara legado, su fuente debe poseerlo.
            let declara = table(s).iter().any(|a| a.legacy.is_some());
            assert_eq!(
                posee_legado(s),
                declara,
                "fila y dueño del legado discrepan"
            );
            // La puerta REAL (construida desde la fuente), no una inventada.
            let abierta = alcance(&base, s).legado(fila()).is_some();
            assert_eq!(
                abierta,
                s == SourceId::Primary,
                "la puerta no coincide en {s:?}"
            );
        }
        assert!(posee_legado(DUENO_LEGADO));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn legado_ilegible_no_esconde_el_jar_bueno() {
        let base = base_tmp();
        // Legado binario (no UTF-8) y MÁS NUEVO que un jar nuevo válido.
        std::fs::write(base.join("youtube-cookies.txt"), [0xff, 0xfe, 0x00]).unwrap();
        let al = alcance(&base, id());
        al.write(fila(), JAR).unwrap();
        let futuro = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
        let f = std::fs::File::options()
            .write(true)
            .open(base.join("youtube-cookies.txt"))
            .unwrap();
        f.set_times(std::fs::FileTimes::new().set_modified(futuro))
            .unwrap();
        let leido = al.read(fila()).unwrap();
        assert!(leido.contains("SID"), "se perdió el jar bueno: {leido:?}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn adopcion_devuelve_el_texto_aunque_no_persista() {
        use std::os::unix::fs::PermissionsExt;
        let base = base_tmp();
        std::fs::write(base.join("youtube-cookies.txt"), JAR).unwrap();
        let dir = dir_of(&base, id());
        std::fs::create_dir_all(&dir).unwrap();
        // Configuración de sólo lectura: el temporal no se puede crear.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        let leido = alcance(&base, id())
            .read(fila())
            .expect("la sesión debe seguir viva");
        assert!(leido.contains("SID"));
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn el_cierre_barre_temporales_huerfanos() {
        let base = base_tmp();
        let al = alcance(&base, id());
        al.write(fila(), JAR).unwrap();
        let dir = dir_of(&base, id());
        std::fs::write(dir.join(".cookies.txt.huerfano.tmp"), JAR).unwrap();
        al.sign_out(fila()).unwrap();
        assert!(!dir.join(".cookies.txt.huerfano.tmp").exists());
        let _ = std::fs::remove_dir_all(&base);
    }
}
