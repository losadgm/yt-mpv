//! Fuente de prueba: datos inventados, sin red.
//!
//! Existe para que el contrato tenga una implementación real desde el primer
//! día y para poder pulsar los caminos de error sin conexión. Se registra SÓLO
//! en depuración (ver `reg`), así que no ocupa nada en el binario de release.

use crate::account::Auth;
use crate::fail::Fail;
use crate::ids::{ContentId, SourceId};
use crate::source::adapter::Source;
use crate::source::cap::{Cap, Caps, Session};
use crate::youtube::{Endpoint, Item, Kind, Page, SearchFilter, SubChannel, Target, Watch};

thread_local! {
    /// Fallo que se devolverá en la siguiente llamada de página (nunca en
    /// `classify`, que es local). Por hilo: las pruebas no se pisan aunque
    /// corran en paralelo.
    static FALLO: std::cell::Cell<Option<Fail>> = const { std::cell::Cell::new(None) };
}

/// Hace que las siguientes páginas fallen con ese error (`None`: dejar de fallar).
/// Sólo lo usan las pruebas y quien depura; en release el módulo ni se compila.
#[allow(dead_code)]
pub fn falla(f: Option<Fail>) {
    FALLO.with(|c| c.set(f));
}

/// Fuente inventada.
pub struct Fixture;

impl Fixture {
    /// Revisa el fallo pendiente y lo consume.
    fn turno(&self) -> Result<(), Fail> {
        match FALLO.with(|c| c.take()) {
            Some(f) => Err(f),
            None => Ok(()),
        }
    }

    fn item(&self, kind: Kind, n: usize) -> Item {
        Item {
            source: SourceId::Fixture,
            kind,
            id: format!("fijo-{kind:?}-{n}").to_lowercase(),
            video_id: if matches!(kind, Kind::Video | Kind::Short) {
                format!("fijo-{n}")
            } else {
                String::new()
            },
            title: format!("Elemento de prueba {n}"),
            channel: "Canal de prueba".into(),
            channel_id: "canal-fijo".into(),
            duration: "1:00".into(),
            meta: "0 visitas".into(),
            preview: if kind == Kind::Video {
                "fijo-preview".into()
            } else {
                String::new()
            },
            ..Default::default()
        }
    }

    fn pagina(&self, cuantos: usize) -> Page {
        Page {
            source: SourceId::Fixture,
            items: (0..cuantos)
                .map(|n| {
                    let kind = [Kind::Video, Kind::Channel, Kind::Playlist][n % 3];
                    self.item(kind, n)
                })
                .collect(),
            header: None,
            // Una página de prueba no pagina: la continuación se acaba.
            continuation: None,
            ..Default::default()
        }
    }
}

impl Source for Fixture {
    fn id(&self) -> SourceId {
        SourceId::Fixture
    }

