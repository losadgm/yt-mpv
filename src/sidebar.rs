//! Canales de la barra lateral: los suscritos con la cuenta (de la página de
//! suscripciones de la tele, que ya los trae) y los seguidos aquí, con un
//! buscador. La lista de la cuenta se guarda en disco y se renueva como
//! mucho cada 12 h (o al abrir «Suscripciones», que la trae gratis). Como en
//! las tarjetas, sólo tienen avatar las filas que se ven y las cercanas.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::SystemTime;

use slint::{Model, VecModel};

use crate::nav::{Route, Window};
use crate::util::{file_age, load_json, write_atomic};
use crate::youtube::SubChannel;
use crate::{background, on_ui, thumbs, SideChannel, State};

const REFRESH_SECS: u64 = 12 * 3600;
/// Filas que se suponen a la vista hasta que la lista lo diga.
const FIRST_ROWS: usize = 20;

/// Adaptador de la fuente de la barra (la de la navegación, hoy la única).
fn src() -> &'static dyn crate::source::adapter::Source {
    crate::source::reg::get(crate::ids::SourceId::default())
}

#[derive(Default)]
pub struct SideChannels {
    /// Los `account` primeros son los de la cuenta, en el orden de YouTube;
    /// detrás, los seguidos aquí que no están en ella.
    all: RefCell<Vec<SubChannel>>,
    account: Cell<usize>,
    /// Filas del modelo: posiciones en `all` de los que pasan el buscador.
    shown: RefCell<Vec<usize>>,
    filter: RefCell<String>,
    /// Filas a la vista, y las que tienen el avatar pedido o puesto.
    visible: Cell<(usize, usize)>,
    requested: RefCell<HashSet<usize>>,
    window: Arc<Window>,
    /// Cambia con cada lista nueva: los avatares de la anterior se descartan.
    gen: Cell<u64>,
    pub model: Rc<VecModel<SideChannel>>,
    fetching: Cell<bool>,
    /// Cambia con la cuenta: lo pedido con la anterior se descarta.
    session: Cell<u64>,
}

fn saved_path() -> PathBuf {
    crate::util::app_cache_dir().join("canales.json")
}

/// Para buscar sin distinguir mayúsculas ni tildes.
fn fold(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .map(|c| match c {
            'á' | 'à' | 'ä' | 'â' | 'ã' => 'a',
            'é' | 'è' | 'ë' | 'ê' => 'e',
            'í' | 'ì' | 'ï' | 'î' => 'i',
            'ó' | 'ò' | 'ö' | 'ô' | 'õ' => 'o',
            'ú' | 'ù' | 'ü' | 'û' => 'u',
            'ñ' => 'n',
            'ç' => 'c',
            c => c,
        })
        .collect()
}

fn set_saved_date(date: SystemTime) {
    let _ = std::fs::File::options()
        .append(true)
        .open(saved_path())
        .and_then(|f| f.set_modified(date));
}

/// Al entrar con otra cuenta: la lista guardada era de la anterior.
pub fn forget_saved() {
    let _ = std::fs::remove_file(saved_path());
}

impl State {
    /// Ha cambiado la sesión.
    pub fn side_session_changed(self: &Rc<Self>) {
        self.side.session.set(self.side.session.get() + 1);
        self.side.fetching.set(false);
        self.refresh_side_channels();
    }

    /// Al cambiar la sesión y al volver la conexión (repite lo que falló, lista
    /// o avatares). Sin sesión se borra la
    /// lista guardada de la cuenta. Sólo la sesión de la tele (código) trae
    /// la lista; con las cookies del navegador quedan los seguidos aquí.
    pub fn refresh_side_channels(self: &Rc<Self>) {
        let path = saved_path();
        let channels: Vec<SubChannel> = if src().signed_in() {
            load_json(&path)
        } else {
            forget_saved();
            Vec::new()
        };
        self.side.account.set(channels.len());
        *self.side.all.borrow_mut() = channels;
        self.rebuild_side_channels();
        let stale = file_age(&path).is_none_or(|age| age.as_secs() > REFRESH_SECS);
        if src().code_session() && stale && !self.side.fetching.replace(true) {
            let session = self.side.session.get();
            background(
                || {
                    src()
                        .subscriptions()
                        .map(Some)
                        .map_err(|f| crate::fail::texto(&f))
                },
                move |st, result| {
                    if st.side.session.get() != session {
                        return;
                    }
                    st.side.fetching.set(false);
                    if let Ok(Some(channels)) = result {
                        st.set_account_channels(channels);
                    }
                },
            );
        }
    }

    /// Canales de la cuenta recién llegados (también con la página de
    /// Suscripciones). Si no han cambiado, sólo se renueva la fecha del archivo.
    pub fn set_account_channels(&self, channels: Vec<SubChannel>) {
        if !src().code_session() {
            return;
        }
        let same = file_age(&saved_path()).is_some()
            && self.side.all.borrow()[..self.side.account.get()] == channels[..];
        if same {
            set_saved_date(SystemTime::now());
            return;
        }
        self.side.account.set(channels.len());
        *self.side.all.borrow_mut() = channels;
        self.save_account_channels();
        self.rebuild_side_channels();
    }

