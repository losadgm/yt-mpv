//! Lo que una fuente SABE hacer, y con qué cuenta.
//!
//! La navegación pregunta por capacidades antes de ofrecer una acción; una
//! acción ausente se expresa como [`crate::fail::Fail::NotSupported`] por si
//! se llega a ella de todos modos (atajos, enlaces viejos, el historial).
//!
//! Las capacidades de la FUENTE son constantes de su adaptador. Si una depende
//! de la CUENTA (p. ej. las suscripciones necesitan sesión, y hay fuentes sin
//! cuentas), manda [`Session`]: una capacidad así se degrada a
//! [`Availability::NeedsSignIn`] mientras no haya sesión.

// La navegación empieza a preguntar en S6-7; hasta entonces el módulo está
// escrito entero y sin llamadores.
#![allow(dead_code)]

/// Acción que una fuente puede o no ofrecer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Cap {
    /// Iniciar sesión / cerrar sesión.
    SignIn,
    /// Búsqueda por texto.
    Search,
    /// Portada y recomendados.
    Feed,
    /// Página de canal.
    Channel,
    /// Lista de reproducción.
    Playlist,
    /// Vídeos cortos.
    Shorts,
    /// Paginación por continuación.
    Continuation,
    /// Miniatura de vista previa al pasar por encima.
    Preview,
    /// Página de vídeo con relacionados.
    Watch,
    /// Resolver un enlace pegado (o clasificar la entrada).
    Classify,
    /// Descarga con el ayudante.
    Downloads,
    /// Suscripciones: exige sesión y que la fuente las tenga.
    Subscriptions,
}

impl Cap {
    /// Nombre para componer mensajes.
    pub fn name(self) -> &'static str {
        match self {
            Cap::SignIn => "la sesión",
            Cap::Search => "buscar",
            Cap::Feed => "la portada",
            Cap::Channel => "los canales",
            Cap::Playlist => "las listas",
            Cap::Shorts => "los cortos",
            Cap::Continuation => "más resultados",
            Cap::Preview => "la vista previa",
            Cap::Watch => "la reproducción",
            Cap::Classify => "los enlaces pegados",
            Cap::Downloads => "las descargas",
            Cap::Subscriptions => "las suscripciones",
        }
    }
}

impl Cap {
    /// Código corto y estable (viaja del adaptador de prueba).
    pub fn code(self) -> &'static str {
        match self {
            Cap::SignIn => "signin",
            Cap::Search => "search",
            Cap::Feed => "feed",
            Cap::Channel => "channel",
            Cap::Playlist => "playlist",
            Cap::Shorts => "shorts",
            Cap::Continuation => "continuation",
            Cap::Preview => "preview",
            Cap::Watch => "watch",
            Cap::Classify => "classify",
            Cap::Downloads => "downloads",
            Cap::Subscriptions => "subs",
        }
    }

    /// Desde su código; lo desconocido es `None`.
    pub fn from_code(c: &str) -> Option<Cap> {
        Some(match c {
            "signin" => Cap::SignIn,
            "search" => Cap::Search,
            "feed" => Cap::Feed,
            "channel" => Cap::Channel,
            "playlist" => Cap::Playlist,
            "shorts" => Cap::Shorts,
            "continuation" => Cap::Continuation,
            "preview" => Cap::Preview,
            "watch" => Cap::Watch,
            "classify" => Cap::Classify,
            "downloads" => Cap::Downloads,
            "subs" => Cap::Subscriptions,
            _ => return None,
        })
    }
}

/// Qué cuenta hay: no todas las fuentes soportan cuentas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Session {
    /// Sin cuentas: las capacidades dependientes no se ofrecen nunca.
    SinCuentas,
    /// Con cuentas, ahora sin sesión (se puede iniciar).
    SinSesion,
    /// Con sesión iniciada.
    ConSesion,
}

