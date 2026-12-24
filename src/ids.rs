//! Identidades de fuentes y de contenido.
//!
//! Módulo HOJA: no depende de nada del crate (sólo de `serde`), así que
//! cualquiera puede depender de él sin crear ciclos. Aquí vive el contrato de
//! identidad para el mundo multi-fuente:
//!
//! - [`SourceId`]: de qué fuente viene un elemento (YouTube hoy, otras mañana).
//! - [`ContentId`]: fuente + identificador crudo, serializable. Los datos
//!   antiguos (IDs desnudos de YouTube) siguen siendo válidos tal cual.

// Los atributos de cada fuente (sus documentos incluidos) se expanden también
// en posiciones de expresión, donde rustdoc no los usa: de ahí el permiso.
#![allow(unused_doc_comments)]

use serde::{Deserialize, Serialize};

/// Fuentes de contenido reconocidas.
///
/// Una lista y una sola manda: enum, `ALL`, clave y vuelta salen de aquí, así
/// que añadir una fuente sin darla de alta (o al revés) no compila. Las
/// variantes pueden llevar atributos (`#[cfg(...)]`: la de prueba no existe en
/// release y con ella desaparece de `ALL`).
macro_rules! fuentes {
    ($( $(#[$m:meta])* $v:ident => $k:literal $(,)? )+) => {
        #[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
        pub enum SourceId {
            $( $(#[$m])* $v, )+
        }

        impl SourceId {
            /// Todas las fuentes compiladas, en orden.
            pub const ALL: &'static [SourceId] = &[ $( $(#[$m])* SourceId::$v, )+ ];

            /// Claves de TODAS las fuentes, compiladas o no en esta
            /// compilación: un prefijo así es de fuente aunque aquí no exista.
            pub const RESERVADAS: &'static [&'static str] = &[ $( $k, )+ ];

            /// Clave corta para serializar. Jamás «http», «https» ni «file»: un
            /// prefijo así colisionaría con URLs guardadas en el futuro.
            pub const fn key(self) -> &'static str {
                match self {
                    $( $(#[$m])* SourceId::$v => $k, )+
                }
            }

            /// Desde su clave; lo desconocido es `None`.
            pub fn from_key(k: &str) -> Option<Self> {
                match k {
                    $( $(#[$m])* $k => Some(SourceId::$v), )+
                    _ => None,
                }
            }
        }
    };
}

fuentes! {
    #[doc = "La fuente original de la app (YouTube vía yt-dlp)."]
    V1 => "v1",
    #[cfg(debug_assertions)]
    #[doc = "Fuente de prueba, sólo en depuración (ver `source::fixture`)."]
    Fixture => "fx",
}

/// La fuente por omisión es la única real: así un `Page`/`Item` recién
/// construido ya está sellado sin tocar sus literales.
impl Default for SourceId {
    fn default() -> Self {
        SourceId::V1
    }
}

impl SourceId {
    /// Fuente de los datos históricos (guardados sin prefijo).
    pub const LEGACY: SourceId = SourceId::V1;
}

/// Identidad de un elemento: fuente + id crudo.
///
/// Serializa como `String`: `"id"` (fuente LEGACY) o `"clave:id"`. Al leer,
/// todo lo que no lleve un prefijo conocido se interpreta como LEGACY, así
/// que los datos guardados por versiones anteriores cargan sin migración.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Debug, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub struct ContentId {
    pub source: SourceId,
    pub id: String,
}

#[cfg(test)]
impl From<&str> for ContentId {
    fn from(s: &str) -> Self {
        Self::from(s.to_string())
    }
}

/// Prefijo de fuente que ESTA compilación no conoce (p. ej. el de prueba en
/// un binario de release): se conserva tal cual y no se resuelve.
fn prefijo_ajeno(id: &str) -> Option<&str> {
    let (k, _) = id.split_once(':')?;
    (SourceId::RESERVADAS.contains(&k) && SourceId::from_key(k).is_none()).then_some(k)
}

impl ContentId {
    /// ¿Viene de una fuente que esta compilación no tiene? Entonces se guarda
    /// y se devuelve verbatim, pero no se puede resolver.
    pub fn inerte(&self) -> bool {
        prefijo_ajeno(&self.id).is_some()
    }
}

/// Interpreta la forma de cadena con un resolvedor dado (las pruebas pueden
/// fingir una compilación que no conoce la clave).
fn parsear(s: &str, resuelve: impl Fn(&str) -> Option<SourceId>) -> ContentId {
    match s.split_once(':') {
        Some((k, id)) => match resuelve(k) {
            Some(source) => ContentId {
                source,
                id: id.into(),
            },
            None => ContentId {
                source: SourceId::LEGACY,
                id: s.into(),
            },
        },
        None => ContentId {
            source: SourceId::LEGACY,
            id: s.into(),
        },
    }
}

impl From<String> for ContentId {
    fn from(s: String) -> Self {
        parsear(&s, SourceId::from_key)
    }
}

impl From<ContentId> for String {
    fn from(c: ContentId) -> String {
        // Un prefijo de fuente que esta compilación no conoce se devuelve
        // verbatim (el id ya lo trae): así un dato de otra compilación no se
        // reescribe con nuestra fuente por delante.
        if c.inerte() {
            return c.id;
        }
        // Cualquier id con dos puntos se escapa con prefijo: un id desnudo no
        // lleva nunca «:», así que la forma de cadena no depende de qué claves
        // conozca ESTA compilación (prefijos desconocidos incluidos).
        let ambiguo = c.id.contains(':');
        if c.source == SourceId::LEGACY && !ambiguo {
            c.id
        } else {
            format!("{}:{}", c.source.key(), c.id)
        }
    }
}

impl std::fmt::Display for ContentId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&String::from(self.clone()))
    }
}

impl ContentId {
    /// Clave segura para cachés y nombres de fichero: los ids históricos de
    /// YouTube (alfabeto seguro, sin dos puntos) quedan tal cual para no romper
    /// las carpetas existentes; todo lo demás se escapa con la fuente delante.
    pub fn cache_key(&self) -> String {
        let historico = self.source == SourceId::LEGACY
            && !self.id.is_empty()
            && self
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if historico {
            return self.id.clone();
        }
        let escapado: String = self
            .id
            .chars()
            .map(|c| {
                // El punto también se escapa: sin él no hay ruta relativa
                // («..») ni extensión fingida en nombres de caché.
                if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') {
                    c.to_string()
                } else {
                    format!("%{:02X}", c as u32)
                }
            })
            .collect();
        format!("{}~{}", self.source.key(), escapado)
    }
}

/// Parseo de URLs de la fuente V1 (movido del backend de descargas).
pub mod v1 {
    use super::ContentId;

    /// Divide `host/path` de una URL sencilla (como el original del backend).
    fn split_url(url: &str) -> Option<(&str, &str)> {
        let rest = url.split_once("://")?.1;
        let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
        Some((
            host.trim_start_matches("www.")
                .trim_start_matches("m.")
                .trim_start_matches("music."),
            path,
        ))
    }

    fn query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
        query.split('&').find_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            (k == key).then_some(v)
        })
    }

    /// Extrae el contenido de una URL de la fuente V1.
    pub fn parse(url: &str) -> Option<ContentId> {
        let (host, path) = split_url(url)?;
        let valid = |id: &str| {
            id.len() == 11
                && id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        };
        let id = match host {
            "youtu.be" => path.split(['?', '#', '/']).next().map(str::to_string),
            "youtube.com" | "youtube-nocookie.com" => {
                let (p, query) = path.split_once('?').unwrap_or((path, ""));
                if p == "watch" {
                    query_param(query, "v").map(str::to_string)
                } else {
                    let mut parts = p.split('/');
                    match parts.next() {
                        Some("shorts" | "live" | "embed" | "v" | "e") => {
                            parts.next().map(str::to_string)
                        }
                        _ => None,
                    }
                }
            }
            _ => None,
        }?;
        let id: String = id.split('#').next().unwrap_or("").to_string();
        valid(&id).then_some(ContentId {
            source: super::SourceId::V1,
            id,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viajes_ida_y_vuelta() {
        let viajes = [
            "abcdefghijk",    // legacy desnudo
            "v1:abcdefghijk", // con prefijo
            "v1:a:b:c",       // id con dos puntos internos
            "zz:desconocido", // prefijo desconocido (queda como legacy con «:»)
            "a-b_c-D-E-F-G",  // alfabeto de YouTube
        ];
        // Todas las formas CANONIZAN al viaje de ida y vuelta: el prefijo
        // redundante de la fuente histórica se desprende (LEGACY == V1), pero
        // la identidad estructural se conserva.
        let canonicas = [
            "abcdefghijk",
            "abcdefghijk",
            "v1:a:b:c",
            "v1:zz:desconocido",
            "a-b_c-D-E-F-G",
        ];
        for (original, canon) in viajes.iter().zip(canonicas) {
            let cid: ContentId = (*original).into();
            let serializado: String = cid.clone().into();
            assert_eq!(serializado, canon, "canonización de {original}");
            let cid2: ContentId = serializado.clone().into();
            assert_eq!(cid, cid2);
        }
    }

    #[test]
    fn ids_legacy_solo_un_prefijo_escape() {
        // Un id legacy que EMPIEZA con una clave conocida se escapa al
        // serializar, para que al leer no se convierta en otro contenido.
        let cid = ContentId {
            source: SourceId::LEGACY,
            id: "v1:duplicado".into(),
        };
        assert_eq!(String::from(cid), "v1:v1:duplicado");
    }

    #[test]
    fn casos_limite_de_identidad() {
        // Escapado exigido: «foo:bar» no puede quedar desnudo («foo» podría
        // convertirse en fuente algún día y cambiarle el sentido).
        let cid: ContentId = "foo:bar".into();
        assert_eq!(String::from(cid.clone()), "v1:foo:bar");
        assert_eq!(
            ContentId::from(String::from(&String::from(cid.clone()))),
            cid
        );
        // cache_key NUNCA vacía (un join("") borraría la caché entera).
        assert_eq!(
            ContentId {
                source: SourceId::LEGACY,
                id: "".into()
            }
            .cache_key(),
            "v1~"
        );
        let vacio_pref: ContentId = "v1:".into();
        assert_eq!(vacio_pref.id, "");
        assert_eq!(vacio_pref.cache_key(), "v1~");
        // Los históricos conservan SU nombre exacto de carpeta.
        assert_eq!(
            ContentId {
                source: SourceId::LEGACY,
                id: "jNQXAC9IVRw".into()
            }
            .cache_key(),
            "jNQXAC9IVRw"
        );
    }

    #[test]
    fn claves_de_cache_estables() {
        // Legacy: igual que siempre (losdirectorios viejos siguen valiendo).
        let legacy: ContentId = "abcdefghijk".into();
        assert_eq!(legacy.cache_key(), "abcdefghijk");
        // Otros: escapados y con la fuente delante.
        let otro = ContentId {
            source: SourceId::V1,
            id: "sp ace/slash".into(),
        };
        assert_eq!(otro.cache_key(), "v1~sp%20ace%2Fslash");
        // Legacy con «:» se escapa también (podría confundirse con prefijo).
        let confuso: ContentId = "a:b".into();
        assert_eq!(confuso.cache_key(), "v1~a%3Ab");
        let real: ContentId = "v1:a:b".into();
        assert_eq!(real.cache_key(), "v1~a%3Ab");
    }

    #[test]
    fn parse_urls_v1() {
        use super::v1::parse;
        let vid = parse("https://www.youtube.com/watch?v=jNQXAC9IVRw").unwrap();
        assert_eq!(vid.source, SourceId::V1);
        assert_eq!(vid.id, "jNQXAC9IVRw");
        for url in [
            "https://youtu.be/jNQXAC9IVRw?si=x",
            "https://www.youtube.com/shorts/jNQXAC9IVRw",
            "https://www.youtube-nocookie.com/embed/jNQXAC9IVRw",
        ] {
            assert_eq!(parse(url).unwrap().id, "jNQXAC9IVRw", "{url}");
        }
        // No-URLs y extras: nada.
        assert!(parse("https://example.org/watch?v=jNQXAC9IVRw").is_none());
        assert!(parse("https://www.youtube.com/playlist?list=PL123").is_none());
    }

    #[test]
    fn un_prefijo_de_otra_compilacion_se_conserva_y_no_se_resuelve() {
        // `fx` es de la fuente de prueba: con `cfg` fuera, en release no se
        // conoce, pero sigue siendo un prefijo de fuente y no se reescribe.
        let c = ContentId::from("fx:abc".to_string());
        assert_eq!(String::from(c.clone()), "fx:abc", "se reescribió");
        if SourceId::from_key("fx").is_none() {
            assert!(c.inerte());
            assert_eq!(c.source, SourceId::LEGACY);
        }
        // Con un resolvedor que no conoce la clave (como un binario de
        // release con `fx`) el texto crudo se conserva en el id. Que además
        // salga verbatim depende de la compilación: la rama de release se
        // prueba corriendo esta prueba con `--release`.
        let sin_fx = parsear("fx:abc", |_| None);
        assert_eq!(sin_fx.source, SourceId::LEGACY);
        assert_eq!(sin_fx.id, "fx:abc");
        if SourceId::from_key("fx").is_none() {
            assert!(sin_fx.inerte());
            assert_eq!(String::from(sin_fx.clone()), "fx:abc");
        }
        // Una clave que no es de ninguna fuente sigue el camino histórico.
        let rara = parsear("zz:abc", |_| None);
        assert!(!rara.inerte());
        // Un id desnudo sigue siendo del histórico y también vuelve tal cual.
        let d = ContentId::from("abc".to_string());
        assert_eq!(String::from(d.clone()), "abc");
        assert!(!d.inerte());
    }
}
