//! La fuente original (V1) como adaptador.
//!
//! Envoltorio fino y sin lógica: llama a las funciones de siempre y traduce su
//! error de texto a [`Fail`] UNA vez, aquí. Mover cuerpos de funciones es de
//! otros pasos; este sólo da la costura.

use crate::account::Auth;
use crate::fail::Fail;
use crate::ids::{ContentId, SourceId};
use crate::source::adapter::Source;
use crate::source::cap::{Cap, Caps, Session};
use crate::youtube::{self, Endpoint, Page, SearchFilter, SubChannel, Target, Watch};

/// La fuente original del producto.
pub struct V1;

impl V1 {
    /// Sella la fuente en la página y en sus elementos (el contrato las lleva
    /// para que la interfaz sepa de quién son sin mirar el contexto).
    fn marca(&self, mut p: Page) -> Page {
        p.source = SourceId::V1;
        for i in &mut p.items {
            i.source = SourceId::V1;
        }
        p
    }
}

impl Source for V1 {
    fn id(&self) -> SourceId {
        SourceId::V1
    }

    fn name(&self) -> &'static str {
        "YouTube"
    }

    fn caps(&self) -> Caps {
        Caps::of(&[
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
        ])
        .con_sesion(&[Cap::Subscriptions])
    }

    fn session(&self) -> Session {
        if youtube::signed_in() {
            Session::ConSesion
        } else {
            Session::SinSesion
        }
    }

    fn signed_in(&self) -> bool {
        youtube::signed_in()
    }

    fn set_session(&self, auth: Option<Auth>) {
        youtube::set_session(auth);
    }

    fn account(&self) -> Result<Option<(String, String)>, Fail> {
        youtube::account_info().map_err(Fail::from)
    }

    fn code_session(&self) -> bool {
        youtube::code_session()
    }

    fn code_bearer(&self) -> Option<String> {
        youtube::code_bearer()
    }

    fn feed(&self, browse_id: &str) -> Result<Page, Fail> {
        youtube::feed(browse_id)
            .map_err(Fail::from)
            .map(|p| self.marca(p))
    }

    fn browse(&self, browse_id: &str, params: Option<&str>) -> Result<Page, Fail> {
        youtube::browse(browse_id, params)
            .map_err(Fail::from)
            .map(|p| self.marca(p))
    }

    fn search(&self, query: &str, filter: SearchFilter) -> Result<Page, Fail> {
        youtube::search(query, filter)
            .map_err(Fail::from)
            .map(|p| self.marca(p))
    }

    fn channel_search(&self, channel_id: &str, query: &str) -> Result<Page, Fail> {
        youtube::search_channel(channel_id, query)
            .map_err(Fail::from)
            .map(|p| self.marca(p))
    }

    fn shorts(&self, token: Option<&str>) -> Result<Page, Fail> {
        youtube::shorts(token)
            .map_err(Fail::from)
            .map(|p| self.marca(p))
    }

    fn continuation(&self, endpoint: Endpoint, token: &str) -> Result<Page, Fail> {
        youtube::continuation(endpoint, token)
            .map_err(Fail::from)
            .map(|p| self.marca(p))
    }

    fn watch(&self, video_id: &str) -> Result<Watch, Fail> {
        youtube::watch(video_id).map_err(Fail::from).map(|mut w| {
            w.related = self.marca(w.related);
            w
        })
    }

    fn channel_videos(&self, channel_id: &str) -> Result<Vec<(crate::youtube::Item, i64)>, Fail> {
        youtube::channel_feed(channel_id).map_err(Fail::from)
    }

    fn subscriptions(&self) -> Result<Vec<SubChannel>, Fail> {
        youtube::feed("FEsubscriptions")
            .map(|p| p.channels.unwrap_or_default())
            .map_err(Fail::from)
    }

    fn classify(&self, input: &str) -> Target {
        youtube::classify(input)
    }

    fn resolve(&self, url: &str) -> Result<Target, Fail> {
        youtube::resolve(url).map_err(Fail::from)
    }

    fn link_start(&self, url: &str) -> Option<f64> {
        youtube::link_start(url)
    }

    fn description_markdown(&self, text: &str) -> String {
        youtube::description_markdown(text)
    }

    fn translate(&self, texts: &[String], from: &str, to: &str) -> Result<Vec<String>, Fail> {
        youtube::translate(texts, from, to).map_err(Fail::from)
    }

    fn subtitles(&self, url: &str, retries: u32) -> Result<Vec<u8>, Fail> {
        youtube::fetch_subtitles(url, retries).map_err(Fail::from)
    }

    fn thumb(&self, video_id: &str) -> String {
        youtube::video_thumb(video_id)
    }

    fn thumb_url(&self, id: &ContentId) -> String {
        youtube::video_thumb_url(id)
    }

    fn avatar(&self, url: &str, size: u32) -> String {
        youtube::avatar_sized(url, size)
    }

    fn preview(&self, video_id: &str) -> Option<String> {
        youtube::animated_preview(video_id)
    }

    fn ui_language(&self) -> &'static str {
        youtube::ui_language()
    }
}