/// Si una capacidad se puede usar ahora.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Availability {
    /// Se puede.
    Si,
    /// La fuente no la tiene (con o sin sesión).
    No,
    /// La fuente la tiene, pero hace falta iniciar sesión.
    NeedsSignIn,
}

/// Capacidades de una fuente. Máscara de bits: barato de copiar y de comparar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caps(u32);

impl Caps {
    /// Sin capacidades (fuente de sólo lectura, por ejemplo).
    pub const NONE: Caps = Caps(0);

    /// Compone una máscara a partir de una lista (en `const`).
    pub const fn of(caps: &[Cap]) -> Caps {
        let mut bits = 0;
        let mut i = 0;
        while i < caps.len() {
            bits |= bits_of(caps[i]);
            i += 1;
        }
        Caps(bits)
    }

    /// ¿La fuente declara la capacidad? No mira la cuenta: para eso,
    /// [`Caps::availability`].
    pub const fn has(self, cap: Cap) -> bool {
        self.0 & bits_of(cap) != 0
    }

    /// ¿Se puede usar AHORA?
    pub fn availability(self, cap: Cap, session: Session) -> Availability {
        if !self.has(cap) {
            return Availability::No;
        }
        if cap.needs_session() {
            return match session {
                Session::ConSesion => Availability::Si,
                // Sin sesión: si se puede iniciar, eso es lo que falta.
                Session::SinSesion if self.has(Cap::SignIn) => Availability::NeedsSignIn,
                Session::SinSesion | Session::SinCuentas => Availability::No,
            };
        }
        Availability::Si
    }
}

impl Cap {
    /// ¿Depende de la cuenta? (Las suscripciones son de la cuenta: sin sesión
    /// no hay nada que listar.)
    pub const fn needs_session(self) -> bool {
        matches!(self, Cap::Subscriptions)
    }
}

const fn bits_of(cap: Cap) -> u32 {
    match cap {
        Cap::SignIn => 1 << 0,
        Cap::Search => 1 << 1,
        Cap::Feed => 1 << 2,
        Cap::Channel => 1 << 3,
        Cap::Playlist => 1 << 4,
        Cap::Shorts => 1 << 5,
        Cap::Continuation => 1 << 6,
        Cap::Preview => 1 << 7,
        Cap::Watch => 1 << 8,
        Cap::Classify => 1 << 9,
        Cap::Downloads => 1 << 10,
        Cap::Subscriptions => 1 << 11,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMPLETA: Caps = Caps::of(&[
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
        Cap::SignIn,
        Cap::Subscriptions,
    ]);

    #[test]
    fn cada_capacidad_tiene_su_bit() {
        let todas = [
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
        ];
        for (i, a) in todas.iter().enumerate() {
            assert_eq!(Cap::from_code(a.code()), Some(*a));
            for b in &todas[i + 1..] {
                assert_ne!(bits_of(*a), bits_of(*b), "{a:?} y {b:?} comparten bit");
            }
            assert!(COMPLETA.has(*a));
        }
    }

    #[test]
    fn las_suscripciones_exigen_sesion() {
        // La fuente las tiene y deja iniciar sesión, pero no hay sesión.
        assert_eq!(
            COMPLETA.availability(Cap::Subscriptions, Session::SinSesion),
            Availability::NeedsSignIn
        );
        assert_eq!(
            COMPLETA.availability(Cap::Subscriptions, Session::ConSesion),
            Availability::Si
        );
        // Fuente sin cuentas: nunca.
        let sin_cuentas = Caps::of(&[Cap::Search, Cap::Subscriptions]);
        assert_eq!(
            sin_cuentas.availability(Cap::Subscriptions, Session::SinCuentas),
            Availability::No
        );
        // Lo que no depende de la cuenta no se degrada.
        assert_eq!(
            COMPLETA.availability(Cap::Watch, Session::SinSesion),
            Availability::Si
        );
        // Lo que la fuente no tiene: no.
        assert_eq!(
            Caps::NONE.availability(Cap::Watch, Session::ConSesion),
            Availability::No
        );
    }
}
