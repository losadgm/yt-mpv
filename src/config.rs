//! Preferencias persistentes (~/.config/yt-mpv/config.json).

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::ids::SourceId;
use crate::util;

#[derive(Clone, Debug)]
pub struct Config {
    pub download_dir: Option<PathBuf>,
    /// Otras carpetas en las que se ha descargado algo (ver `library_dirs`).
    pub library_dirs: Vec<PathBuf>,
    pub volume: f64,
    /// Calidad de reproducción: 0 automática, -1 sólo audio, N altura máxima.
    pub playback_height: i32,
    pub video_max_height: u32,
    pub video_container: i32,
    pub prefer_h264: bool,
    pub embed_subs: bool,
    pub embed_meta: bool,
    pub audio_format: i32,
    pub audio_quality: i32,
    pub sidebar_visible: bool,
    /// 0 relacionados · 1 descargas.
    pub sidebar_mode: i32,
    /// Subtítulos preferidos en el reproductor: idioma («es»), «orig»
    /// (automáticos del idioma original) o vacío (desactivados).
    pub subtitle_pref: String,
    pub subtitle_style: SubStyle,
    /// Canales seguidos (sin cuenta: sólo en este equipo).
    pub subscriptions: Vec<Subscription>,
    pub window_width: f32,
    pub window_height: f32,
    /// Ampliación de toda la interfaz (1 = la del escritorio).
    pub zoom: f32,
    /// Ancho mínimo de las tarjetas de vídeo.
    pub thumb_size: f32,
    pub panel_width: f32,
    pub hide_shorts: bool,
    /// Rendimiento del vídeo: 0 automático, 1 máxima calidad, 2 ligero.
    pub performance: i32,
    /// El modo automático ha visto que el equipo no da abasto (ver
    /// `check_frame_drops`).
    pub slow_since: u64,
    /// Protección contra bloqueos (ver `potoken`).
    pub antibot: bool,
    /// Idioma de la interfaz (ver `i18n::LANGUAGES`).
    pub language: String,
    /// Barra lateral abierta (si no, plegada: sólo iconos).
    pub sidebar_open: bool,
    pub sidebar_width: f32,
    /// Navegador del que se toma la sesión de YouTube (nombre y carpeta).
    pub account_browser: Option<(String, PathBuf)>,
    pub ytdlp_cache: Option<(PathBuf, u64, String)>,
    /// Última comprobación automática de actualizaciones de yt-dlp (Unix, s).
    pub ytdlp_checked: i64,
    /// Ya se soltaron los campos que sólo repetían el ajuste general, así que
    /// no hay que volver a hacerlo en cada arranque.
    pub herencia_normalizada: bool,
    /// Campos de nivel superior que esta compilación no conoce: se conservan
    /// tal cual al guardar.
    extra: serde_json::Map<String, serde_json::Value>,
    /// Ajustes por fuente, con su clave corta (`SourceId::key`).
    pub sources: Sources,
}

/// Ajustes de cada fuente, por clave. Hasta ahora todos son de la fuente
/// primaria, pero la clave no siempre es `"v1"`: la de la fuente de prueba no
/// existe en un binario de release, y sus datos se guardan igualmente (se
/// conservan crudos y no se resuelven).
///
/// Al guardar va envuelto en `{"guardados": {...}}`: si algún día hay que
/// cambiar lo que se guarda de otra fuente, la forma actual sigue cargando
/// sin ambigüedad.
#[derive(Default, Clone, Debug, PartialEq)]
pub struct Sources {
    guardados: BTreeMap<String, SourceCfg>,
    /// Entradas que esta compilación no sabe interpretar (clave desconocida,
    /// volátil o valor mal tipado): se conservan y se devuelven tal cual.
    crudos: BTreeMap<String, serde_json::Value>,
}

/// Lo que se escribe en disco.
#[derive(Serialize, Deserialize)]
struct SourcesGuardadas {
    #[serde(default)]
    guardados: BTreeMap<String, SourceCfg>,
    #[serde(flatten)]
    crudos: BTreeMap<String, serde_json::Value>,
}

impl From<Sources> for SourcesGuardadas {
    fn from(s: Sources) -> Self {
        Self {
            guardados: s.guardados,
            crudos: s.crudos,
        }
    }
}

impl From<SourcesGuardadas> for Sources {
    fn from(g: SourcesGuardadas) -> Self {
        Self {
            guardados: g.guardados,
            crudos: g.crudos,
        }
    }
}

