//! Errores tipados de la búsqueda y descarga de contenido.
//!
//! Las fronteras (búsqueda de información, descargas) clasifican UNA vez el
//! texto crudo del ayudante —[`Fail` via `classify`](crate::ytdlp::classify)—
//! y de aquí en adelante todo viaja tipado. Los mensajes que ve el usuario se
//! componen al MOSTRAR ([`message`]), con el idioma de la interfaz vigente y
//! el contexto ([`MsgCx`]) puesto por quien muestra.

use crate::source::cap::Cap;
use crate::ytdlp::CaptionFailure;

/// Cómo ha fallado una operación sobre contenido.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fail {
    /// Sin conexión (red caída, DNS…).
    Offline,
    /// YouTube pide la comprobación «no eres un robot».
    Challenge,
    /// Acceso prohibido por el servidor (HTTP 403 del medio, no del explorador).
    Forbidden(String),
    /// Restricción de edad. `via_sign_in`: el texto iba con «Sign in» (el
    /// viejo UNRELATED bloqueaba entonces el salto a JavaScript).
    AgeRestricted { via_sign_in: bool },
    /// Vídeo privado.
    Private,
    /// Exclusivo para miembros del canal.
    MembersOnly,
    /// Hay que iniciar sesión (marca genérica «Sign in»).
    SignIn,
    /// Eliminado, no disponible, cuenta cerrada… `removed`: eliminado de
    /// verdad («has been removed»: el viejo UNRELATED bloqueaba el salto).
    Unavailable { removed: bool },
    /// Lista, canal u otro tipo no manejable como vídeo único.
    NotSingleItem,
    /// Sin formatos utilizables (puede que el modo de búsqueda no bastara).
    NoFormats,
    /// El usuario canceló. (Se construirá al tipar las cancelaciones: la
    /// descarga ya notifica `DlEvent::Cancelled` aparte.)
    #[allow(dead_code)]
    Cancelled,
    /// Estreno/directo/órdenes que no se pueden servir así.
    Unsupported,
    /// La fuente no ofrece esta acción (ver [`Cap`]). No es definitivo: otra
    /// fuente puede saber hacerla.
    #[allow(dead_code)] // en uso desde el intento entre fuentes (S6-8)
    NotSupported(Cap),
    /// La fuente no respondió a tiempo. Tampoco es definitivo.
    #[allow(dead_code)] // en uso desde el intento entre fuentes (S6-8)
    TimedOut,
    /// Fallo de subtítulos (nunca del medio: se degrada).
    Captions(CaptionFailure),
    /// No se pudo lanzar el ayudante.
    Spawn(String),
    /// El ayudante (o su postproceso) murió.
    HelperExit(String),
    /// Respuesta ilegible del ayudante.
    BadResponse(String),
    /// Otra cosa, con el texto crudo dentro.
    Other(String),
}

#[allow(dead_code)] // código de transporte: en uso desde el adaptador de prueba (S6-9)
impl Fail {
    /// Código estable y corto: viaja por la red de un adaptador de prueba y
    /// sirve de clave. No es texto para el usuario.
    pub fn code(&self) -> String {
        match self {
            Fail::Offline => "offline".into(),
            Fail::Challenge => "challenge".into(),
            Fail::Forbidden(_) => "forbidden".into(),
            Fail::AgeRestricted { via_sign_in } => {
                format!("age:{via_sign_in}")
            }
            Fail::Private => "private".into(),
            Fail::MembersOnly => "members".into(),
            Fail::SignIn => "signin".into(),
            Fail::Unavailable { removed } => format!("unavailable:{removed}"),
            Fail::NotSingleItem => "notsingle".into(),
            Fail::NoFormats => "noformats".into(),
            Fail::Cancelled => "cancelled".into(),
            Fail::Unsupported => "unsupported".into(),
            Fail::NotSupported(c) => format!("notsupported:{}", c.code()),
            Fail::TimedOut => "timedout".into(),
            Fail::Captions(_) => "captions".into(),
            Fail::Spawn(_) => "spawn".into(),
            Fail::HelperExit(_) => "helperexit".into(),
            Fail::BadResponse(_) => "badresponse".into(),
            Fail::Other(t) => format!("other:{t}"),
        }
    }