    fn save_account_channels(&self) {
        if let Ok(json) = serde_json::to_vec(&self.side.all.borrow()[..self.side.account.get()]) {
            let _ = write_atomic(&saved_path(), &json);
        }
    }

    /// La lista se acaba de crear (al arrancar o al desplegar la barra):
    /// empieza arriba y con el buscador vacío.
    pub fn side_opened(&self) {
        self.side.filter.borrow_mut().clear();
        self.side.visible.set((0, 0));
        self.apply_side_filter();
    }

    /// Tras cambiar los de la cuenta o los seguidos aquí.
    pub fn rebuild_side_channels(&self) {
        {
            let mut all = self.side.all.borrow_mut();
            all.truncate(self.side.account.get());
            let follows: Vec<SubChannel> = (self.config.borrow().subscriptions.iter())
                .filter(|f| !all.iter().any(|c| c.id == f.id))
                .map(|f| SubChannel {
                    id: f.id.clone(),
                    name: f.name.clone(),
                    avatar: f.avatar.clone(),
                    fresh: false,
                })
                .collect();
            all.extend(follows);
            self.app().set_side_show_channels(!all.is_empty());
        }
        self.apply_side_filter();
    }

    pub fn side_filter(&self, text: &str) {
        let text = fold(text.trim());
        if *self.side.filter.borrow() != text {
            *self.side.filter.borrow_mut() = text;
            self.apply_side_filter();
        }
    }

    fn apply_side_filter(&self) {
        let side = &self.side;
        {
            let filter = side.filter.borrow();
            let all = side.all.borrow();
            let shown: Vec<usize> = (0..all.len())
                .filter(|&i| fold(&all[i].name).contains(filter.as_str()))
                .collect();
            let rows = shown.iter().map(|&i| SideChannel {
                name: all[i].name.as_str().into(),
                avatar: Default::default(),
                fresh: all[i].fresh,
            });
            side.model.set_vec(rows.collect::<Vec<_>>());
            *side.shown.borrow_mut() = shown;
        }
        side.gen.set(side.gen.get() + 1);
        side.requested.borrow_mut().clear();
        let (first, end) = side.visible.get();
        self.side_visible(first as i32, if end == 0 { FIRST_ROWS } else { end } as i32);
    }

    /// Filas a la vista: ésas y las cercanas piden su avatar (a 48 px: se ve
    /// a 24, y así vale con escala 2); las lejanas lo sueltan.
    pub fn side_visible(&self, first: i32, end: i32) {
        let side = &self.side;
        let (first, end) = (first.max(0) as usize, end.max(0) as usize);
        side.visible.set((first, end));
        let rows = side.shown.borrow().len();
        let page = end.saturating_sub(first).max(1);
        let keep = first.saturating_sub(page)..(end + page).min(rows);
        side.window.set(keep.clone());
        let mut requested = side.requested.borrow_mut();
        requested.retain(|&row| {
            let near = keep.contains(&row);
            if !near {
                self.set_side_avatar(row, slint::Image::default());
            }
            near
        });
        let (all, shown, gen) = (side.all.borrow(), side.shown.borrow(), side.gen.get());
        for row in keep {
            let c = &all[shown[row]];
            if c.avatar.is_empty() || !requested.insert(row) {
                continue;
            }
            let window = side.window.clone();
            thumbs::request(
                &src().avatar(&c.avatar, 48),
                move || window.contains(row),
                move |px| {
                    on_ui(move |st| {
                        if st.side.gen.get() == gen && st.side.requested.borrow().contains(&row) {
                            st.set_side_avatar(row, px.into_image());
                        }
                    })
                },
            );
        }
    }

    fn set_side_avatar(&self, row: usize, avatar: slint::Image) {
        if let Some(mut data) = self.side.model.row_data(row) {
            data.avatar = avatar;
            self.side.model.set_row_data(row, data);
        }
    }

    /// Abre el canal; deja de marcarse como con vídeos nuevos.
    pub fn side_channel_selected(self: &Rc<Self>, row: i32) {
        let row = row.max(0) as usize;
        let Some(&i) = self.side.shown.borrow().get(row) else {
            return;
        };
        let (id, was_fresh) = {
            let c = &mut self.side.all.borrow_mut()[i];
            (c.id.clone(), std::mem::take(&mut c.fresh))
        };
        if was_fresh {
            // Guardarlo no cuenta como haber renovado la lista.
            let date = std::fs::metadata(saved_path()).and_then(|m| m.modified());
            self.save_account_channels();
            if let Ok(date) = date {
                set_saved_date(date);
            }
        }
        if let Some(mut data) = self.side.model.row_data(row) {
            data.fresh = false;
            self.side.model.set_row_data(row, data);
        }
        self.navigate(Route::Channel(id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fold_ignores_case_and_accents() {
        assert_eq!(fold("Canción ÑANDÚ"), "cancion nandu");
    }
}