#[allow(dead_code, reason = "lo usará la pestaña de ajustes por fuente")]
impl Sources {
    /// Ajustes de una fuente (por omisión si no hay ninguno). Devuelve una
    /// copia: quien los lea no puede retener un préstamo del `Config`.
    pub fn get(&self, source: SourceId) -> SourceCfg {
        self.guardados
            .get(source.key())
            .cloned()
            .unwrap_or_else(|| SourceCfg::defaults(source))
    }

    /// Igual, para leer un campo sobre la marcha (`cfg.sources.volume(id)`).
    pub fn volumen(&self, source: SourceId) -> f64 {
        self.get(source).volume.unwrap_or(80.0)
    }

    /// Para editar. La entrada nace **vacía**: sólo guarda lo que se toca, y
    /// lo que falte se hereda en `resueltos`. Si naciera con los valores por
    /// omisión, tocar un campo volvería propios todos los demás.
    pub fn get_mut(&mut self, source: SourceId) -> &mut SourceCfg {
        self.guardados.entry(source.key().to_string()).or_default()
    }

    /// Suelta los campos de la pestaña que ya dicen lo mismo que el ajuste
    /// general, para que la fuente los herede. Sin esto, una migración deja
    /// copiado todo y cambiar el ajuste general no serviría de nada.
    fn normalizar(&mut self, general: &SourceCfg) {
        for rec in self.guardados.values_mut() {
            rec.soltar_iguales(general);
        }
        self.guardados.retain(|_, r| !r.es_vacia());
    }

    /// Mete (o sobrescribe) los ajustes de una fuente ya construidos.
    pub fn poner(&mut self, source: SourceId, cfg: SourceCfg) {
        self.guardados.insert(source.key().to_string(), cfg);
    }

    /// Entradas guardadas (para las pruebas y los diagnósticos).
    pub fn guardados(&self) -> &BTreeMap<String, SourceCfg> {
        &self.guardados
    }

    /// ¿No hay nada que guardar?
    pub fn vacio(&self) -> bool {
        self.guardados.is_empty() && self.crudos.is_empty()
    }

    /// Claves guardadas que esta compilación no sabe interpretar.
    pub fn desconocidas(&self) -> impl Iterator<Item = &String> {
        self.guardados
            .keys()
            .filter(|k| SourceId::from_key(k).is_none())
    }
}

/// Ajustes de UNA fuente. Todo campo es `Option`: el valor que falta se hereda
/// del ajuste general, y cada fuente fija sólo lo que quiere cambiar.
///
/// Tolerante al valor mal tipado: el campo roto cae a su valor por omisión en
/// vez de tirar el config entero. Para eso se deserializa por un mapa de
/// valores y cada campo se prova por separado.
#[derive(Default, Clone, Debug, PartialEq)]
pub struct SourceCfg {
    pub volume: Option<f64>,
    pub playback_height: Option<i32>,
    pub video_max_height: Option<u32>,
    pub video_container: Option<i32>,
    pub prefer_h264: Option<bool>,
    pub embed_subs: Option<bool>,
    pub embed_meta: Option<bool>,
    pub audio_format: Option<i32>,
    pub audio_quality: Option<i32>,
    pub subtitle_pref: Option<String>,
    pub subtitle_style: Option<SubStyle>,
    pub hide_shorts: Option<bool>,
    pub performance: Option<i32>,
    pub antibot: Option<bool>,
    pub account_browser: Option<Option<(String, PathBuf)>>,
}

