//! Navegación por YouTube: historial de páginas (inicio, búsquedas, canales,
//! listas y vídeos), carga paginada, panel de relacionados, canales seguidos
//! e historial de reproducción locales.

use std::collections::HashSet;
use std::ops::Range;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use std::cell::Cell;

use slint::{ComponentHandle, Model, ModelNotify, ModelRc, ModelTracker, VecModel};

use crate::config::Subscription;
use crate::i18n::{self, n};
use crate::youtube::{self, Endpoint, Item, Kind, Page, SearchFilter, Target};
use crate::{background, ellipsize, on_ui, strings_tabs, thumbs, Card, Icons, State};

/// Páginas que se recuerdan para «Atrás».
const MAX_ENTRIES: usize = 40;
/// Tiempo durante el que se reutilizan los vídeos de los canales seguidos.
const SUBS_TTL: Duration = Duration::from_secs(10 * 60);

/// Secciones de la barra lateral, en el orden de `sidebar.slint`. Cada
/// pestaña de Inicio es de una, y las de una misma sección salen como
/// filtros encima de las miniaturas.
#[derive(Clone, Copy, PartialEq)]
enum Section {
    Home,
    Shorts,
    Subscriptions,
    History,
    Downloads,
}

const SECTIONS: [Section; 5] = [
    Section::Home,
    Section::Shorts,
    Section::Subscriptions,
    Section::History,
    Section::Downloads,
];

#[derive(Clone, Copy, PartialEq)]
enum HomeSource {
    /// Recomendaciones de la cuenta (sólo con sesión iniciada).
    ForYou,
    Subscriptions,
    History,
    /// Lo descargado (se ve sin conexión).
    Downloads,
    Shorts,
    Browse(&'static str),
}

impl HomeSource {
    fn section(self) -> Section {
        match self {
            HomeSource::ForYou | HomeSource::Browse(_) => Section::Home,
            HomeSource::Shorts => Section::Shorts,
            HomeSource::Subscriptions => Section::Subscriptions,
            HomeSource::History => Section::History,
            HomeSource::Downloads => Section::Downloads,
        }
    }
}

/// Pestañas de Inicio. Sin cuenta, la portada de YouTube sale vacía, así que
/// se ofrecen las secciones temáticas de YouTube y lo local.
const HOME_TABS: [(&str, HomeSource); 9] = [
    (n("Para ti"), HomeSource::ForYou),
    (n("Suscripciones"), HomeSource::Subscriptions),
    (n("Historial"), HomeSource::History),
    (n("Descargados"), HomeSource::Downloads),
    (n("Música"), HomeSource::Browse("UC-9-kyTW8ZkZNDHQJ6FgpwQ")),
    (
        n("Noticias"),
        HomeSource::Browse("UCYfdidRxbB8Qhf0Nx7ioOYw"),
    ),
    (
        n("Deportes"),
        HomeSource::Browse("UCEgdi0XIXXZ-qJOFPf4JSKw"),
    ),
    (
        n("En directo"),
        HomeSource::Browse("UC4R8DWoMoI7CAwX8_LjQHig"),
    ),
    ("Shorts", HomeSource::Shorts),
];

const SEARCH_TABS: [(&str, SearchFilter); 4] = [
    (n("Todo"), SearchFilter::All),
    (n("Vídeos"), SearchFilter::Videos),
    (n("Canales"), SearchFilter::Channels),
    (n("Listas"), SearchFilter::Playlists),
];

/// Pestaña «Vídeos» de un canal.
const CHANNEL_VIDEOS_PARAMS: &str = "EgZ2aWRlb3PyBgQKAjoA";

#[derive(Clone, Debug, PartialEq)]
pub enum Route {
    Home,
    Search(String),
    Channel(String),
    Playlist(String),
    /// Vídeo abierto (URL completa).
    Watch(String),
}

/// Filas (tarjetas, canales…) cuya imagen interesa ahora. Lo consultan los
/// hilos de descarga para saltarse las que ya no se ven.
#[derive(Default)]
pub struct Window {
    first: AtomicUsize,
    end: AtomicUsize,
}

impl Window {
    pub fn set(&self, range: Range<usize>) {
        self.first.store(range.start, Ordering::Relaxed);
        self.end.store(range.end, Ordering::Relaxed);
    }
    pub fn contains(&self, i: usize) -> bool {
        (self.first.load(Ordering::Relaxed)..self.end.load(Ordering::Relaxed)).contains(&i)
    }
}

/// Filas de una lista de tarjetas (cada fila es su número). Si la interfaz
/// las contara con un entero, cada tanda nueva cambiaría el modelo: Slint
/// rehace entonces la lista entera y el desplazamiento salta a la fila más
/// cercana. Así sólo se añaden las filas nuevas.
#[derive(Default)]
pub struct Rows {
    cards: Cell<usize>,
    cols: Cell<usize>,
    /// Filas que no son de tarjetas (la cabecera del panel lateral).
    header: Cell<bool>,
    notify: ModelNotify,
}

impl Rows {
    fn count(&self) -> usize {
        usize::from(self.header.get()) + self.cards.get().div_ceil(self.cols.get().max(1))
    }

    fn set_cards(&self, cards: usize) {
        let old = self.count();
        self.cards.set(cards);
        let new = self.count();
        if new > old {
            self.notify.row_added(old, new - old);
        } else if new < old {
            self.notify.row_removed(new, old - new);
        }
    }

    /// Tarjetas por fila (cambia con el ancho de la ventana).
    pub fn set_cols(&self, cols: usize) {
        if self.cols.replace(cols) != cols {
            self.notify.reset();
        }
    }
}

impl Model for Rows {
    type Data = i32;
    fn row_count(&self) -> usize {
        self.count()
    }
    fn row_data(&self, row: usize) -> Option<i32> {
        (row < self.count()).then_some(row as i32)
    }
    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }
}

/// Lista de tarjetas que se carga por partes. Sólo tienen la miniatura en
/// memoria las que se ven y las cercanas.
#[derive(Default)]
struct CardList {
    items: Vec<Item>,
    model: Rc<VecModel<Card>>,
    rows: Rc<Rows>,
    loading_more: bool,
    /// Continuaciones seguidas que no han traído nada nuevo.
    dry: u8,
    /// Identifica la carga en curso: las respuestas de una anterior se ignoran.
    gen: u64,
    visible: Range<usize>,
    window: Arc<Window>,
    /// Tarjetas con la miniatura pedida o puesta.
    requested: HashSet<usize>,
}

impl CardList {
    fn new() -> Self {
        let mut list = Self::default();
        list.restart();
        list
    }

    /// Vacía la lista y descarta lo que estuviera en camino.
    fn restart(&mut self) -> u64 {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        self.window.set(0..0);
        self.window = Arc::default();
        self.requested.clear();
        self.items.clear();
        self.model.set_vec(Vec::new());
        self.rows.set_cards(0);
        self.loading_more = false;
        self.dry = 0;
        // Hasta que la interfaz diga cuáles se ven.
        self.visible = 0..24;
        self.gen = NEXT.fetch_add(1, Ordering::Relaxed);
        self.gen
    }

    /// Añade los que no estuvieran ya, sin los Shorts si se ocultan (salvo en
    /// las páginas que sólo tienen Shorts: ahí es lo que se ha pedido ver).
    fn append(&mut self, mut items: Vec<Item>, hide_shorts: bool) -> usize {
        if hide_shorts && items.iter().any(|i| i.kind != Kind::Short) {
            items.retain(|i| i.kind != Kind::Short);
        }
        let before = self.items.len();
        let seen: HashSet<(u8, String)> = self
            .items
            .iter()
            .map(|x| (x.kind as u8, x.id.clone()))
            .collect();
        for it in items {
            if !seen.contains(&(it.kind as u8, it.id.clone())) {
                self.model.push(card(&it));
                self.items.push(it);
            }
        }
        self.rows.set_cards(self.items.len());
        self.items.len() - before
    }

    fn only_shorts(&self) -> bool {
        !self.items.is_empty() && self.items.iter().all(|i| i.kind == Kind::Short)
    }