    /// Vuelve del código; lo que no entiende lo conserva como [`Fail::Other`].
    pub fn from_code(c: &str) -> Fail {
        let (clave, resto) = c.split_once(':').unwrap_or((c, ""));
        match clave {
            "offline" => Fail::Offline,
            "challenge" => Fail::Challenge,
            "forbidden" => Fail::Forbidden(resto.into()),
            "age" => Fail::AgeRestricted {
                via_sign_in: resto == "true",
            },
            "private" => Fail::Private,
            "members" => Fail::MembersOnly,
            "signin" => Fail::SignIn,
            "unavailable" => Fail::Unavailable {
                removed: resto == "true",
            },
            "notsingle" => Fail::NotSingleItem,
            "noformats" => Fail::NoFormats,
            "cancelled" => Fail::Cancelled,
            "unsupported" => Fail::Unsupported,
            "notsupported" => Fail::NotSupported(Cap::from_code(resto).unwrap_or(Cap::Classify)),
            "timedout" => Fail::TimedOut,
            "spawn" => Fail::Spawn(resto.into()),
            "helperexit" => Fail::HelperExit(resto.into()),
            "badresponse" => Fail::BadResponse(resto.into()),
            "other" => Fail::Other(resto.into()),
            _ => Fail::from(c.to_owned()),
        }
    }
}

/// Texto crudo de una frontera: se clasifica UNA vez aquí.
impl From<String> for Fail {
    fn from(raw: String) -> Fail {
        match crate::ytdlp::classify(&raw) {
            // `classify` devuelve `Other` cuando no reconoce: se conserva el
            // texto tal cual, que es justo lo que trae.
            Fail::Other(_) => Fail::Other(raw),
            otro => otro,
        }
    }
}

/// ¿Se acabó aquí? Cierto exactamente donde el mensaje del usuario es
/// definitivo (mostrarlo, ofrecer iniciar sesión…); si no, hay más que
/// intentar (p. ej. mpv con su propio yt-dlp).
impl Fail {
    pub fn is_final(&self) -> bool {
        matches!(
            self,
            Fail::Offline
                | Fail::Challenge
                | Fail::AgeRestricted { .. }
                | Fail::Private
                | Fail::MembersOnly
                | Fail::Unavailable { .. }
        )
    }
}

/// Contexto para componer mensajes: quién pregunta y cómo.
#[derive(Default)]
pub struct MsgCx {
    pub signed_in: bool,
    /// VPN reconocida en la última comprobación de robots, si hubo.
    pub via: Option<&'static str>,
}

/// Texto para las costuras que todavía hablan en `String`.
pub fn texto(f: &Fail) -> String {
    message(f, &MsgCx::default())
}

/// Texto corto sin contexto, para mensajes de diagnóstico y pruebas.
#[allow(dead_code, reason = "sólo lo usan las pruebas")]
pub fn message_corto(f: &Fail) -> String {
    texto(f)
}

/// Mensaje para el usuario. ÚNICO punto que traduce errores.
pub fn message(f: &Fail, cx: &MsgCx) -> String {
    match f {
        Fail::Offline => t!(
            "Sin conexión a Internet. Lo que tengas descargado se puede ver igualmente."
        )
        .into(),
        Fail::Challenge => {
            let base = if cx.signed_in {
                t!("YouTube pide confirmar que no eres un robot y no ha aceptado tu sesión para este vídeo. Prueba de nuevo dentro de un rato.")
            } else {
                t!("YouTube pide confirmar que no eres un robot desde tu conexión. Con tu cuenta se puede ver: inicia sesión y se reintentará.")
            };
            match cx.via {
                Some(via) => t!(
                    "{}\n\nTu conexión sale por {}: sus direcciones las comparten muchos usuarios y YouTube desconfía de ellas. Sin ella para YouTube (o desactivándola un momento) no lo pedirá.",
                    base,
                    via
                ),
                None => base.to_string(),
            }
        }
        Fail::AgeRestricted { .. } => t!(
            "Vídeo con restricción de edad. Para verlo hace falta la sesión de un navegador (menú → «Iniciar sesión con Google…» → «Usar la sesión de un navegador de este equipo»)."
        )
        .into(),
        Fail::Private => t!("Es un vídeo privado.").into(),
        Fail::MembersOnly => t!("Vídeo exclusivo para los miembros del canal.").into(),
        Fail::SignIn => t!("Hay que iniciar sesión para ver este vídeo.").into(),
        // Paridad con el trato antiguo del 403: se veía el texto crudo.
        Fail::Forbidden(raw) => raw.clone(),
        Fail::Unavailable { .. } => t!("Este vídeo no está disponible.").into(),
        Fail::NotSingleItem => t!(
            "Es una lista de reproducción o un canal: abre un vídeo concreto"
        )
        .into(),
        Fail::NoFormats => t!(
            "No hay formatos que se puedan reproducir así; prueba con otro método."
        )
        .into(),
        Fail::Cancelled => t!("La operación se ha cancelado.").into(),
        Fail::Unsupported => t!("Esto no se puede reproducir o descargar así.").into(),
        Fail::Captions(kind) => match kind {
            CaptionFailure::RateLimited => {
                t!("Subtítulos limitados por el servicio; descargando sin ellos…").into()
            }
            CaptionFailure::Other => {
                t!("Subtítulos no disponibles; descargando sin ellos…").into()
            }
        },
        Fail::NotSupported(cap) => t!("Esta fuente no permite {}.", cap.name()),
        Fail::TimedOut => t!("La fuente tardó demasiado en responder.").into(),
        Fail::Spawn(e) => t!("No se pudo ejecutar yt-dlp: {}", e),
        Fail::HelperExit(e) => t!("yt-dlp terminó con {}", e),
        Fail::BadResponse(e) => t!("Respuesta de yt-dlp no válida: {}", e),
        Fail::Other(raw) => raw.clone(),
    }
}