/// Genera, para el mismo listado de campos: la resolución con los valores por
/// omisión, los valores por omisión desde la app, el acceso por nombre (para
/// migrar y volcar), y el ser/de tolerante (cada campo se prova por separado;
/// el mal tipado cae a su valor por omisión en vez de tirar el config
/// entero). Un campo nuevo sin meter aquí no compila.
macro_rules! campos {
    ($($campo:ident),* $(,)?) => {
        impl SourceCfg {
            /// Rellena con los valores por omisión lo que falte. Literal
            /// completo (sin `..`): un campo nuevo sin resolver no compila.
            #[allow(dead_code, reason = "aún no lo llama la aplicación")]
fn rellenar(mut self, d: &SourceCfg) -> SourceCfg {
                $( self.$campo = self.$campo.or(d.$campo.clone()); )*
                self
            }

            /// El ajuste general entero, como registro: es contra lo que se
            /// resuelve una fuente. `source` aún no cambia nada.
            fn del_alma(c: &Config, source: SourceId) -> SourceCfg {
                let _ = source;
                SourceCfg { $( $campo: Some(c.$campo.clone()), )* }
            }

            /// Un campo por su nombre, ya como JSON.
            #[allow(dead_code, reason = "aún no lo llama la aplicación")]
fn crudo(&self, nombre: &str) -> Option<serde_json::Value> {
                match nombre {
                    $(
                        // Un `None` de fuera no es un valor: quien pregunte
                        // por él tiene que ver que no está. Un `Some(None)`
                        // sí lo es (queda como `null`).
                        stringify!($campo) => self
                            .$campo
                            .as_ref()
                            .and_then(|v| serde_json::to_value(v).ok()),
                    )*
                    _ => None,
                }
            }

            /// Suelta los campos que ya dicen lo mismo que el general.
            fn soltar_iguales(&mut self, g: &SourceCfg) {
                $( if self.$campo == g.$campo { self.$campo = None; } )*
            }

            /// ¿No fija nada?
            fn es_vacia(&self) -> bool {
                true $( && self.$campo.is_none() )*
            }

            /// Deja el campo sin valor propio, por su nombre.
            fn limpiar(&mut self, nombre: &str) {
                match nombre {
                    $( stringify!($campo) => self.$campo = None, )*
                    _ => {}
                }
            }

            /// Mete un valor JSON en el campo de ese nombre. Mal tipado no
            /// toca nada y devuelve `false`.
            pub(crate) fn meter(&mut self, nombre: &str, v: serde_json::Value) -> bool {
                match nombre {
                    $(
                        stringify!($campo) => match serde_json::from_value(v) {
                            Ok(ok) => {
                                self.$campo = Some(ok);
                                true
                            }
                            Err(_) => false,
                        },
                    )*
                    _ => false,
                }
            }

            /// Los nombres de campo, para copiarlos de punta a punta.
            #[allow(dead_code, reason = "aún no lo llama la aplicación")]
const NOMBRES: &'static [&'static str] = &[$( stringify!($campo) ),*];
        }

        impl Serialize for SourceCfg {
            fn serialize<S>(&self, ser: S) -> Result<S::Ok, S::Error>
            where
                S: serde::Serializer,
            {
                use serde::ser::SerializeMap as _;
                let mut m = ser.serialize_map(None)?;
                $( if let Some(v) = &self.$campo { m.serialize_entry(stringify!($campo), v)?; } )*
                m.end()
            }
        }

        impl<'de> Deserialize<'de> for SourceCfg {
            fn deserialize<D>(d: D) -> Result<Self, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                let v: serde_json::Value = serde::Deserialize::deserialize(d)?;

                let mut c = SourceCfg::default();
                let Some(m) = v.as_object() else { return Ok(c) };
                $(
                    if let Some(x) = m.get(stringify!($campo)) {
                        c.meter(stringify!($campo), x.clone());
                    }
                )*
                Ok(c)
            }
        }
    };
}

const MIGRADOS_V1: &[(&str, &str)] = &[
    ("volume", "volume"),
    ("playback_height", "playback_height"),
    ("video_max_height", "video_max_height"),
    ("video_container", "video_container"),
    ("prefer_h264", "prefer_h264"),
    ("embed_subs", "embed_subs"),
    ("embed_meta", "embed_meta"),
    ("audio_format", "audio_format"),
    ("audio_quality", "audio_quality"),
    ("subtitle_pref", "subtitle_pref"),
    ("subtitle_style", "subtitle_style"),
    ("hide_shorts", "hide_shorts"),
    ("performance", "performance"),
    ("antibot", "antibot"),
    ("account_browser", "account_browser"),
];

impl Config {
    /// Cuántos campos tienen ya su sitio en los ajustes de la fuente
    /// primaria (para las pruebas y los diagnósticos).
    #[allow(dead_code, reason = "aún no lo llama la aplicación")]
    pub fn migrados_v1(&self) -> usize {
        self.sources
            .guardados()
            .get(SourceId::V1.key())
            .map_or(0, |c| {
                SourceCfg::NOMBRES
                    .iter()
                    .filter(|n| c.crudo(n).is_some())
                    .count()
            })
    }

