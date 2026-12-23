//! Idioma de la interfaz. Los textos se escriben en español en el código, y
//! las traducciones están en `lang/<idioma>/LC_MESSAGES/yt-mpv.po`: Slint las
//! lleva dentro de la interfaz (`@tr`) y aquí se leen las mismas para los
//! textos que salen de Rust (`t!`). Sólo se descifra el idioma elegido.
//!
//! Para añadir un idioma: `python3 lang/update-po.py <código>`, traducir el
//! `.po` nuevo y añadirlo a `LANGUAGES` y `CATALOGS`.

use std::collections::HashMap;
use std::fmt::Display;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

/// Idiomas de la interfaz: código y nombre en ese idioma. El primero es el
/// del código fuente.
pub const LANGUAGES: [(&str, &str); 2] = [("es", "Español"), ("en", "English")];
const CATALOGS: [&str; 2] = ["", include_str!("../lang/en/LC_MESSAGES/yt-mpv.po")];

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static LOADED: [OnceLock<HashMap<String, String>>; 2] = [const { OnceLock::new() }; 2];

/// Texto traducible, ya traducido. Con argumentos rellena los `{}` en orden,
/// o `{0}`, `{1}`… si la traducción los cambia de sitio (como en Slint).
macro_rules! t {
    ($text:literal) => {
        $crate::i18n::tr($text)
    };
    ($text:literal, $($arg:expr),+ $(,)?) => {
        $crate::i18n::fill($crate::i18n::tr($text), &[$(&$arg as &dyn std::fmt::Display),+])
    };
}

/// Marca un texto de una tabla constante para traducirlo al usarlo (`tr`).
pub const fn n(text: &'static str) -> &'static str {
    text
}

/// Idioma elegido (código de `LANGUAGES`; si no está, el primero). Para la
/// interfaz, después de crearla: Slint no tiene dónde guardarlo antes.
pub fn set(code: &str) {
    let i = LANGUAGES.iter().position(|(c, _)| *c == code).unwrap_or(0);
    CURRENT.store(i, Ordering::Relaxed);
    // Para Slint el español es el texto original («»).
    let _ = slint::select_bundled_translation(if i == 0 { "" } else { LANGUAGES[i].0 });
}

pub fn current() -> &'static str {
    LANGUAGES[CURRENT.load(Ordering::Relaxed)].0
}

/// Traducción de un texto, o el mismo si no la tiene.
pub fn tr(text: &str) -> &str {
    let i = CURRENT.load(Ordering::Relaxed);
    if i == 0 {
        return text;
    }
    LOADED[i]
        .get_or_init(|| parse(CATALOGS[i]))
        .get(text)
        .map_or(text, String::as_str)
}

pub fn fill(pattern: &str, args: &[&dyn Display]) -> String {
    let mut out = String::with_capacity(pattern.len() + 16);
    let (mut rest, mut next) = (pattern, 0);
    while let Some(i) = rest.find(['{', '}']) {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        if tail.starts_with("{{") || tail.starts_with("}}") {
            out.push_str(&tail[..1]);
            rest = &tail[2..];
            continue;
        }
        match tail.find('}').filter(|_| tail.starts_with('{')) {
            Some(end) => {
                let index = tail[1..end].parse().unwrap_or_else(|_| {
                    next += 1;
                    next - 1
                });
                if let Some(arg) = args.get(index) {
                    out.push_str(&arg.to_string());
                }
                rest = &tail[end + 1..];
            }
            None => {
                out.push_str(&tail[..1]);
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Entradas traducidas de un `.po` (sin contexto ni plurales: no se usan).
fn parse(po: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let (mut id, mut text, mut field) = (String::new(), String::new(), 0);
    let mut flush = |id: &mut String, text: &mut String| {
        if !id.is_empty() && !text.is_empty() {
            map.insert(std::mem::take(id), std::mem::take(text));
        }
        id.clear();
        text.clear();
    };
    for line in po.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("msgid ") {
            flush(&mut id, &mut text);
            field = 1;
            id.push_str(&unquote(rest));
        } else if let Some(rest) = line.strip_prefix("msgstr ") {
            field = 2;
            text.push_str(&unquote(rest));
        } else if line.starts_with('"') {
            match field {
                1 => id.push_str(&unquote(line)),
                2 => text.push_str(&unquote(line)),
                _ => {}
            }
        } else {
            field = 0;
        }
    }
    flush(&mut id, &mut text);
    map
}

fn unquote(s: &str) -> String {
    let s = s
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(s);
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some(c) => out.push(c),
            None => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fill_and_parse() {
        assert_eq!(fill("{} de {}", &[&1, &"dos"]), "1 de dos");
        assert_eq!(fill("{1} of {0} {{x}}", &[&"a", &"b"]), "b of a {x}");
        let po = "msgid \"\"\nmsgstr \"Content-Type: text/plain\\n\"\n\nmsgid \"Hola \\\"tú\\\"\"\nmsgstr \"\"\n\"Hi \\\"you\\\"\"\n\nmsgid \"Nada\"\nmsgstr \"\"\n";
        let map = parse(po);
        assert_eq!(
            map.get("Hola \"tú\"").map(String::as_str),
            Some("Hi \"you\"")
        );
        assert_eq!(map.len(), 1);
    }
}