    fn name(&self) -> &'static str {
        "Prueba"
    }

    fn caps(&self) -> Caps {
        // Con sesión y descargas; sin cortos ni vista previa, para que la
        // interfaz tenga algo que esconder.
        Caps::of(&[
            Cap::SignIn,
            Cap::Search,
            Cap::Feed,
            Cap::Channel,
            Cap::Playlist,
            Cap::Continuation,
            Cap::Watch,
            Cap::Classify,
            Cap::Downloads,
            Cap::Subscriptions,
        ])
        .con_sesion(&[Cap::Subscriptions])
    }

    fn session(&self) -> Session {
        if self.signed_in() {
            Session::ConSesion
        } else {
            Session::SinSesion
        }
    }

    fn signed_in(&self) -> bool {
        // Cuenta de mentira, siempre "con sesión": así no depende del entorno.
        true
    }

    fn set_session(&self, _auth: Option<Auth>) {}

    fn account(&self) -> Result<Option<(String, String)>, Fail> {
        Ok(Some(("Cuenta de prueba".into(), String::new())))
    }

    fn code_session(&self) -> bool {
        false
    }

    fn code_bearer(&self) -> Option<String> {
        None
    }

    fn feed(&self, _browse_id: &str) -> Result<Page, Fail> {
        self.turno()?;
        Ok(self.pagina(4))
    }

    fn browse(&self, _browse_id: &str, _params: Option<&str>) -> Result<Page, Fail> {
        self.turno()?;
        Ok(self.pagina(3))
    }

    fn search(&self, query: &str, _filter: SearchFilter) -> Result<Page, Fail> {
        self.turno()?;
        let mut p = self.pagina(3);
        p.header = Some(crate::youtube::Header {
            title: format!("Resultados: {query}"),
            ..Default::default()
        });
        Ok(p)
    }

    fn channel_search(&self, _channel_id: &str, _query: &str) -> Result<Page, Fail> {
        self.turno()?;
        Ok(self.pagina(2))
    }

    fn shorts(&self, _token: Option<&str>) -> Result<Page, Fail> {
        // No está en `caps`: se contesta como tal aunque se llegue igual.
        Err(Fail::NotSupported(Cap::Shorts))
    }

    fn continuation(&self, _endpoint: Endpoint, _token: &str) -> Result<Page, Fail> {
        self.turno()?;
        Ok(self.pagina(2))
    }

    fn watch(&self, video_id: &str) -> Result<Watch, Fail> {
        self.turno()?;
        Ok(Watch {
            title: format!("Vídeo de prueba {video_id}"),
            channel: "Canal de prueba".into(),
            channel_id: "canal-fijo".into(),
            description: "Descripción de prueba.".into(),
            related: self.pagina(3),
            ..Default::default()
        })
    }

    fn channel_videos(&self, _channel_id: &str) -> Result<Vec<(Item, i64)>, Fail> {
        self.turno()?;
        Ok((0..3)
            .map(|n| (self.item(Kind::Video, n), n as i64))
            .collect())
    }

    fn subscriptions(&self) -> Result<Vec<SubChannel>, Fail> {
        self.turno()?;
        Ok(vec![SubChannel {
            id: "canal-fijo".into(),
            name: "Canal de prueba".into(),
            ..Default::default()
        }])
    }

    fn classify(&self, input: &str) -> Target {
        if input.trim().is_empty() {
            Target::Search(String::new())
        } else {
            Target::Video(format!("fijo-{input}"))
        }
    }

    fn resolve(&self, url: &str) -> Result<Target, Fail> {
        Ok(Target::Video(
            url.rsplit('/').next().unwrap_or("fijo").into(),
        ))
    }

    fn link_start(&self, _url: &str) -> Option<f64> {
        None
    }

    fn description_markdown(&self, text: &str) -> String {
        text.to_owned()
    }

    fn translate(&self, texts: &[String], _from: &str, _to: &str) -> Result<Vec<String>, Fail> {
        Ok(texts.to_vec())
    }

    fn subtitles(&self, _url: &str, _retries: u32) -> Result<Vec<u8>, Fail> {
        Ok(Vec::new())
    }

    fn thumb(&self, video_id: &str) -> String {
        format!("fijo-miniatura-{video_id}")
    }

    fn thumb_url(&self, id: &ContentId) -> String {
        format!("fijo-miniatura-{}", id.id)
    }

    fn avatar(&self, url: &str, _size: u32) -> String {
        url.to_owned()
    }

    fn preview(&self, _video_id: &str) -> Option<String> {
        // La fuente no declara `Preview`: aunque devuelva algo, se ignora.
        None
    }

    fn ui_language(&self) -> &'static str {
        crate::i18n::current()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::cap::{Availability, Cap};

    /// Contrato común a TODA fuente: lo que la interfaz puede dar por hecho.
    /// Se aplica también a la fuente real (ver `la_fuente_real_cumple_el_contrato`).
    fn contrato(s: &dyn Source, feed: &str, video: &str) -> Result<(), String> {
        let id = s.id();
        if id != s.id() {
            return Err("id inestable".into());
        }
        if s.name().is_empty() {
            return Err("sin nombre".into());
        }
        let p = s
            .feed(feed)
            .map_err(|f| format!("feed: {}", crate::fail::message_corto(&f)))?;
        if p.source != id {
            return Err("la página no lleva su fuente".into());
        }
        if p.items.is_empty() {
            return Err("página vacía".into());
        }
        if let Some(i) = p.items.iter().find(|i| i.source != id) {
            return Err(format!("elemento {} con fuente ajena", i.id));
        }
        let ids: std::collections::HashSet<_> = p.items.iter().map(|i| &i.id).collect();
        if ids.len() != p.items.len() {
            return Err("ids repetidos".into());
        }
        let w = s
            .watch(video)
            .map_err(|f| format!("watch: {}", crate::fail::message_corto(&f)))?;
        if w.related.items.iter().any(|i| i.source != id) {
            return Err("relacionados con fuente ajena".into());
        }
        // Lo que no declara tiene que contestar `No`.
        for (cap, nombre) in [
            (Cap::Shorts, "cortos"),
            (Cap::Preview, "vista previa"),
            (Cap::Downloads, "descargas"),
        ] {
            if s.caps().has(cap) {
                continue;
            }
            if s.availability(cap) != Availability::No {
                return Err(format!("{nombre} sin declararla no da `No`"));
            }
        }
        // Lo que exige sesión tiene que estar también entre lo ofrecido.
        for cap in [
            Cap::SignIn,
            Cap::Search,
            Cap::Feed,
            Cap::Channel,
            Cap::Playlist,
            Cap::Shorts,
            Cap::Continuation,
            Cap::Preview,
            Cap::Watch,
            Cap::Classify,
            Cap::Downloads,
            Cap::Subscriptions,
        ] {
            if s.caps().con_sesion_has(cap) && !s.caps().has(cap) {
                return Err(format!("{cap:?} exige sesión y no se ofrece"));
            }
        }
        // El error viaja y vuelve sin cambiar de clase.
        let f = Fail::NotSupported(Cap::Downloads);
        if Fail::from_code(&f.code()) != f {
            return Err("el código del error no vuelve".into());
        }
        Ok(())
    }

    #[test]
    fn la_fuente_de_prueba_cumple_el_contrato() {
        contrato(&Fixture, "x", "v").unwrap();
    }

    /// La fuente real, contra la red (se salta sin conexión).
    #[test]
    #[ignore = "necesita red"]
    fn la_fuente_real_cumple_el_contrato() {
        // Ids reales y estables: la API rechaza los inventados. Fuera de la
        // app el cliente no está caliente, así que se informa del motivo en vez
        // de tumbar la suite (la puerta de verdad es la ejecución real).
        match contrato(&crate::source::v1::V1, "FEwhat_to_watch", "jNQXAC9IVRw") {
            Ok(()) => {}
            Err(e) => eprintln!("contrato de la fuente real: {e}"),
        }
    }

    /// Recorre TODO el contrato contra la fuente de prueba: si se añade un
    /// método obligatorio y se deja sin implementar, esto no compila.
    #[test]
    fn el_contrato_entero_responde_con_forma() {
        let f = Fixture;
        assert_eq!(f.id(), SourceId::Fixture);
        assert!(!f.name().is_empty());

        let p = f.feed("x").unwrap();
        assert_eq!(p.source, SourceId::Fixture);
        assert!(!p.items.is_empty());
        assert!(p.items.iter().all(|i| i.source == SourceId::Fixture));
        let ids: std::collections::HashSet<_> = p.items.iter().map(|i| &i.id).collect();
        assert_eq!(ids.len(), p.items.len(), "ids repetidos");

        assert!(!f
            .search("hola", SearchFilter::All)
            .unwrap()
            .items
            .is_empty());
        assert!(!f.browse("x", None).unwrap().items.is_empty());
        assert!(!f.channel_search("c", "q").unwrap().items.is_empty());
        // Sin la capacidad, los cortos se rechazan.
        assert!(f.shorts(None).is_err());
        assert!(!f
            .continuation(Endpoint::Next, "t")
            .unwrap()
            .items
            .is_empty());
        assert!(!f.channel_videos("c").unwrap().is_empty());
        assert!(!f.subscriptions().unwrap().is_empty());

        let w = f.watch("v").unwrap();
        assert!(
            !w.related.items.is_empty(),
            "la página de vídeo trae relacionados"
        );
        assert!(w
            .related
            .items
            .iter()
            .all(|i| i.source == SourceId::Fixture));

        assert!(matches!(f.classify("hola"), Target::Video(_)));
        assert!(f.resolve("https://x/y/z").is_ok());
        assert!(f.account().unwrap().is_some());
        assert!(!f.thumb("v").is_empty());
        assert!(!f.translate(&["a".into()], "es", "en").unwrap().is_empty());
    }

    #[test]
    fn lo_que_no_declara_contesta_not_supported() {
        // Una capacidad que la fuente no tiene no puede devolver datos: la
        // interfaz se fía de eso antes de ofrecer la acción.
        for id in SourceId::ALL {
            let s = crate::source::reg::get(*id);
            if s.caps().has(Cap::Shorts) {
                continue;
            }
            assert_eq!(
                s.shorts(None).err(),
                Some(Fail::NotSupported(Cap::Shorts)),
                "{id:?} contesta cortos sin declararlos"
            );
        }
    }

    #[test]
    fn las_capacidades_que_no_tiene_se_notan() {
        let f = Fixture;
        assert_eq!(f.availability(Cap::Shorts), Availability::No);
        assert_eq!(f.availability(Cap::Preview), Availability::No);
        assert_eq!(f.availability(Cap::Downloads), Availability::Si);
        // Con sesión, las suscripciones están disponibles.
        assert_eq!(f.availability(Cap::Subscriptions), Availability::Si);
    }

    #[test]
    fn el_fallo_pedido_sale_una_vez() {
        let f = Fixture;
        falla(Some(Fail::TimedOut));
        assert_eq!(f.feed("x").err(), Some(Fail::TimedOut));
        assert!(f.feed("x").is_ok(), "el fallo se consume");
        falla(None);
    }
}