    /// Pasa a la fuente primaria lo que un config viejo aún tiene plano arriba.
    /// Lo que la fuente ya tenga allí manda (migrar dos veces da lo mismo).
    fn migrar(&mut self, crudo: &serde_json::Map<String, serde_json::Value>) {
        let mut caja = self
            .sources
            .guardados
            .get(SourceId::V1.key())
            .cloned()
            .unwrap_or_default();
        let mut cambia = false;
        for (viejo, campo) in MIGRADOS_V1 {
            if caja.crudo(campo).is_some() {
                continue;
            }
            let Some(v) = crudo.get(*viejo) else { continue };
            caja.meter(campo, v.clone());
            cambia = true;
        }
        if cambia {
            self.sources.poner(SourceId::V1, caja);
        }
    }
}

campos!(
    volume,
    playback_height,
    video_max_height,
    video_container,
    prefer_h264,
    embed_subs,
    embed_meta,
    audio_format,
    audio_quality,
    subtitle_pref,
    subtitle_style,
    hide_shorts,
    performance,
    antibot,
    account_browser,
);

impl SourceCfg {
    /// Valores por omisión de una fuente: los de la app (fuente primaria) o
    /// ninguno (sólo puede pasarle a una fuente sin ajustes propios, como la
    /// de prueba). El consumidor mira la `caps`.
    pub fn defaults(source: SourceId) -> SourceCfg {
        match source {
            SourceId::V1 => Self::del_alma(&Config::default(), source),
            // `Fixture` sólo existe en depuración: en la versión sobra la rama.
            #[allow(unreachable_patterns)]
            _ => Self::default(),
        }
    }

    /// Los valores efectivos: lo guardado y, detrás, los de omisión.
    #[allow(dead_code, reason = "aún no lo llama la aplicación")]
    pub fn resueltos(&self, source: SourceId) -> SourceCfg {
        self.clone().rellenar(&SourceCfg::defaults(source))
    }
}

/// Aspecto de los subtítulos en el reproductor.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct SubStyle {
    /// Tamaño relativo (1 = el normal).
    pub scale: f32,
    /// Color del texto («#RRGGBB»).
    pub color: String,
    /// Contorno oscuro alrededor de las letras.
    pub outline: bool,
    /// Caja oscura detrás del texto y su opacidad (0–1).
    pub background: bool,
    pub background_opacity: f32,
    /// Altura: 100 abajo del todo; menos, más arriba.
    pub position: i32,
}

impl Default for SubStyle {
    fn default() -> Self {
        Self {
            scale: 1.0,
            color: "#FFFFFF".into(),
            outline: true,
            background: false,
            background_opacity: 0.6,
            position: 100,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Subscription {
    pub id: String,
    pub name: String,
    pub avatar: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            download_dir: None,
            library_dirs: Vec::new(),
            volume: 80.0,
            playback_height: 0,
            video_max_height: 1080,
            video_container: 0,
            prefer_h264: false,
            embed_subs: false,
            embed_meta: true,
            audio_format: 0,
            audio_quality: 0,
            sidebar_visible: true,
            sidebar_mode: 0,
            subtitle_pref: String::new(),
            subtitle_style: SubStyle::default(),
            subscriptions: Vec::new(),
            window_width: 1180.0,
            window_height: 720.0,
            zoom: 1.0,
            thumb_size: 232.0,
            panel_width: 390.0,
            hide_shorts: false,
            performance: 0,
            slow_since: 0,
            antibot: false,
            language: "es".into(),
            sidebar_open: true,
            sidebar_width: 236.0,
            account_browser: None,
            ytdlp_cache: None,
            ytdlp_checked: 0,
            herencia_normalizada: false,
            sources: Sources::default(),
            extra: serde_json::Map::new(),
        }
    }
}

fn path() -> PathBuf {
    util::app_config_dir().join("config.json")
}

impl Config {
    /// Claves de fuente que ya no se usan (las fuente retiradas). No se
    /// reutilizan nunca con otro significado.
    #[allow(dead_code, reason = "aún no lo llama la aplicación")]
    pub const CLAVES_RETIRADAS: &'static [&'static str] = &[];

    /// Lo que fija la fuente, tal cual y **sin resolver**: un campo que falta
    /// está en `None`, que es lo que la pestaña pinta como «heredado».
    pub fn crudo_de(&self, source: SourceId) -> SourceCfg {
        self.sources
            .guardados()
            .get(source.key())
            .cloned()
            .unwrap_or_default()
    }

    /// Los ajustes de la fuente con lo que no fija tomado de los generales.
    pub fn resueltos(&self, source: SourceId) -> SourceCfg {
        let base = SourceCfg::del_alma(self, source);
        self.crudo_de(source).rellenar(&base)
    }