    /// Pide las miniaturas visibles y las de una pantalla más a cada lado, y
    /// libera las que quedan más lejos (vuelven de la caché si hace falta).
    fn update_images(&mut self) {
        let Range { start, end } = self.visible.clone();
        let page = end.saturating_sub(start).max(1);
        let keep = start.saturating_sub(2 * page)..(end + 2 * page).min(self.items.len());
        self.window.set(keep.clone());
        let far: Vec<usize> = self
            .requested
            .iter()
            .copied()
            .filter(|i| !keep.contains(i))
            .collect();
        for i in far {
            self.requested.remove(&i);
            self.set_thumb(i, slint::Image::default());
        }
        let (gen, n) = (self.gen, self.items.len());
        // En una cuadrícula de sólo Shorts, las tarjetas son verticales.
        let wide = !self.only_shorts();
        // Primero las que se ven, luego las de debajo y las de encima.
        let order = (start..end.min(n))
            .chain(end.min(n)..(end + page).min(n))
            .chain((start.saturating_sub(page)..start.min(n)).rev());
        for i in order {
            if self.requested.insert(i) {
                let window = self.window.clone();
                let item = &self.items[i];
                let done = move |px: thumbs::Pixels| {
                    on_ui(move |st| st.with_list(gen, |list| list.set_thumb(i, px.into_image())))
                };
                if wide && item.kind != Kind::Channel {
                    thumbs::request_wide(&item.thumbnail, move || window.contains(i), done);
                } else {
                    thumbs::request(&item.thumbnail, move || window.contains(i), done);
                }
            }
        }
    }

    /// Vuelve a pedir las miniaturas que no han llegado (p. ej. por haberse
    /// perdido la conexión).
    fn retry_images(&mut self) {
        let missing: Vec<usize> = self
            .requested
            .iter()
            .copied()
            .filter(|&i| {
                self.model
                    .row_data(i)
                    .is_some_and(|c| c.thumb.size().width == 0)
            })
            .collect();
        for i in missing {
            self.requested.remove(&i);
        }
        self.update_images();
    }

    fn set_visible(&mut self, range: Range<usize>) {
        if self.visible != range {
            self.visible = range;
            self.update_images();
        }
    }

    /// Al volver a la página, las barras de lo que se ha visto entretanto.
    fn refresh_progress(&self) {
        for (i, it) in self.items.iter().enumerate() {
            let seen = progress(it);
            if let Some(c) = self.model.row_data(i).filter(|c| c.progress != seen) {
                self.model.set_row_data(
                    i,
                    Card {
                        progress: seen,
                        ..c
                    },
                );
            }
        }
    }

    fn set_thumb(&self, index: usize, thumb: slint::Image) {
        if let Some(c) = self.model.row_data(index) {
            self.model.set_row_data(index, Card { thumb, ..c });
        }
    }

