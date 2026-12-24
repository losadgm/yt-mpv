//! El contrato de una fuente.
//!
//! La interfaz habla SÓLO con esto: pedir una página, abrir un elemento,
//! clasificar una entrada pegada, pedir miniaturas y consultar la sesión. Nada
//! de descarga, reproductor, estado de la interfaz ni persistencia: eso vive
//! por encima (o por debajo) y no cambia con la fuente.
//!
//! Las implementaciones son `Send + Sync + 'static` porque las páginas se
//! piden en un hilo de trabajo y el adaptador se comparte desde el registro.

use crate::account::Auth;
use crate::fail::Fail;
use crate::ids::{ContentId, SourceId};
use crate::source::cap::{availability, Availability, Cap, Caps, Session};
use crate::youtube::{Endpoint, Page, SearchFilter, SubChannel, Target, Watch};

pub trait Source: Send + Sync + 'static {
    /// De qué fuente es este adaptador.
    fn id(&self) -> SourceId;

    /// Nombre para la interfaz.
    fn name(&self) -> &'static str;

    /// Lo que la fuente sabe hacer (constante del adaptador).
    fn caps(&self) -> Caps;

    /// Qué cuenta hay. Las capacidades que dependen de la cuenta se degradan
    /// a `NeedsSignIn` mientras no haya sesión.
    fn session(&self) -> Session;

    /// ¿Se puede usar esta acción AHORA?
    fn availability(&self, cap: Cap) -> Availability {
        availability(self.caps(), cap, self.session())
    }

    // --- Sesión -------------------------------------------------------------

    fn signed_in(&self) -> bool;
    fn set_session(&self, auth: Option<Auth>);
    fn account(&self) -> Result<Option<(String, String)>, Fail>;
    /// ¿La sesión es de las del código de dispositivo? (Para avisos de caducidad.)
    fn code_session(&self) -> bool;
    fn code_bearer(&self) -> Option<String>;

    // --- Páginas -----------------------------------------------------------

    fn feed(&self, browse_id: &str) -> Result<Page, Fail>;
    fn browse(&self, browse_id: &str, params: Option<&str>) -> Result<Page, Fail>;
    fn search(&self, query: &str, filter: SearchFilter) -> Result<Page, Fail>;
    fn channel_search(&self, channel_id: &str, query: &str) -> Result<Page, Fail>;
    fn shorts(&self, token: Option<&str>) -> Result<Page, Fail>;
    fn continuation(&self, endpoint: Endpoint, token: &str) -> Result<Page, Fail>;
    fn watch(&self, video_id: &str) -> Result<Watch, Fail>;
    /// Últimos vídeos de un canal, con las suscripciones del canal si salen.
    fn channel_videos(&self, channel_id: &str) -> Result<Vec<(crate::youtube::Item, i64)>, Fail>;
    /// Canales suscritos (exige sesión).
    fn subscriptions(&self) -> Result<Vec<SubChannel>, Fail>;

    // --- Entrada -----------------------------------------------------------

    fn classify(&self, input: &str) -> Target;
    fn resolve(&self, url: &str) -> Result<Target, Fail>;
    /// Segundo del salto pedido en un enlace (`?t=`), si lo hay.
    fn link_start(&self, url: &str) -> Option<f64>;
    fn description_markdown(&self, text: &str) -> String;
    fn translate(&self, texts: &[String], from: &str, to: &str) -> Result<Vec<String>, Fail>;
    /// Cuerpo de los subtítulos de una pista.
    fn subtitles(&self, url: &str, retries: u32) -> Result<Vec<u8>, Fail>;

    // --- Presentación ------------------------------------------------------

    fn thumb(&self, video_id: &str) -> String;
    fn thumb_url(&self, id: &ContentId) -> String;
    fn avatar(&self, url: &str, size: u32) -> String;
    /// Vista previa animada, si la fuente las tiene.
    fn preview(&self, video_id: &str) -> Option<String>;
    /// Idioma de la interfaz aplicado también al contenido.
    fn ui_language(&self) -> &'static str;
}