    /// Quita el ajuste propio de un campo, para volver a heredarlo. No crea
    /// registro para borrar, y el que se queda sin campos desaparece.
    pub fn olvidar(&mut self, source: SourceId, nombre: &str) {
        let clave = source.key();
        let Some(rec) = self.sources.guardados.get_mut(clave) else {
            return;
        };
        rec.limpiar(nombre);
        if rec.es_vacia() {
            self.sources.guardados.remove(clave);
        }
    }

    pub fn load() -> Self {
        let texto = std::fs::read_to_string(path()).unwrap_or_default();
        Self::de_texto(&texto)
    }

    /// Carga desde el texto del fichero. La limpieza de la herencia se hace
    /// **una vez** y queda anotada: si se repitiera en cada arranque, un valor
    /// fijado que coincidiera con el general se soltaría al reiniciar.
    fn de_texto(texto: &str) -> Self {
        let mut c: Self = serde_json::from_str(texto).unwrap_or_default();
        if !c.herencia_normalizada {
            let general = SourceCfg::del_alma(&c, SourceId::V1);
            c.sources.normalizar(&general);
            c.herencia_normalizada = true;
            // Se deja anotado ya: si no, mientras no se guarde por otra cosa,
            // el arranque siguiente volvería a limpiar.
            c.save();
        }
        c
    }

    pub fn save(&self) {
        util::save_json(&path(), self);
    }

    pub fn download_dir(&self) -> PathBuf {
        self.download_dir
            .clone()
            .filter(|d| d.is_dir())
            .unwrap_or_else(default_download_dir)
    }

    /// Carpetas en las que buscar lo descargado: la actual, la de por defecto
    /// y las que se usaron antes.
    pub fn library_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = vec![self.download_dir()];
        for d in [default_download_dir()]
            .into_iter()
            .chain(self.library_dirs.iter().cloned())
        {
            if !dirs.contains(&d) && d.is_dir() {
                dirs.push(d);
            }
        }
        dirs
    }
}

/// Carpeta de descargas XDG (p. ej. ~/Descargas).
pub fn default_download_dir() -> PathBuf {
    let home = util::home();
    if let Ok(text) = std::fs::read_to_string(util::config_home().join("user-dirs.dirs")) {
        for line in text.lines() {
            if let Some(v) = line.strip_prefix("XDG_DOWNLOAD_DIR=") {
                let v = v
                    .trim()
                    .trim_matches('"')
                    .replace("$HOME", &home.to_string_lossy());
                let p = PathBuf::from(v);
                if p.is_dir() {
                    return p;
                }
            }
        }
    }
    for d in ["Descargas", "Downloads"] {
        if home.join(d).is_dir() {
            return home.join(d);
        }
    }
    home
}