    /// Libera todas las miniaturas al salir de la página.
    fn release_images(&mut self) {
        self.window.set(0..0);
        for i in std::mem::take(&mut self.requested) {
            self.set_thumb(i, slint::Image::default());
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum LoadState {
    Ready = 0,
    Loading = 1,
    Error = 2,
}

impl Drop for Entry {
    fn drop(&mut self) {
        self.cancela.store(true, Ordering::Relaxed);
    }
}

pub struct Entry {
    /// Fuente de la que es la página (y de la que se pedirán sus datos).
    source: crate::ids::SourceId,
    /// Petición global con la que se cargó: una respuesta de otra petición no
    /// vale aunque coincida la generación de la lista.
    peticion: u64,
    /// Cancelación de ESTA carga: se levanta al recargar la entrada o al
    /// soltarla. Es suya, no global: recargar otra entrada no la cancela.
    cancela: std::sync::Arc<std::sync::atomic::AtomicBool>,
    route: Route,
    tab: usize,
    list: CardList,
    continuation: Option<(Endpoint, String)>,
    header: Option<youtube::Header>,
    avatar: slint::Image,
    tabs: Vec<youtube::Tab>,
    /// Búsqueda dentro del canal (vacía: se ve la pestaña `tab`).
    query: String,
    state: LoadState,
    error: String,
    scroll: f32,
}

#[derive(Default)]
pub struct Nav {
    entries: Vec<Entry>,
    index: usize,
}

impl Nav {
    fn current(&self) -> Option<&Entry> {
        self.entries.get(self.index)
    }
    fn current_mut(&mut self) -> Option<&mut Entry> {
        self.entries.get_mut(self.index)
    }
    fn by_gen(&mut self, gen: u64) -> Option<(&mut Entry, bool)> {
        let index = self.index;
        self.entries
            .iter_mut()
            .enumerate()
            .find(|(_, e)| e.list.gen == gen)
            .map(|(i, e)| (e, i == index))
    }

    /// Añade una página y descarta las que hubiera «hacia delante».
    fn push(&mut self, route: Route, tab: usize, source: crate::ids::SourceId) {
        self.entries.truncate(self.index + 1);
        self.entries.push(Entry {
            source,
            peticion: 0,
            cancela: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            route,
            tab,
            list: CardList::new(),
            continuation: None,
            header: None,
            avatar: slint::Image::default(),
            tabs: Vec::new(),
            query: String::new(),
            state: LoadState::Ready,
            error: String::new(),
            scroll: 0.0,
        });
        if self.entries.len() > MAX_ENTRIES {
            self.entries.remove(0);
        }
        self.index = self.entries.len() - 1;
    }
}

/// Datos del vídeo abierto para el panel lateral.
#[derive(Default)]
pub struct Related {
    pub video_id: String,
    channel_id: String,
    channel: String,
    avatar_url: String,
    /// Duración conocida al abrir el vídeo (para el historial).
    duration: String,
    list: CardList,
    continuation: Option<String>,
}

/// Shorts que se van pasando en el reproductor: los de la página desde la que
/// se abrió el primero y, al acabarse, otros que propone YouTube.
#[derive(Default)]
pub struct ShortsQueue {
    items: Vec<Item>,
    index: usize,
    continuation: Option<String>,
    loading: bool,
}

pub use crate::history::HistoryItem;

fn card(it: &Item) -> Card {
    Card {
        kind: match it.kind {
            Kind::Video => 0,
            Kind::Short => 1,
            Kind::Channel => 2,
            Kind::Playlist => 3,
            Kind::Mix => 4,
        },
        title: it.title.as_str().into(),
        channel: it.channel.as_str().into(),
        meta: it.meta.as_str().into(),
        duration: it.duration.as_str().into(),
        live: it.live,
        thumb: slint::Image::default(),
        progress: progress(it),
    }
}

/// Parte vista del vídeo (la barra de su miniatura).
fn progress(it: &Item) -> f32 {
    if it.kind == Kind::Video && !it.live {
        crate::progress::fraction(&crate::ids::ContentId::from(it.id.clone()))
    } else {
        0.0
    }
}

pub fn watch_url(id: &str) -> String {
    format!("https://www.youtube.com/watch?v={id}")
}

/// Texto del error para las costuras que todavía hablan en `String`.
fn por_texto(f: crate::fail::Fail) -> String {
    crate::fail::texto(&f)
}

#[cfg(debug_assertions)]
static CONTRATO_HECHO: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl State {
    // --- Historial de páginas -------------------------------------------------

    pub fn current_route(&self) -> Option<Route> {
        self.nav.borrow().current().map(|e| e.route.clone())
    }

    /// Abre una página nueva (descarta las que hubiera «hacia delante»).
    /// Adaptador de la fuente en curso.
    pub fn src(&self) -> &'static dyn crate::source::adapter::Source {
        crate::source::reg::get(self.source.get())
    }

    /// Adaptador de la fuente de la página abierta (la de sus datos).
    fn src_aqui(&self) -> &'static dyn crate::source::adapter::Source {
        crate::source::reg::get(self.current_source())
    }

    fn current_source(&self) -> crate::ids::SourceId {
        self.nav
            .borrow()
            .current()
            .map_or(self.source.get(), |e| e.source)
    }

    pub fn navigate(self: &Rc<Self>, route: Route) {
        let tab = if route == Route::Home {
            self.default_home_tab()
        } else {
            0
        };
        self.open_page(route, tab);
    }

    fn open_page(self: &Rc<Self>, route: Route, tab: usize) {
        self.leave_current();
        let fuente = self.source.get();
        self.nav.borrow_mut().push(route, tab, fuente);
        self.enter_current(true);
    }

    fn hide_shorts(&self) -> bool {
        self.config.borrow().hide_shorts
    }

    /// ¿La fuente en curso ofrece esta acción AHORA? (Con sesión, sin ella o
    /// nunca: lo resuelve el adaptador, no la interfaz.)
    pub fn ofrece(&self, cap: crate::source::cap::Cap) -> bool {
        self.src().availability(cap) == crate::source::cap::Availability::Si
    }

    /// Si se ofrece esa pestaña de Inicio (posición en `HOME_TABS`).
    fn home_tab_visible(&self, tab: usize) -> bool {
        use crate::source::cap::Cap;
        match HOME_TABS[tab].1 {
            HomeSource::ForYou => self.ofrece(Cap::Feed),
            HomeSource::Shorts => self.ofrece(Cap::Shorts) && !self.hide_shorts(),
            // Suscripciones: la fuente las tiene y hay sesión; sin sesión queda
            // la lista de canales seguidos, que no necesita cuenta.
            HomeSource::Subscriptions => self.ofrece(Cap::Subscriptions) || self.src().signed_in(),
            _ => true,
        }
    }

    /// Pestañas de Inicio (posiciones en `HOME_TABS`) de una sección que se
    /// ofrecen ahora: los filtros que se ven.
    fn section_tabs(&self, section: Section) -> Vec<usize> {
        (0..HOME_TABS.len())
            .filter(|&i| HOME_TABS[i].1.section() == section && self.home_tab_visible(i))
            .collect()
    }

    /// Clic en una sección de la barra lateral.
    pub fn side_section_selected(self: &Rc<Self>, index: i32) {
        if let Some(&section) = SECTIONS.get(index as usize) {
            self.open_section(section);
        }
    }

    /// Abre una sección por su primer filtro. Cambiar de sección es una
    /// página nueva (para «Atrás»); en la misma, se recarga.
    fn open_section(self: &Rc<Self>, section: Section) {
        if self.current_home_source().map(HomeSource::section) == Some(section) {
            self.browse_tab_selected(0);
        } else if let Some(&tab) = self.section_tabs(section).first() {
            self.open_page(Route::Home, tab);
        }
    }

    /// Lista (página o relacionados) de una carga, si sigue viva.
    fn with_list(&self, gen: u64, f: impl FnOnce(&CardList)) {
        let related = self.related.borrow();
        if related.list.gen == gen {
            f(&related.list);
        } else if let Some(e) = self.nav.borrow().entries.iter().find(|e| e.list.gen == gen) {
            f(&e.list);
        }
    }

    pub fn go_back(self: &Rc<Self>) {
        if self.nav.borrow().index == 0 {
            return;
        }
        self.leave_current();
        self.nav.borrow_mut().index -= 1;
        self.enter_current(false);
    }

    pub fn go_home(self: &Rc<Self>) {
        self.open_section(Section::Home);
    }

    /// «Volver al vídeo» desde el reproductor reducido.
    pub fn show_watch(self: &Rc<Self>) {
        let Some(url) = self.current_url.borrow().clone() else {
            return;
        };
        let next_is_watch = {
            let nav = self.nav.borrow();
            nav.entries
                .get(nav.index + 1)
                .is_some_and(|e| e.route == Route::Watch(url.clone()))
        };
        if next_is_watch {
            self.leave_current();
            self.nav.borrow_mut().index += 1;
            self.enter_current(false);
        } else {
            let id = crate::ytdlp::youtube_id(&url);
            self.open_watch(url, id, None);
        }
    }

    /// Al salir de una página se cancelan sus miniaturas pendientes y se
    /// liberan las ya cargadas (se recuperan de la caché al volver).
    fn leave_current(&self) {
        let scroll = self.app().get_browse_scroll();
        let mut nav = self.nav.borrow_mut();
        let Some(e) = nav.current_mut() else { return };
        if matches!(e.route, Route::Watch(_)) {
            return;
        }
        e.scroll = scroll;
        e.list.release_images();
    }

    fn enter_current(self: &Rc<Self>, fresh: bool) {
        let Some(route) = self.current_route() else {
            return;
        };
        if let Route::Watch(url) = route {
            let id = crate::ytdlp::youtube_id(&url);
            self.enter_watch(&url, id, None);
            return;
        }
        let (reload, scroll) = {
            let mut nav = self.nav.borrow_mut();
            let Some(e) = nav.current_mut() else { return };
            let reload = fresh
                || e.state == LoadState::Error
                || (e.state == LoadState::Ready && e.list.items.is_empty());
            if !reload {
                e.list.update_images();
            }
            (reload, e.scroll)
        };
        if reload {
            self.load_entry();
        } else {
            self.show_entry();
        }
        let app = self.app();
        app.set_browse_scroll(scroll);
        // El ListView todavía no conoce la altura del contenido nuevo.
        let weak = app.as_weak();
        slint::Timer::single_shot(Duration::from_millis(60), move || {
            if let Some(a) = weak.upgrade() {
                a.set_browse_scroll(scroll);
            }
        });
    }

    /// Muestra la página explorar (0) o el vídeo (1). Fuera del vídeo se
    /// desactiva la pista de vídeo de mpv: el audio sigue sonando sin
    /// decodificar ni dibujar fotogramas que nadie ve.
    pub fn set_page(&self, page: i32) {
        let app = self.app();
        if app.get_page() == page {
            return;
        }
        app.set_page(page);
        self.warm_timer.stop();
        if app.get_has_media() {
            if page == 1 {
                self.show_video_track();
            } else {
                self.hide_video_track();
            }
        }
        self.update_loading();
        if page == 1 {
            app.invoke_focus_player();
        }
    }

    /// Quita la pista de vídeo en mpv: el audio sigue sonando sin decodificar
    /// ni dibujar fotogramas que nadie ve. Sin esperar a mpv: mientras lo
    /// hace, el hilo que le da el audio está ocupado, y si además esperase a
    /// que se dibujara un fotograma más (ver `VideoSurface::draw`), el
    /// sonido se cortaría (petardeo).
    fn hide_video_track(&self) {
        if self.video_off.replace(true) {
            return;
        }
        let app = self.app();
        self.video_hidden
            .set(app.get_video_ready() && self.video_height.get() > 0);
        let _ = self.mpv.command_async(&["set", "vid", "no"]);
    }

    /// Vuelve a poner la pista de vídeo. Tarda un momento en alcanzar al
    /// audio (mpv decodifica desde el fotograma clave anterior): mientras, se
    /// ve la miniatura en vez del último fotograma de antes, parado.
    fn show_video_track(&self) {
        if !self.video_off.replace(false) {
            return;
        }
        if self.video_hidden.replace(false) {
            self.app().set_video_ready(false);
            self.video_returning.set(true);
            let poster = self
                .current_url
                .borrow()
                .as_deref()
                .and_then(crate::ytdlp::youtube_id)
                .map(|id| self.src().thumb(&id));
            self.show_poster(poster);
            // Por si mpv no dibuja ninguno nuevo (p. ej. en pausa).
            self.returning_timer.start(
                slint::TimerMode::SingleShot,
                Duration::from_secs(3),
                || {
                    crate::with_state(|st| st.video_frame_shown());
                },
            );
        }
        let _ = self.mpv.command_async(&["set", "vid", "auto"]);
    }

    /// El ratón pasa por el reproductor reducido: probablemente se va a volver
    /// al vídeo, así que se pone ya su pista para que esté al día al hacer
    /// clic. Si se va sin volver, se quita otra vez al poco.
    pub fn warm_video(&self, hovered: bool) {
        let app = self.app();
        if app.get_page() == 1 || !app.get_has_media() {
            return;
        }
        if hovered {
            self.warm_timer.stop();
            self.show_video_track();
        } else {
            self.warm_timer
                .start(slint::TimerMode::SingleShot, Duration::from_secs(2), || {
                    crate::with_state(|st| {
                        if st.app().get_page() != 1 && st.app().get_has_media() {
                            st.hide_video_track();
                        }
                    })
                });
        }
    }

    /// Vuelca la página actual en la interfaz.
    fn show_entry(&self) {
        let app = self.app();
        let nav = self.nav.borrow();
        let Some(e) = nav.current() else { return };
        app.set_can_back(nav.index > 0);
        app.set_at_home(e.route == Route::Home);
        let url = match &e.route {
            Route::Home => String::new(),
            Route::Search(q) => q.clone(),
            Route::Channel(id) => format!("https://www.youtube.com/channel/{id}"),
            Route::Playlist(id) => format!("https://www.youtube.com/playlist?list={id}"),
            Route::Watch(url) => url.clone(),
        };
        app.set_url(url.into());
        if matches!(e.route, Route::Watch(_)) {
            return;
        }
        self.set_page(0);

        self.stop_preview();
        self.note_progress(false);
        e.list.refresh_progress();
        app.set_browse_items(ModelRc::from(e.list.model.clone()));
        e.list.rows.set_cols(app.get_browse_cols().max(1) as usize);
        app.set_browse_rows(ModelRc::from(e.list.rows.clone()));
        app.set_browse_state(e.state as i32);
        app.set_browse_error(e.error.as_str().into());
        app.set_browse_loading_more(e.list.loading_more);
        app.set_browse_has_more(e.continuation.is_some());

        // En Inicio, los filtros son las pestañas de la sección de la barra.
        let home = (e.route == Route::Home).then(|| HOME_TABS[e.tab].1.section());
        let section = home.map_or_else(Vec::new, |s| self.section_tabs(s));
        let tabs: Vec<&str> = match &e.route {
            Route::Home if section.len() > 1 => {
                section.iter().map(|&i| i18n::tr(HOME_TABS[i].0)).collect()
            }
            Route::Search(_) => SEARCH_TABS.iter().map(|t| i18n::tr(t.0)).collect(),
            Route::Channel(_) => e.tabs.iter().map(|t| t.title.as_str()).collect(),
            _ => Vec::new(),
        };
        app.set_browse_tabs(strings_tabs(&tabs));
        let tab = match &e.route {
            Route::Home => section.iter().position(|&i| i == e.tab).unwrap_or(0),
            _ => e.tab,
        };
        app.set_browse_tab(if e.query.is_empty() { tab as i32 } else { -1 });
        app.set_side_section(home.map_or(-1, |s| s as i32));
        app.set_browse_vertical(e.list.only_shorts());

        let header = e.header.as_ref();
        let is_channel = matches!(e.route, Route::Channel(_));
        let channel_id = match &e.route {
            Route::Channel(id) => id.clone(),
            _ => String::new(),
        };
        app.set_browse_title(match &e.route {
            Route::Channel(_) | Route::Playlist(_) => {
                header.map(|h| h.title.as_str()).unwrap_or("").into()
            }
            _ => "".into(),
        });
        app.set_browse_subtitle(header.map(|h| h.meta.as_str()).unwrap_or("").into());
        app.set_browse_show_avatar(is_channel);
        app.set_browse_avatar(e.avatar.clone());
        app.set_browse_query(e.query.as_str().into());
        app.set_browse_can_follow(is_channel && header.is_some());
        app.set_browse_following(is_channel && self.is_following(&channel_id));

        let icons = app.global::<Icons>();
        let (icon, title, text) = match (&e.route, HOME_TABS.get(e.tab).map(|t| t.1)) {
            (Route::Home, Some(HomeSource::Subscriptions)) if !self.src().signed_in() => (
                icons.get_non_starred(),
                t!("No sigues ningún canal"),
                t!("Abre un canal y pulsa «Seguir» para ver aquí sus vídeos nuevos. No hace falta cuenta: la lista se guarda en este equipo."),
            ),
            (Route::Home, Some(HomeSource::History)) => {
                (icons.get_history(), t!("Historial vacío"), t!("Los vídeos que abras aparecerán aquí."))
            }
            (Route::Home, Some(HomeSource::Downloads)) => (
                icons.get_download(),
                t!("Nada descargado todavía"),
                t!("Lo que descargues desde el panel de descargas aparecerá aquí, y se puede ver sin conexión."),
            ),
            (Route::Channel(_), _) if !e.query.is_empty() => (icons.get_search(), t!("Sin resultados en este canal"), t!("Prueba con otras palabras.")),
            (Route::Search(_), _) => (icons.get_search(), t!("Sin resultados"), t!("Prueba con otras palabras.")),
            (Route::Playlist(_), _) => (icons.get_related(), t!("Lista vacía"), t!("Esta lista no tiene vídeos disponibles.")),
            _ => (icons.get_video(), t!("Nada por aquí"), t!("Esta sección no tiene contenido ahora mismo.")),
        };
        app.set_browse_empty_icon(icon);
        app.set_browse_empty_title(title.into());
        app.set_browse_empty_text(text.into());
    }

    // --- Carga de páginas -----------------------------------------------------

    fn load_entry(self: &Rc<Self>) {
        // Carga nueva: la anterior queda cancelada (el intento entre fuentes lo
        // mira entre candidato y candidato).
        let marca = self.cancela.fetch_add(1, Ordering::SeqCst);
        let (route, tab, gen, params, query, token) = {
            let mut nav = self.nav.borrow_mut();
            let Some(e) = nav.current_mut() else { return };
            let gen = e.list.restart();
            e.peticion = marca;
            // La carga anterior de ESTA entrada queda cancelada.
            e.cancela.store(true, Ordering::SeqCst);
            e.cancela = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            e.state = LoadState::Loading;
            e.continuation = None;
            (
                e.route.clone(),
                e.tab,
                gen,
                e.tabs.get(e.tab).map(|t| t.params.clone()),
                e.query.clone(),
                e.cancela.clone(),
            )
        };
        self.show_entry();
        self.app().set_browse_scroll(0.0);
        let s = self.src_aqui();

        let spawn = |endpoint: Endpoint, f: Box<dyn FnOnce() -> Result<Page, String> + Send>| {
            background(f, move |st, result| {
                st.apply_page(gen, marca, result, endpoint, false)
            });
        };
        match route {
            Route::Home => match HOME_TABS[tab].1 {
                HomeSource::ForYou => spawn(
                    Endpoint::Feed,
                    Box::new(|| s.feed("FEwhat_to_watch").map_err(por_texto)),
                ),
                // Con sesión, las suscripciones de la cuenta; sin ella, los canales seguidos.
                HomeSource::Subscriptions if s.signed_in() => spawn(
                    Endpoint::Feed,
                    Box::new(|| s.feed("FEsubscriptions").map_err(por_texto)),
                ),
                HomeSource::Subscriptions => self.load_subscriptions(gen, marca),
                HomeSource::History => {
                    let items = crate::history::snapshot()
                        .iter()
                        .map(history_item)
                        .collect();
                    self.apply_page(
                        gen,
                        marca,
                        Ok(Page {
                            items,
                            ..Default::default()
                        }),
                        Endpoint::Browse,
                        false,
                    );
                }
                HomeSource::Downloads => {
                    let items = self.downloaded_items();
                    crate::library::save_thumbs(
                        items
                            .iter()
                            .map(|i| crate::ids::ContentId::from(i.id.clone()))
                            .collect(),
                    );
                    self.apply_page(
                        gen,
                        marca,
                        Ok(Page {
                            items,
                            ..Default::default()
                        }),
                        Endpoint::Browse,
                        false,
                    );
                }
                HomeSource::Shorts => spawn(
                    Endpoint::Shorts,
                    Box::new(|| s.shorts(None).map_err(por_texto)),
                ),
                HomeSource::Browse(id) => spawn(
                    Endpoint::Browse,
                    Box::new(move || s.browse(id, None).map_err(por_texto)),
                ),
            },
            Route::Search(q) => {
                let filter = SEARCH_TABS
                    .get(tab)
                    .map(|t| t.1)
                    .unwrap_or(SearchFilter::All);
                spawn(
                    Endpoint::Search,
                    Box::new(move || {
                        crate::source::attempt::intenta(
                            crate::source::cap::Cap::Search,
                            s.id(),
                            || token.load(Ordering::SeqCst),
                            Instant::now() + Duration::from_secs(12),
                            |a, _plazo| a.search(&q, filter),
                        )
                        // La fuente que respondió manda: se sella en la página
                        // y la entrada la adopta al aplicarla.
                        .map(|r| {
                            if !r.skipped.is_empty() {
                                let saltadas: Vec<_> =
                                    r.skipped.iter().map(|(id, f)| (id.key(), f)).collect();
                                crate::dbg_log(&format!("busqueda: saltadas {saltadas:?}"));
                            }
                            let mut p = r.value;
                            p.source = r.source;
                            p
                        })
                        .map_err(por_texto)
                    }),
                );
            }
            Route::Channel(id) if !query.is_empty() => spawn(
                Endpoint::Browse,
                Box::new(move || s.channel_search(&id, &query).map_err(por_texto)),
            ),
            Route::Channel(id) => {
                spawn(
                    Endpoint::Browse,
                    Box::new(move || match params {
                        Some(p) => s.browse(&id, Some(&p)).map_err(por_texto),
                        // Primero la pestaña «Vídeos»; algunos canales (temas
                        // musicales, p. ej.) no la tienen.
                        None => s
                            .browse(&id, Some(CHANNEL_VIDEOS_PARAMS))
                            .map_err(por_texto)
                            .ok()
                            .filter(|p| !p.items.is_empty())
                            .map_or_else(|| s.browse(&id, None).map_err(por_texto), Ok),
                    }),
                );
            }
            Route::Playlist(id) => spawn(
                Endpoint::Browse,
                Box::new(move || s.browse(&format!("VL{id}"), None).map_err(por_texto)),
            ),
            Route::Watch(_) => {}
        }
    }

    fn apply_page(
        self: &Rc<Self>,
        gen: u64,
        peticion: u64,
        mut result: Result<Page, String>,
        endpoint: Endpoint,
        append: bool,
    ) {
        self.trim_soon();
        // Vale sólo la respuesta de ESTA petición: la generación de la lista
        // se repite entre listas y una respuesta vieja caería en otra página.
        let vale = {
            let nav = self.nav.borrow();
            nav.entries
                .iter()
                .any(|e| e.list.gen == gen && e.peticion == peticion)
        };
        if !vale {
            return;
        }
        // Las suscripciones de la cuenta traen también la lista de canales.
        if let Some(channels) = result.as_mut().ok().and_then(|p| p.channels.take()) {
            self.set_account_channels(channels);
        }
        let mut avatar = None;
        let mut more = false;
        let hide_shorts = self.hide_shorts();
        {
            let mut nav = self.nav.borrow_mut();
            let Some((e, current)) = nav.by_gen(gen) else {
                return;
            };
            if e.peticion != peticion {
                return;
            }
            e.list.loading_more = false;
            match result {
                Ok(page) => {
                    // Si respondió otra fuente (intento entre fuentes), la
                    // página pasa a ser suya: al volver aquí se sigue en ella.
                    // Prueba manual del contrato con la fuente real, con el
                    // cliente ya caliente (ver YTMPV_CONTRATO).
                    #[cfg(debug_assertions)]
                    if std::env::var_os("YTMPV_CONTRATO").is_some()
                        && !CONTRATO_HECHO.swap(true, Ordering::SeqCst)
                    {
                        background(
                            || {
                                crate::source::fixture::contrato(
                                    &crate::source::v1::V1,
                                    "FEwhat_to_watch",
                                    "jNQXAC9IVRw",
                                )
                            },
                            |_st, r| match r {
                                Ok(()) => crate::dbg_log("contrato fuente real: OK"),
                                Err(e) => crate::dbg_log(&format!("contrato fuente real: {e}")),
                            },
                        );
                    }
                    // La fuente vencedora se queda en la ENTRADA; la preferida
                    // no se mueve por un fallo pasajero.
                    if page.source != e.source {
                        e.source = page.source;
                    }
                    if !append {
                        // Las pestañas del inicio son las de la app, aunque la
                        // página sea un canal de YouTube (Música, Noticias…).
                        if !page.tabs.is_empty()
                            && matches!(e.route, Route::Channel(_))
                            && e.query.is_empty()
                        {
                            e.tabs = page.tabs;
                            e.tab = page.selected_tab;
                        }
                        if page.header.is_some() {
                            avatar = page
                                .header
                                .as_ref()
                                .map(|h| h.avatar.clone())
                                .filter(|a| !a.is_empty());
                            e.header = page.header;
                        }
                    }
                    // Una continuación que no trae nada termina la lista; si
                    // sólo trae repetidos, se pide la siguiente (unas pocas veces).
                    e.continuation = page
                        .continuation
                        .filter(|_| !page.items.is_empty() || !append)
                        .map(|t| (endpoint, t));
                    let added = e.list.append(page.items, hide_shorts);
                    e.list.dry = if added == 0 && append {
                        e.list.dry + 1
                    } else {
                        0
                    };
                    more = e.list.dry > 0 && e.list.dry < 4 && e.continuation.is_some() && current;
                    e.state = LoadState::Ready;
                }
                Err(err) if append => {
                    e.continuation = None;
                    drop(nav);
                    self.toast(t!(
                        "No se pudieron cargar más resultados: {}",
                        ellipsize(&err, 60)
                    ));
                    self.show_entry();
                    return;
                }
                Err(err) => {
                    e.state = LoadState::Error;
                    e.error = err;
                }
            }
            if !current {
                // Se verá al volver a ella; las miniaturas se piden entonces.
                return;
            }
            e.list.update_images();
        }
        self.show_entry();
        if more {
            self.browse_load_more();
        }
        if let Some(url) = avatar {
            thumbs::request(
                &url,
                || true,
                move |px| {
                    on_ui(move |st| {
                        let img = px.into_image();
                        let mut nav = st.nav.borrow_mut();
                        if let Some((e, current)) = nav.by_gen(gen) {
                            e.avatar = img.clone();
                            if current {
                                st.app().set_browse_avatar(img);
                            }
                        }
                    })
                },
            );
        }
    }

    pub fn browse_load_more(self: &Rc<Self>) {
        let (gen, peticion, endpoint, token) = {
            let mut nav = self.nav.borrow_mut();
            let Some(e) = nav.current_mut() else { return };
            if e.list.loading_more || e.state != LoadState::Ready {
                return;
            }
            let Some((endpoint, token)) = e.continuation.clone() else {
                return;
            };
            e.list.loading_more = true;
            (e.list.gen, e.peticion, endpoint, token)
        };
        self.app().set_browse_loading_more(true);
        let s = self.src_aqui();
        background(
            move || s.continuation(endpoint, &token).map_err(por_texto),
            move |st, result| st.apply_page(gen, peticion, result, endpoint, true),
        );
    }

    /// Clic en un filtro (en Inicio, de la sección de la barra lateral).
    pub fn browse_tab_selected(self: &Rc<Self>, chip: i32) {
        let chip = chip.max(0) as usize;
        {
            let mut nav = self.nav.borrow_mut();
            let Some(e) = nav.current_mut() else { return };
            e.query.clear();
            if e.route == Route::Home {
                e.tab = self
                    .section_tabs(HOME_TABS[e.tab].1.section())
                    .get(chip)
                    .copied()
                    .unwrap_or(e.tab);
            } else {
                e.tab = chip;
            }
        }
        self.load_entry();
    }

    /// Busca en el canal abierto; con el texto vacío vuelve a sus vídeos.
    pub fn browse_search(self: &Rc<Self>, query: &str) {
        {
            let mut nav = self.nav.borrow_mut();
            let Some(e) = nav
                .current_mut()
                .filter(|e| matches!(e.route, Route::Channel(_)) && e.query != query.trim())
            else {
                return;
            };
            e.query = query.trim().to_string();
        }
        self.load_entry();
    }

    /// Ha cambiado el número de tarjetas por fila de la cuadrícula.
    pub fn browse_cols_changed(&self, cols: i32) {
        if let Some(e) = self
            .nav
            .borrow()
            .current()
            .filter(|e| !matches!(e.route, Route::Watch(_)))
        {
            e.list.rows.set_cols(cols.max(1) as usize);
        }
    }

    /// La interfaz avisa de qué tarjetas se ven.
    pub fn browse_visible(&self, first: i32, end: i32) {
        if let Some(e) = self.nav.borrow_mut().current_mut() {
            e.list
                .set_visible(first.max(0) as usize..end.max(0) as usize);
        }
    }

    pub fn related_visible(&self, first: i32, end: i32) {
        self.related
            .borrow_mut()
            .list
            .set_visible(first.max(0) as usize..end.max(0) as usize);
    }

    pub fn set_hide_shorts(self: &Rc<Self>, hide: bool) {
        self.config.borrow_mut().hide_shorts = hide;
        self.config.borrow().save();
        self.reset_pages();
    }

    /// Tras cambiar lo que se muestra (Shorts, cuenta), las páginas ya
    /// cargadas se vuelven a pedir: la actual ahora y las demás al volver.
    pub fn reset_pages(self: &Rc<Self>) {
        let default_tab = self.default_home_tab();
        let current = {
            let mut nav = self.nav.borrow_mut();
            for e in &mut nav.entries {
                e.list.restart();
                e.state = LoadState::Ready;
                // Sólo si la suya ya no se ofrece (Shorts, «Para ti»).
                if e.route == Route::Home && !self.home_tab_visible(e.tab) {
                    e.tab = default_tab;
                }
            }
            nav.current().map(|e| e.route.clone())
        };
        if current.is_some_and(|r| !matches!(r, Route::Watch(_))) {
            self.load_entry();
        }
    }

    pub fn browse_retry(self: &Rc<Self>) {
        self.load_entry();
    }

    fn load_subscriptions(self: &Rc<Self>, gen: u64, marca: u64) {
        let subs = self.config.borrow().subscriptions.clone();
        let cached = self
            .subs_cache
            .borrow()
            .as_ref()
            .filter(|(t, _)| t.elapsed() < SUBS_TTL)
            .map(|c| c.1.clone());
        if let Some(items) = cached.or_else(|| subs.is_empty().then(Vec::new)) {
            self.apply_page(
                gen,
                marca,
                Ok(Page {
                    items,
                    ..Default::default()
                }),
                Endpoint::Browse,
                false,
            );
            return;
        }
        let fuente = self.src_aqui();
        let load = move || {
            let mut all: Vec<(Item, i64)> = Vec::new();
            let mut errors = Vec::new();
            // Ocho canales a la vez.
            for chunk in subs.chunks(8) {
                let results: Vec<Result<Vec<(Item, i64)>, String>> = std::thread::scope(|s| {
                    let handles: Vec<_> = chunk
                        .iter()
                        .map(|sub| {
                            s.spawn(move || fuente.channel_videos(&sub.id).map_err(por_texto))
                        })
                        .collect();
                    handles
                        .into_iter()
                        .map(|h| h.join().unwrap_or_else(|_| Err("error interno".into())))
                        .collect()
                });
                for r in results {
                    match r {
                        Ok(v) => all.extend(v),
                        Err(e) => errors.push(e),
                    }
                }
            }
            all.sort_by_key(|x| std::cmp::Reverse(x.1));
            let items: Vec<Item> = all.into_iter().map(|x| x.0).take(150).collect();
            if items.is_empty() && !errors.is_empty() {
                return Err(errors.swap_remove(0));
            }
            Ok(Page {
                items,
                ..Default::default()
            })
        };
        background(load, move |st, result| {
            if let Ok(p) = &result {
                *st.subs_cache.borrow_mut() = Some((Instant::now(), p.items.clone()));
            }
            st.apply_page(gen, marca, result, Endpoint::Browse, false);
        });
    }

    // --- Abrir elementos ------------------------------------------------------

    pub fn open_item(self: &Rc<Self>, item: Item) {
        // Un elemento de una fuente que esta compilación no tiene no se puede
        // resolver: mejor decirlo que pedirlo a la fuente equivocada.
        if crate::ids::ContentId::from(item.id.clone()).inerte() {
            self.toast(t!(
                "Este elemento es de una fuente que esta versión no tiene"
            ));
            return;
        }
        // El elemento manda: las acciones siguientes van a SU fuente. La
        // página que se abra ya se lleva la fuente consigo (ver `open_page`).
        self.source.set(item.source);
        self.tools.borrow_mut().source = item.source;
        match item.kind {
            Kind::Video => self.open_video(&item.id, Some(&item)),
            Kind::Short => self.open_short(item, Vec::new()),
            Kind::Channel => self.navigate(Route::Channel(item.id)),
            Kind::Playlist => self.navigate(Route::Playlist(item.id)),
            Kind::Mix if !item.video_id.is_empty() => self.open_video(&item.video_id, None),
            Kind::Mix => self.toast(t!("Este mix no se puede abrir")),
        }
    }

    /// Elemento de la tarjeta `index` de la página actual o (`related`) del panel.
    fn item_at(&self, related: bool, index: i32) -> Option<Item> {
        if related {
            self.related
                .borrow()
                .list
                .items
                .get(index as usize)
                .cloned()
        } else {
            self.nav
                .borrow()
                .current()?
                .list
                .items
                .get(index as usize)
                .cloned()
        }
    }

    pub fn open_card(self: &Rc<Self>, index: i32) {
        let item = self.item_at(false, index);
        match item {
            Some(item) if item.kind == Kind::Short => {
                let nav = self.nav.borrow();
                let shorts = nav
                    .current()
                    .into_iter()
                    .flat_map(|e| &e.list.items)
                    .filter(|i| i.kind == Kind::Short)
                    .cloned()
                    .collect();
                drop(nav);
                self.open_short(item, shorts);
            }
            Some(item) => self.open_item(item),
            None => {}
        }
    }

    // --- Shorts ---------------------------------------------------------------

    /// Abre un Short; `list` son los que se pueden pasar a continuación.
    fn open_short(self: &Rc<Self>, item: Item, list: Vec<Item>) {
        {
            let mut q = self.shorts.borrow_mut();
            let items = if list.is_empty() {
                vec![item.clone()]
            } else {
                list
            };
            q.index = items.iter().position(|i| i.id == item.id).unwrap_or(0);
            q.items = items;
            q.continuation = None;
        }
        self.open_video(&item.id, Some(&item));
        self.extend_shorts();
    }

    /// ¿Es ese vídeo un Short de la lista? Si lo es, pasa a ser el actual.
    pub fn select_short(&self, url: &str) -> bool {
        let mut q = self.shorts.borrow_mut();
        let found = q.items.iter().position(|i| url == watch_url(&i.id));
        if let Some(i) = found {
            q.index = i;
        }
        found.is_some()
    }

    /// Pasa al Short siguiente o al anterior, en la misma página del historial.
    pub fn step_short(self: &Rc<Self>, step: i32) {
        let item = {
            let mut q = self.shorts.borrow_mut();
            let next = q.index as i32 + step;
            match q.items.get(next.max(0) as usize).cloned() {
                Some(item) if next >= 0 => {
                    q.index = next as usize;
                    item
                }
                _ => return,
            }
        };
        if let Some(e) = self
            .nav
            .borrow_mut()
            .current_mut()
            .filter(|e| matches!(e.route, Route::Watch(_)))
        {
            e.route = Route::Watch(watch_url(&item.id));
        }
        self.open_video(&item.id, Some(&item));
        self.extend_shorts();
    }

    /// Pide más Shorts cuando quedan pocos por delante.
    fn extend_shorts(self: &Rc<Self>) {
        let token = {
            let mut q = self.shorts.borrow_mut();
            self.app().set_short_has_prev(q.index > 0);
            self.app().set_short_has_next(q.index + 1 < q.items.len());
            // Los de delante y el anterior, preparados para pasar a ellos al
            // momento: el siguiente, el primero (se piden del último al
            // primero, ver `prefetch_then`), y de este y del anterior se trae
            // también el principio del vídeo.
            let (i, tools) = (q.index, self.tools.borrow());
            for (k, preload) in [
                (i + 3, false),
                (i + 2, false),
                (i.wrapping_sub(1), true),
                (i + 1, true),
            ] {
                if let Some(item) = q.items.get(k).filter(|i| !i.live) {
                    crate::ytdlp::prefetch_then(&tools, &watch_url(&item.id), move |info| {
                        if preload {
                            on_ui(move |st| st.preload_streams(&info))
                        }
                    });
                }
            }
            if q.loading || q.items.len() > q.index + 6 {
                return;
            }
            q.loading = true;
            q.continuation.clone()
        };
        let s2 = self.src_aqui();
        background(
            move || s2.shorts(token.as_deref()).map_err(por_texto),
            |st, result| {
                let mut q = st.shorts.borrow_mut();
                q.loading = false;
                if let Ok(page) = result {
                    q.continuation = page.continuation;
                    for it in page.items {
                        if !q.items.iter().any(|x| x.id == it.id) {
                            q.items.push(it);
                        }
                    }
                    st.app().set_short_has_next(q.index + 1 < q.items.len());
                }
            },
        );
    }

    pub fn open_card_channel(self: &Rc<Self>, index: i32) {
        let item = self.item_at(false, index);
        match item {
            Some(it) if !it.channel_id.is_empty() => self.navigate(Route::Channel(it.channel_id)),
            Some(_) => self.toast(t!("No se encontró el canal")),
            None => {}
        }
    }

    pub fn open_video(self: &Rc<Self>, id: &str, item: Option<&Item>) {
        {
            // El segundo de inicio lo pone `open_input`, que llama aquí.
            let mut hint = self.hint.borrow_mut();
            hint.live = item.is_some_and(|i| i.live);
            hint.poster = item.map(|i| i.thumbnail.clone()).filter(|t| !t.is_empty());
        }
        self.open_watch(
            watch_url(id),
            Some(id.to_string()),
            item.map(|i| i.duration.clone()),
        );
    }

    /// Abre un vídeo (de YouTube u otra web) en la página del reproductor.
    pub fn open_watch(
        self: &Rc<Self>,
        url: String,
        video_id: Option<String>,
        duration: Option<String>,
    ) {
        if self.current_route() != Some(Route::Watch(url.clone())) {
            self.leave_current();
            // La fuente ya la fijó quien abre (el elemento manda, ver
            // `open_item`); aquí se copia, no se hereda la de la página anterior.
            let fuente = self.source.get();
            self.nav
                .borrow_mut()
                .push(Route::Watch(url.clone()), 0, fuente);
        }
        self.enter_watch(&url, video_id, duration);
    }

    fn enter_watch(self: &Rc<Self>, url: &str, video_id: Option<String>, duration: Option<String>) {
        self.show_entry();
        self.set_page(1);
        self.play_url(url);
        match video_id {
            Some(id) if self.related.borrow().video_id != id => {
                self.fetch_related(&id, duration.unwrap_or_default())
            }
            Some(_) => {}
            None => {
                self.related.borrow_mut().video_id.clear();
                self.app().set_related_state(0);
            }
        }
    }

    /// Texto de la barra: búsqueda o enlace de vídeo, canal o lista.
    pub fn open_input(self: &Rc<Self>, text: &str) {
        self.autoload.stop();
        let text = text.trim();
        if text.is_empty() {
            self.app().invoke_focus_url();
            return;
        }
        match self.src_aqui().classify(text) {
            Target::Search(q) if q.is_empty() => self.go_home(),
            Target::Search(q) => self.navigate(Route::Search(q)),
            Target::Video(id) if text.contains("/shorts/") => self.open_short(
                Item {
                    kind: Kind::Short,
                    id,
                    ..Default::default()
                },
                Vec::new(),
            ),
            Target::Video(id) => {
                self.hint.borrow_mut().start = self.src_aqui().link_start(text);
                self.open_video(&id, None)
            }
            Target::Channel(id) => self.navigate(Route::Channel(id)),
            Target::Playlist(id) => self.navigate(Route::Playlist(id)),
            Target::OtherUrl(url) => self.open_watch(url, None, None),
            Target::Resolve(url) => {
                self.toast(t!("Abriendo enlace…"));
                let s2 = self.src_aqui();
                background(
                    move || s2.resolve(&url).map_err(por_texto),
                    |st, result| match result {
                        Ok(Target::Video(id)) => st.open_video(&id, None),
                        Ok(Target::Channel(id)) => st.navigate(Route::Channel(id)),
                        Ok(Target::Playlist(id)) => st.navigate(Route::Playlist(id)),
                        Ok(_) => {}
                        Err(e) => st.toast(e),
                    },
                );
            }
        }
    }

    // --- Panel de relacionados ------------------------------------------------

    pub fn fetch_related(self: &Rc<Self>, id: &str, duration: String) {
        let gen = {
            let mut r = self.related.borrow_mut();
            r.video_id = id.to_string();
            r.duration = duration;
            r.channel_id.clear();
            r.continuation = None;
            r.list.restart()
        };
        let app = self.app();
        let r = self.related.borrow();
        r.list.rows.header.set(true);
        app.set_related_items(ModelRc::from(r.list.model.clone()));
        app.set_related_rows(ModelRc::from(r.list.rows.clone()));
        drop(r);
        app.set_related_state(1);
        app.set_related_has_more(false);
        app.set_related_loading_more(false);
        app.set_watch_avatar(slint::Image::default());
        app.set_watch_can_follow(false);
        if crate::net::offline() {
            app.set_related_state(3);
            app.set_related_error(crate::net::OFFLINE_MESSAGE.into());
            return;
        }
        let id = id.to_string();
        let s2 = self.src_aqui();
        background(
            move || s2.watch(&id).map_err(por_texto),
            move |st, result| st.apply_related(gen, result),
        );
    }

    fn apply_related(self: &Rc<Self>, gen: u64, result: Result<youtube::Watch, String>) {
        let app = self.app();
        if self.related.borrow().list.gen != gen {
            return;
        }
        let w = match result {
            Ok(w) => w,
            Err(e) => {
                app.set_related_state(3);
                app.set_related_error(e.into());
                return;
            }
        };
        app.set_watch_title(w.title.as_str().into());
        app.set_watch_channel(w.channel.as_str().into());
        app.set_watch_subscribers(w.subscribers.as_str().into());
        let meta: Vec<&str> = [w.views.as_str(), w.date.as_str()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect();
        app.set_watch_meta(meta.join(" · ").into());
        let desc: String = w.description.chars().take(6000).collect();
        app.set_watch_has_description(!desc.trim().is_empty());
        let desc = slint::StyledText::from_markdown(&self.src_aqui().description_markdown(&desc))
            .unwrap_or_else(|_| slint::StyledText::from_plain_text(desc.trim()));
        app.set_watch_description(desc);
        app.set_watch_can_follow(!w.channel_id.is_empty());
        app.set_watch_following(self.is_following(&w.channel_id));

        let (video_id, duration) = {
            let mut r = self.related.borrow_mut();
            r.channel_id = w.channel_id.clone();
            r.channel = w.channel.clone();
            r.avatar_url = w.avatar.clone();
            app.set_related_has_more(w.related.continuation.is_some());
            r.continuation = w.related.continuation;
            r.list.append(w.related.items, self.hide_shorts());
            r.list.update_images();
            (r.video_id.clone(), r.duration.clone())
        };
        app.set_related_state(2);
        if !w.avatar.is_empty() {
            thumbs::request(
                &w.avatar,
                || true,
                move |px| {
                    on_ui(move |st| {
                        if st.related.borrow().list.gen == gen {
                            st.app().set_watch_avatar(px.into_image());
                        }
                    })
                },
            );
        }
        self.add_history(HistoryItem {
            id: video_id,
            title: w.title,
            channel: w.channel,
            channel_id: w.channel_id,
            duration,
        });
    }

    pub fn related_load_more(self: &Rc<Self>) {
        let (gen, token) = {
            let mut r = self.related.borrow_mut();
            if r.list.loading_more {
                return;
            }
            let Some(token) = r.continuation.clone() else {
                return;
            };
            r.list.loading_more = true;
            (r.list.gen, token)
        };
        self.app().set_related_loading_more(true);
        let s2 = self.src_aqui();
        background(
            move || s2.continuation(Endpoint::Next, &token).map_err(por_texto),
            move |st, result| {
                let mut r = st.related.borrow_mut();
                if r.list.gen != gen {
                    return;
                }
                r.list.loading_more = false;
                r.continuation = match result {
                    Ok(mut page) => {
                        page.items.retain(|i| i.id != r.video_id);
                        let more = page.continuation.filter(|_| !page.items.is_empty());
                        r.list.append(page.items, st.hide_shorts());
                        more
                    }
                    Err(_) => None,
                };
                r.list.update_images();
                let app = st.app();
                app.set_related_loading_more(false);
                app.set_related_has_more(r.continuation.is_some());
            },
        );
    }

    /// El puntero se ha quedado sobre una tarjeta: se pide ya la información
    /// del vídeo para que empiece al momento si se abre.
    pub fn hover_card(&self, index: i32) {
        let item = self.item_at(false, index);
        self.prefetch_item(item.as_ref());
        self.start_preview(item.as_ref(), index, false);
    }

    pub fn hover_related(&self, index: i32) {
        let item = self.item_at(true, index);
        self.prefetch_item(item.as_ref());
        self.start_preview(item.as_ref(), index, true);
    }

    /// Vista previa animada de la tarjeta `index` (de la cuadrícula o de los
    /// relacionados) mientras el puntero sigue encima.
    fn start_preview(&self, item: Option<&Item>, index: i32, related: bool) {
        self.stop_preview();
        // Sin aceleración gráfica no: redibujar la ventana a cada fotograma
        // ocupa medio procesador.
        if self.costly_redraw()
            || crate::net::offline()
            || !self.ofrece(crate::source::cap::Cap::Preview)
        {
            return;
        }
        let Some(item) = item.filter(|i| i.kind == Kind::Video && !i.live) else {
            return;
        };
        let app = self.app();
        app.set_preview_frame(slint::Image::default());
        app.set_preview_related(related);
        app.set_preview_index(index);
        crate::preview::start(&item.id, &item.preview, |id, px| {
            on_ui(move |st| {
                if crate::preview::running(id) {
                    st.app().set_preview_frame(px.into_image());
                }
            })
        });
    }

    pub fn stop_preview(&self) {
        crate::preview::stop();
        self.app().set_preview_index(-1);
    }

    fn prefetch_item(&self, item: Option<&Item>) {
        // Sólo se adelanta lo que se puede resolver (no un id de otra build).
        if let Some(item) = item.filter(|i| {
            matches!(i.kind, Kind::Video | Kind::Short)
                && !i.live
                && crate::source::fuente_de(&crate::ids::ContentId::from(i.id.clone())).is_some()
        }) {
            crate::ytdlp::prefetch(&self.tools.borrow(), &watch_url(&item.id));
        }
    }

    pub fn open_related(self: &Rc<Self>, index: i32) {
        let item = self.item_at(true, index);
        if let Some(item) = item {
            self.open_item(item);
        }
    }

    pub fn open_watch_channel(self: &Rc<Self>) {
        let id = self.related.borrow().channel_id.clone();
        if !id.is_empty() {
            self.navigate(Route::Channel(id));
        }
    }

    pub fn related_retry(self: &Rc<Self>) {
        let (id, duration) = {
            let r = self.related.borrow();
            (r.video_id.clone(), r.duration.clone())
        };
        if !id.is_empty() {
            self.fetch_related(&id, duration);
        }
    }

    pub fn reset_related(&self) {
        let mut r = self.related.borrow_mut();
        r.list.restart();
        r.video_id.clear();
        r.continuation = None;
        self.app().set_related_state(0);
    }

    // --- Canales seguidos -------------------------------------------------------

    fn is_following(&self, channel_id: &str) -> bool {
        !channel_id.is_empty()
            && self
                .config
                .borrow()
                .subscriptions
                .iter()
                .any(|s| s.id == channel_id)
    }

    fn toggle_follow(self: &Rc<Self>, id: &str, name: &str, avatar: &str) {
        if id.is_empty() {
            return;
        }
        let now_following = {
            let mut cfg = self.config.borrow_mut();
            if let Some(pos) = cfg.subscriptions.iter().position(|s| s.id == id) {
                cfg.subscriptions.remove(pos);
                false
            } else {
                cfg.subscriptions.push(Subscription {
                    id: id.into(),
                    name: name.into(),
                    avatar: avatar.into(),
                });
                true
            }
        };
        self.config.borrow().save();
        *self.subs_cache.borrow_mut() = None;
        self.rebuild_side_channels();
        if !self.src().signed_in() {
            self.home_source_changed(HomeSource::Subscriptions);
        }
        self.toast(if now_following {
            t!(
                "Sigues a {}: sus vídeos nuevos aparecerán en Suscripciones",
                name
            )
        } else {
            t!("Has dejado de seguir a {}", name)
        });
        let app = self.app();
        if self.related.borrow().channel_id == id {
            app.set_watch_following(now_following);
        }
        if self.current_route() == Some(Route::Channel(id.to_string())) {
            app.set_browse_following(now_following);
        }
    }

    pub fn browse_toggle_follow(self: &Rc<Self>) {
        let target = {
            let nav = self.nav.borrow();
            nav.current().and_then(|e| match (&e.route, &e.header) {
                (Route::Channel(id), Some(h)) => {
                    Some((id.clone(), h.title.clone(), h.avatar.clone()))
                }
                _ => None,
            })
        };
        if let Some((id, name, avatar)) = target {
            self.toggle_follow(&id, &name, &avatar);
        }
    }

    pub fn watch_toggle_follow(self: &Rc<Self>) {
        let (id, name, avatar) = {
            let r = self.related.borrow();
            (
                r.channel_id.clone(),
                r.channel.clone(),
                r.avatar_url.clone(),
            )
        };
        self.toggle_follow(&id, &name, &avatar);
    }

    // --- Historial de reproducción --------------------------------------------

    fn add_history(&self, item: HistoryItem) {
        crate::history::add(item);
    }

    /// Completa la duración en el historial cuando llega la de yt-dlp.
    pub fn set_history_duration(&self, id: &str, duration: &str) {
        crate::history::set_duration(id, duration);
    }

    pub fn clear_history(self: &Rc<Self>) {
        crate::history::clear();
        crate::progress::clear();
        self.show_entry();
        self.toast(t!("Historial borrado"));
        self.home_source_changed(HomeSource::History);
    }

    /// Tarjetas de lo descargado. Canal y duración, del historial si el vídeo
    /// se abrió alguna vez.
    fn downloaded_items(&self) -> Vec<Item> {
        let history = crate::history::snapshot();
        crate::library::all(&self.config.borrow().library_dirs())
            .into_iter()
            .map(|f| {
                let seen = history.iter().find(|h| h.id == f.id);
                let size = crate::ytdlp::human_size(f.size as f64);
                Item {
                    kind: Kind::Video,
                    thumbnail: crate::library::thumbnail(&crate::ids::ContentId::from(
                        f.id.clone(),
                    )),
                    title: seen.map_or(f.title, |h| h.title.clone()),
                    channel: seen.map(|h| h.channel.clone()).unwrap_or_default(),
                    channel_id: seen.map(|h| h.channel_id.clone()).unwrap_or_default(),
                    duration: seen.map(|h| h.duration.clone()).unwrap_or_default(),
                    meta: if f.audio_only {
                        t!("Sólo audio · {}", size)
                    } else {
                        size
                    },
                    id: f.id,
                    ..Default::default()
                }
            })
            .collect()
    }

    fn current_home_source(&self) -> Option<HomeSource> {
        let nav = self.nav.borrow();
        let e = nav.current().filter(|e| e.route == Route::Home)?;
        Some(HOME_TABS[e.tab].1)
    }

    /// Ha terminado una descarga: si se está viendo la lista, se actualiza.
    pub fn library_changed(self: &Rc<Self>) {
        self.home_source_changed(HomeSource::Downloads);
    }

    /// Abre la pestaña «Descargados» de Inicio.
    pub fn show_downloads(self: &Rc<Self>) {
        self.open_section(Section::Downloads);
    }

    /// Se ha perdido la conexión: si Inicio estaba cargando algo de YouTube
    /// (p. ej. al abrir la app), se muestra lo descargado.
    pub fn offline_home(self: &Rc<Self>) {
        let pending = {
            let nav = self.nav.borrow();
            nav.current().is_some_and(|e| {
                e.route == Route::Home && matches!(e.state, LoadState::Loading | LoadState::Error)
            })
        };
        let local = matches!(
            self.current_home_source(),
            Some(HomeSource::History | HomeSource::Downloads)
        );
        if pending
            && !local
            && !crate::library::all(&self.config.borrow().library_dirs()).is_empty()
        {
            self.show_downloads();
            self.toast(t!(
                "Sin conexión a Internet: aquí tienes lo que has descargado"
            ));
        } else {
            self.show_entry();
        }
    }

    /// Ha vuelto la conexión: se repite lo que falló y se piden las
    /// miniaturas que faltaban.
    pub fn reload_after_offline(self: &Rc<Self>) {
        let (failed, watch) = {
            let nav = self.nav.borrow();
            let e = nav.current();
            (
                e.is_some_and(|e| e.state == LoadState::Error),
                e.is_some_and(|e| matches!(e.route, Route::Watch(_))),
            )
        };
        let app = self.app();
        if watch {
            if app.get_related_state() == 3 {
                self.related_retry();
            }
            let url = self.current_url.borrow().clone();
            if let Some(url) =
                url.filter(|_| !app.get_player_error().is_empty() && self.local.borrow().is_none())
            {
                self.play_url(&url);
            }
        } else if failed {
            self.load_entry();
        } else if let Some(e) = self.nav.borrow_mut().current_mut() {
            e.list.retry_images();
        }
        self.related.borrow_mut().list.retry_images();
        self.refresh_side_channels();
    }

    /// Pestaña de Inicio por defecto: con cuenta, sus recomendaciones; sin
    /// ella, los canales seguidos si hay y, si no, Música.
    fn default_home_tab(&self) -> usize {
        let has_subs = !self.config.borrow().subscriptions.is_empty();
        let source = match (self.src().signed_in(), has_subs) {
            (true, _) => HomeSource::ForYou,
            (false, true) => HomeSource::Subscriptions,
            _ => HomeSource::Browse("UC-9-kyTW8ZkZNDHQJ6FgpwQ"),
        };
        HOME_TABS.iter().position(|t| t.1 == source).unwrap_or(0)
    }

    /// Han cambiado los datos de esa lista (historial, descargas…): si se
    /// está viendo se recarga, y si es una página de «Atrás», al volver.
    fn home_source_changed(self: &Rc<Self>, source: HomeSource) {
        let showing = self.current_home_source() == Some(source);
        for e in &mut self.nav.borrow_mut().entries {
            if e.route == Route::Home && HOME_TABS[e.tab].1 == source {
                e.list.restart();
                e.state = LoadState::Ready;
            }
        }
        if showing {
            self.load_entry();
        }
    }
}

fn history_item(h: &HistoryItem) -> Item {
    Item {
        kind: Kind::Video,
        id: h.id.clone(),
        title: h.title.clone(),
        channel: h.channel.clone(),
        channel_id: h.channel_id.clone(),
        // La entrada guarda de qué fuente es; aquí se pinta con la suya.
        thumbnail: crate::source::reg::get(crate::ids::SourceId::default()).thumb(&h.id),
        duration: h.duration.clone(),
        ..Default::default()
    }
}