/// Se imprime en avisos y registros.
impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tabla exigida por la revisión: una muestra cruda por rama, comparando
    /// con los mensajes EXACTOS que daba la antigua `friendly_error` (vacíos:
    /// ramas que entonces no tenían mensaje y caían al intento con mpv).
    #[test]
    fn los_codigos_van_y_vuelven() {
        // `code` es la forma de transporte del adaptador de prueba: se compara
        // que el viaje de ida y vuelta no cambie de código (el texto de dentro
        // sí puede perderse, es sólo adorno del error).
        let casos = [
            Fail::Offline,
            Fail::Challenge,
            Fail::Forbidden("x".into()),
            Fail::AgeRestricted { via_sign_in: true },
            Fail::Private,
            Fail::MembersOnly,
            Fail::SignIn,
            Fail::Unavailable { removed: true },
            Fail::NotSingleItem,
            Fail::NoFormats,
            Fail::Cancelled,
            Fail::Unsupported,
            Fail::NotSupported(crate::source::cap::Cap::Downloads),
            Fail::TimedOut,
            Fail::Spawn("x".into()),
            Fail::HelperExit("x".into()),
            Fail::BadResponse("x".into()),
            Fail::Other("un texto raro".into()),
        ];
        for f in casos {
            let c = f.code();
            assert_eq!(Fail::from_code(&c).code(), c, "el código {c} cambió");
        }
    }

    #[test]
    fn el_texto_crudo_se_clasifica_una_vez() {
        assert_eq!(
            Fail::from("ERROR: Private video. Sign in if".to_owned()),
            Fail::Private
        );
        assert_eq!(
            Fail::from("algo que no reconozco".to_owned()),
            Fail::Other("algo que no reconozco".to_owned())
        );
    }

    #[test]
    fn clasificacion_y_mensajes_por_rama() {
        let cx = |signed_in: bool| MsgCx {
            signed_in,
            via: None,
        };
        let cx_via = |via: &'static str| MsgCx {
            signed_in: false,
            via: Some(via),
        };
        const MSG_OFFLINE: &str =
            "Sin conexión a Internet. Lo que tengas descargado se puede ver igualmente.";
        const MSG_BOT_FUERA: &str = "YouTube pide confirmar que no eres un robot desde tu conexión. Con tu cuenta se puede ver: inicia sesión y se reintentará.";
        const MSG_BOT_DENTRO: &str = "YouTube pide confirmar que no eres un robot y no ha aceptado tu sesión para este vídeo. Prueba de nuevo dentro de un rato.";
        const MSG_EDAD: &str = "Vídeo con restricción de edad. Para verlo hace falta la sesión de un navegador (menú → «Iniciar sesión con Google…» → «Usar la sesión de un navegador de este equipo»).";
        const MSG_PRIVADO: &str = "Es un vídeo privado.";
        const MSG_MIEMBROS: &str = "Vídeo exclusivo para los miembros del canal.";
        const MSG_NO_DISPONIBLE: &str = "Este vídeo no está disponible.";

        // (raw, Fail esperado, mensaje sin sesión, mensaje con sesión)
        let casos: &[(&str, Fail, &str, &str)] = &[
            (
                "ERROR: unable to download video data: Failed to resolve 'www.youtube.com'",
                Fail::Offline,
                MSG_OFFLINE,
                MSG_OFFLINE,
            ),
            (
                "ERROR: [youtube] abc: Sign in to confirm you're not a bot",
                Fail::Challenge,
                MSG_BOT_FUERA,
                MSG_BOT_DENTRO,
            ),
            (
                "ERROR: [youtube] abc: Sign in to confirm your age. This video may be inappropriate for some users",
                Fail::AgeRestricted { via_sign_in: true },
                MSG_EDAD,
                MSG_EDAD,
            ),
            (
                "ERROR: [youtube] abc: Private video. Sign in if you've been granted access",
                Fail::Private,
                MSG_PRIVADO,
                MSG_PRIVADO,
            ),
            (
                "ERROR: [youtube] abc: Join this channel to get access to members-only content",
                Fail::MembersOnly,
                MSG_MIEMBROS,
                MSG_MIEMBROS,
            ),
            (
                "ERROR: [youtube] abc: Video unavailable",
                Fail::Unavailable { removed: false },
                MSG_NO_DISPONIBLE,
                MSG_NO_DISPONIBLE,
            ),
            (
                "ERROR: [youtube] abc: This video has been removed by the uploader",
                Fail::Unavailable { removed: true },
                MSG_NO_DISPONIBLE,
                MSG_NO_DISPONIBLE,
            ),
            (
                "ERROR: [youtube] abc: Sign in to continue",
                Fail::SignIn,
                // El antiguo no tenía rama para «Sign in» genérico: veía el crudo.
                "Hay que iniciar sesión para ver este vídeo.",
                "Hay que iniciar sesión para ver este vídeo.",
            ),
            (
                "HTTP Error 403: Forbidden",
                Fail::Forbidden("HTTP Error 403: Forbidden".into()),
                "HTTP Error 403: Forbidden",
                "HTTP Error 403: Forbidden",
            ),
            (
                "ERROR: Unable to download video subtitles for 'es': HTTP Error 429: Too Many Requests",
                Fail::Captions(crate::ytdlp::CaptionFailure::RateLimited),
                "Subtítulos limitados por el servicio; descargando sin ellos…",
                "Subtítulos limitados por el servicio; descargando sin ellos…",
            ),
            (
                "ERROR: [youtube] abc: This video is available to this channel's members on level",
                Fail::MembersOnly,
                MSG_MIEMBROS,
                MSG_MIEMBROS,
            ),
        ];
        for (raw, esperado, mensaje_sin_sesion, mensaje_con_sesion) in casos {
            let fail = crate::ytdlp::classify(raw);
            assert_eq!(&fail, esperado, "clasificación de {raw}");
            assert_eq!(
                message(&fail, &cx(false)),
                *mensaje_sin_sesion,
                "mensaje sin sesión de {raw}"
            );
            assert_eq!(
                message(&fail, &cx(true)),
                *mensaje_con_sesion,
                "mensaje con sesión de {raw}"
            );
            // Y la frontera «se acabó aquí» con las variantes con mensaje.
            assert_eq!(fail.is_final(), esperado.is_final(), "{raw}");
        }
        // El reto con VPN conocida amplía el mensaje (el contexto llega aparte).
        let bot =
            crate::ytdlp::classify("ERROR: [youtube] abc: Sign in to confirm you're not a bot");
        let msg = message(&bot, &cx_via("Cloudflare WARP"));
        assert!(msg.contains("Cloudflare WARP"), "{msg}");
        // is_final: exactamente las ramas definitivas de antes (más SignIn).
        for (final_si, fail) in [
            (true, Fail::Offline),
            (true, Fail::Challenge),
            (true, Fail::AgeRestricted { via_sign_in: true }),
            (true, Fail::Private),
            (true, Fail::MembersOnly),
            (false, Fail::SignIn),
            (true, Fail::Unavailable { removed: true }),
            (true, Fail::Unavailable { removed: false }),
            (false, Fail::Forbidden("x".into())),
            (false, Fail::NotSingleItem),
            (false, Fail::NoFormats),
            (false, Fail::Unsupported),
            (false, Fail::Captions(crate::ytdlp::CaptionFailure::Other)),
            (false, Fail::Other("x".into())),
        ] {
            assert_eq!(fail.is_final(), final_si, "{fail:?}");
        }
    }
}