/// Abrevia rutas bajo $HOME como "~/…".
pub fn pretty_path(p: &std::path::Path) -> String {
    let home = util::home();
    match p.strip_prefix(&home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => p.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn un_config_viejo_conserva_sus_valores() {
        // Un fichero de la versión anterior: los campos planos.
        let viejo = r#"{"volume": 42.0, "language": "gl", "hide_shorts": true,
                        "performance": 2, "window_width": 900.0}"#;
        let r: Result<Config, _> = serde_json::from_str(viejo);
        let c: Config = r.unwrap();
        assert_eq!(
            c.sources.get(SourceId::V1).volume,
            Some(42.0),
            "el volumen se va a su fuente"
        );
        assert_eq!(c.sources.get(SourceId::V1).hide_shorts, Some(true));
        assert_eq!(c.sources.get(SourceId::V1).performance, Some(2));
        assert_eq!(c.language, "gl", "lo que sigue siendo global se queda");
        assert_eq!(c.window_width, 900.0);
        assert_eq!(c.migrados_v1(), 3, "volume, hide_shorts y performance");
        assert_eq!(c.extra.len(), 0, "no queda nada viejo arriba");
    }

    #[test]
    fn un_valor_mal_tipado_usa_el_valor_por_omision() {
        let roto = r#"{"volume": "mucho", "playback_height": 720}"#;
        let c: Config = serde_json::from_str(roto).unwrap();
        assert_eq!(c.volume, 80.0, "el campo roto no tumba la carga");
        assert_eq!(c.playback_height, 720, "el resto sí carga");
    }

    #[test]
    fn cada_fuente_tiene_sus_ajustes() {
        let mut c = Config::default();
        c.sources.get_mut(SourceId::V1).volume = Some(30.0);
        assert_eq!(c.sources.volumen(SourceId::V1), 30.0);
        #[cfg(debug_assertions)]
        assert_eq!(
            c.sources.get(SourceId::Fixture).volume,
            None,
            "sin ajustes propios"
        );
        assert_eq!(
            c.sources.get(SourceId::Fixture).volume,
            None,
            "nada que heredar"
        );
        assert!(c.sources.guardados().contains_key("v1"));
    }

    #[test]
    fn lo_desconocido_sobrevive_a_la_ida_y_la_vuelta() {
        let texto = r#"{"volume": 50.0,
                        "sources": {"guardados": {"v1": {"volume": 60.0}},
                                    "zz": {"algo": [1, 2]}},
                        "campo_raro": {"x": 1}}"#;
        let c: Config = serde_json::from_str(texto).unwrap();
        let otra = serde_json::to_string(&c).unwrap();
        let v: serde_json::Value = serde_json::from_str(&otra).unwrap();
        assert_eq!(v["sources"]["guardados"]["v1"]["volume"], 60.0);
        assert_eq!(v["sources"]["zz"]["algo"][1], 2, "clave desconocida");
        assert_eq!(v["campo_raro"]["x"], 1, "campo de nivel superior");
    }

    #[test]
    fn guardar_dos_veces_da_el_mismo_texto() {
        let c: Config = serde_json::from_str(r#"{"sources": {"zz": {"a": 1}}}"#).unwrap();
        let a = serde_json::to_string(&c).unwrap();
        let b = serde_json::to_string(&serde_json::from_str::<Config>(&a).unwrap()).unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn por_omision_no_se_escribe_ni_sources_ni_una_clave_retirada() {
        let v: serde_json::Value = serde_json::to_value(Config::default()).unwrap();
        assert!(
            v.get("sources").is_none(),
            "un config vacío no añade `sources`"
        );
        for campo in v.as_object().unwrap().keys() {
            assert!(
                !Config::CLAVES_RETIRADAS.contains(&campo.as_str()),
                "el campo {campo} es de antes de la migración"
            );
        }
    }
}

/// Ser/de de `Config`: sin deriva, para conservar crudos los campos que esta
/// compilación no conoce (de otra versión o de otra fuente) y para no escribir
/// `sources` si está vacío.
macro_rules! serde_config {
    ($($campo:ident),* $(,)?) => {
        impl Serialize for Config {
            fn serialize<S: serde::Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
                use serde::ser::SerializeMap as _;
                let mut m = ser.serialize_map(None)?;
                $( m.serialize_entry(stringify!($campo), &self.$campo)?; )*
                if !self.sources.vacio() {
                    m.serialize_entry("sources", &SourcesGuardadas::from(self.sources.clone()))?;
                }
                for (k, v) in &self.extra {
                    m.serialize_entry(k, v)?;
                }
                m.end()
            }
        }

        impl<'de> Deserialize<'de> for Config {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let v = serde_json::Value::deserialize(d)?;
                let mut c = Config::default();
                let Some(m) = v.as_object() else { return Ok(c) };
                let mut arriba = serde_json::Map::new();
                for (k, x) in m.iter() {
                    if Config::NOMBRES.contains(&k.as_str()) {
                        c.meter(k.as_str(), x.clone());
                    } else {
                        arriba.insert(k.clone(), x.clone());
                    }
                }
                if let Some(s) = arriba.remove("sources") {
                    if let Ok(ok) = serde_json::from_value::<SourcesGuardadas>(s) {
                        c.sources = ok.into();
                    }
                }
                // Sólo un fichero de antes de la migración trae los campos
                // planos sin `sources`: a partir del primer guardado cada uno
                // ya vive donde le toca y migrar otra vez añadiría copias.
                // Sólo un fichero de antes de la migración. Uno nuevo puede no
                // traer `sources` (no hay nada fijado) y migrar otra vez
                // volvería a copiar el ajuste general en la fuente.
                if !m.contains_key("sources") && !c.herencia_normalizada {
                    c.migrar(m);
                }
                c.extra = arriba;
                Ok(c)
            }
        }
    };
}

/// Campos de `Config`: los accesos por nombre y la lista que recorre el
/// ser/de. Un campo nuevo sin meter aquí no compila.
macro_rules! campos_config {
    ($($campo:ident),* $(,)?) => {
        impl Config {
            /// Un campo por su nombre, ya como JSON.
            #[allow(dead_code, reason = "aún no lo llama la aplicación")]
fn crudo(&self, nombre: &str) -> Option<serde_json::Value> {
                match nombre {
                    $(
                        stringify!($campo) => match serde_json::to_value(&self.$campo) {
                            // Un `None` no es un valor: quien pregunte por él
                            // tiene que ver que no está.
                            Ok(serde_json::Value::Null) | Err(_) => None,
                            Ok(v) => Some(v),
                        },
                    )*
                    _ => None,
                }
            }

            /// Mete un valor JSON en el campo de ese nombre; mal tipado, lo
            /// deja como estaba.
            fn meter(&mut self, nombre: &str, v: serde_json::Value) {
                match nombre {
                    $(
                        stringify!($campo) => {
                            if let Ok(ok) = serde_json::from_value(v) {
                                self.$campo = ok;
                            }
                        }
                    )*
                    _ => {}
                }
            }

            /// Los nombres de campo, para copiarlos de punta a punta.
            #[allow(dead_code, reason = "aún no lo llama la aplicación")]
const NOMBRES: &'static [&'static str] = &[$( stringify!($campo) ),*];
        }
    };
}

campos_config!(
    download_dir,
    library_dirs,
    volume,
    playback_height,
    video_max_height,
    video_container,
    prefer_h264,
    embed_subs,
    embed_meta,
    audio_format,
    audio_quality,
    sidebar_visible,
    sidebar_mode,
    subtitle_pref,
    subtitle_style,
    subscriptions,
    window_width,
    window_height,
    zoom,
    thumb_size,
    panel_width,
    hide_shorts,
    performance,
    slow_since,
    antibot,
    language,
    sidebar_open,
    sidebar_width,
    account_browser,
    ytdlp_cache,
    ytdlp_checked,
    herencia_normalizada,
);

serde_config!(
    download_dir,
    library_dirs,
    volume,
    playback_height,
    video_max_height,
    video_container,
    prefer_h264,
    embed_subs,
    embed_meta,
    audio_format,
    audio_quality,
    sidebar_visible,
    sidebar_mode,
    subtitle_pref,
    subtitle_style,
    subscriptions,
    window_width,
    window_height,
    zoom,
    thumb_size,
    panel_width,
    hide_shorts,
    performance,
    slow_since,
    antibot,
    language,
    sidebar_open,
    sidebar_width,
    account_browser,
    ytdlp_cache,
    ytdlp_checked,
    herencia_normalizada,
);

#[cfg(test)]
mod pruebas_fuente {
    use super::*;

    /// La fuente fija el antibloqueo y nada más: lo demás sale del general.
    #[test]
    fn lo_no_fijado_sale_del_general() {
        let mut c = Config {
            video_max_height: 1080,
            ..Config::default()
        };
        c.sources
            .get_mut(SourceId::V1)
            .meter("antibot", true.into());
        let r = c.resueltos(SourceId::V1);
        assert_eq!(r.antibot, Some(true));
        assert_eq!(r.video_max_height, Some(1080));
        assert_eq!(c.crudo_de(SourceId::V1).video_max_height, None);
    }

    /// El crudo no rellena nada: es lo que la pestaña pinta como heredado.
    #[test]
    fn el_crudo_no_rellena() {
        let c = Config::default();
        assert!(c.crudo_de(SourceId::V1).antibot.is_none());
        assert!(c.crudo_de(SourceId::V1).performance.is_none());
    }

    /// Olvidar quita sólo ese campo y deja los demás quietos.
    #[test]
    fn olvidar_quita_uno_solo() {
        let mut c = Config::default();
        c.sources
            .get_mut(SourceId::V1)
            .meter("antibot", true.into());
        c.sources
            .get_mut(SourceId::V1)
            .meter("performance", 2.into());
        c.olvidar(SourceId::V1, "performance");
        let crudo = c.crudo_de(SourceId::V1);
        assert_eq!(crudo.antibot, Some(true));
        assert_eq!(crudo.performance, None);
    }

    /// Un valor del tipo equivocado no rompe el que había.
    #[test]
    fn el_tipo_equivocado_no_toca_nada() {
        let mut c = Config::default();
        let rec = c.sources.get_mut(SourceId::V1);
        rec.meter("performance", 1.into());
        rec.meter("performance", "dos".into());
        assert_eq!(c.crudo_de(SourceId::V1).performance, Some(1));
    }

    /// Lo que dice lo mismo que el ajuste general se suelta, y lo que no, se queda.
    #[test]
    fn normalizar_suelta_lo_igual_al_general() {
        let mut c = Config {
            video_max_height: 1080,
            ..Config::default()
        };
        let rec = c.sources.get_mut(SourceId::V1);
        rec.video_max_height = Some(1080);
        rec.prefer_h264 = Some(true);
        let general = SourceCfg::del_alma(&c, SourceId::V1);
        c.sources.normalizar(&general);
        let crudo = c.crudo_de(SourceId::V1);
        assert_eq!(crudo.video_max_height, None);
        assert_eq!(crudo.prefer_h264, Some(true));
    }

    /// Un valor fijado que coincide con el general aguanta el reinicio: la
    /// limpieza es de una vez, no de cada arranque.
    #[test]
    fn lo_fijado_aguanta_el_reinicio() {
        let mut c = Config {
            video_max_height: 720,
            ..Config::default()
        };
        c.sources
            .get_mut(SourceId::V1)
            .meter("video_max_height", 720.into());
        c.herencia_normalizada = true;
        let texto = serde_json::to_string(&c).unwrap();
        let vuelta = Config::de_texto(&texto);
        assert_eq!(vuelta.crudo_de(SourceId::V1).video_max_height, Some(720));
    }

    /// Un fichero de antes de la limpieza se limpia al cargarlo, y sólo esa vez.
    #[test]
    fn la_limpieza_es_de_una_vez() {
        let mut c = Config::default();
        c.sources
            .get_mut(SourceId::V1)
            .meter("antibot", false.into());
        let texto = serde_json::to_string(&c).unwrap();
        let primera = Config::de_texto(&texto);
        assert_eq!(primera.crudo_de(SourceId::V1).antibot, None);
        let otra = Config::de_texto(&serde_json::to_string(&primera).unwrap());
        assert_eq!(otra.crudo_de(SourceId::V1).antibot, None);
        assert!(otra.herencia_normalizada);
    }

    /// Olvidar el último campo del registro lo tira, en vez de dejar `{}`.
    #[test]
    fn el_registro_vacio_desaparece() {
        let mut c = Config::default();
        c.sources
            .get_mut(SourceId::V1)
            .meter("antibot", true.into());
        c.olvidar(SourceId::V1, "antibot");
        assert!(c.sources.guardados().get("v1").is_none());
    }

    /// Olvidar en una fuente sin registro no crea uno.
    #[test]
    fn olvidar_no_crea_registro() {
        let mut c = Config::default();
        c.olvidar(SourceId::V1, "antibot");
        assert!(c.sources.guardados().is_empty());
    }

    /// `meter` dice si entró.
    #[test]
    fn meter_calla_cuando_no_entra() {
        let mut c = Config::default();
        assert!(c
            .sources
            .get_mut(SourceId::V1)
            .meter("antibot", true.into()));
        assert!(!c
            .sources
            .get_mut(SourceId::V1)
            .meter("antibot", "sí".into()));
        assert!(!c
            .sources
            .get_mut(SourceId::V1)
            .meter("inventado", true.into()));
    }

    /// «Sin cuenta propia» es un valor, no un hueco: aguanta el viaje.
    #[test]
    fn la_cuenta_sin_cuenta_va_y_vuelve() {
        let mut cfg = Config {
            account_browser: Some(("perfil".into(), "ruta".into())),
            ..Config::default()
        };
        cfg.sources.get_mut(SourceId::V1).account_browser = Some(None);
        let texto = serde_json::to_string(&cfg).unwrap();
        let vuelta: Config = serde_json::from_str(&texto).unwrap();
        assert_eq!(vuelta.crudo_de(SourceId::V1).account_browser, Some(None));
        assert!(vuelta
            .crudo_de(SourceId::V1)
            .crudo("account_browser")
            .is_some());
        let con_cuenta = Config::de_texto(&texto);
        assert_eq!(
            con_cuenta.crudo_de(SourceId::V1).account_browser,
            Some(None)
        );
    }

    /// La sección sobrevive a guardar y volver a cargar.
    #[test]
    fn el_registro_aguanta_la_ida_y_vuelta() {
        let mut c = Config::default();
        c.sources
            .get_mut(SourceId::V1)
            .meter("prefer_h264", true.into());
        c.sources
            .get_mut(SourceId::V1)
            .meter("video_max_height", 1440.into());
        let texto = serde_json::to_string(&c).unwrap();
        let vuelta: Config = serde_json::from_str(&texto).unwrap();
        let crudo = vuelta.crudo_de(SourceId::V1);
        assert_eq!(crudo.prefer_h264, Some(true));
        assert_eq!(crudo.video_max_height, Some(1440));
    }
}
