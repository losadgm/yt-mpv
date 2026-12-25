//! Puente con la configuración GTK del escritorio.
//!
//! Lee el tema GTK activo (xfconf, GSettings, settings.ini o `GTK_THEME`),
//! interpreta sus colores `@define-color` del CSS del tema, la fuente, la
//! preferencia clara/oscura, el color de acento y el tema de iconos, y vigila
//! los cambios para aplicarlos en caliente.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::portal;

use crate::util::{config_home, data_home, home};

#[derive(Clone, Copy, PartialEq)]
pub struct Rgba {
    pub r: f64,
    pub g: f64,
    pub b: f64,
    pub a: f64,
}

impl std::fmt::Debug for Rgba {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let c = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        write!(
            f,
            "#{:02x}{:02x}{:02x}{:02x}",
            c(self.r),
            c(self.g),
            c(self.b),
            c(self.a)
        )
    }
}

impl Rgba {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self {
            r: r as f64 / 255.0,
            g: g as f64 / 255.0,
            b: b as f64 / 255.0,
            a: 1.0,
        }
    }
    pub fn with_alpha(self, a: f64) -> Self {
        Self { a, ..self }
    }
    pub fn luminance(&self) -> f64 {
        let lin = |c: f64| {
            if c <= 0.03928 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(self.r) + 0.7152 * lin(self.g) + 0.0722 * lin(self.b)
    }
    pub fn contrast(&self, other: &Rgba) -> f64 {
        let (a, b) = (self.luminance(), other.luminance());
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }
    pub fn mix(self, other: Rgba, t: f64) -> Rgba {
        Rgba {
            r: self.r + (other.r - self.r) * t,
            g: self.g + (other.g - self.g) * t,
            b: self.b + (other.b - self.b) * t,
            a: self.a + (other.a - self.a) * t,
        }
    }
    /// Equivalente a `shade()` de GTK (escala luminosidad y saturación en HLS).
    pub fn shade(self, factor: f64) -> Rgba {
        let (h, mut l, mut s) = rgb_to_hls(self.r, self.g, self.b);
        l = (l * factor).clamp(0.0, 1.0);
        s = (s * factor).clamp(0.0, 1.0);
        let (r, g, b) = hls_to_rgb(h, l, s);
        Rgba { r, g, b, a: self.a }
    }
    /// Compone este color (posiblemente translúcido) sobre un fondo opaco.
    pub fn over(self, bg: Rgba) -> Rgba {
        Rgba {
            r: self.r * self.a + bg.r * (1.0 - self.a),
            g: self.g * self.a + bg.g * (1.0 - self.a),
            b: self.b * self.a + bg.b * (1.0 - self.a),
            a: 1.0,
        }
    }
    pub fn to_slint(self) -> slint::Color {
        slint::Color::from_argb_f32(self.a as f32, self.r as f32, self.g as f32, self.b as f32)
    }
}

fn rgb_to_hls(r: f64, g: f64, b: f64) -> (f64, f64, f64) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    if (max - min).abs() < f64::EPSILON {
        return (0.0, l, 0.0);
    }
    let d = max - min;
    let s = if l <= 0.5 {
        d / (max + min)
    } else {
        d / (2.0 - max - min)
    };
    let h = if r == max {
        (g - b) / d
    } else if g == max {
        2.0 + (b - r) / d
    } else {
        4.0 + (r - g) / d
    } * 60.0;
    (if h < 0.0 { h + 360.0 } else { h }, l, s)
}

fn hls_to_rgb(h: f64, l: f64, s: f64) -> (f64, f64, f64) {
    if s == 0.0 {
        return (l, l, l);
    }
    let m2 = if l <= 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let m1 = 2.0 * l - m2;
    let v = |mut hue: f64| {
        hue = hue.rem_euclid(360.0);
        if hue < 60.0 {
            m1 + (m2 - m1) * hue / 60.0
        } else if hue < 180.0 {
            m2
        } else if hue < 240.0 {
            m1 + (m2 - m1) * (240.0 - hue) / 60.0
        } else {
            m1
        }
    };
    (v(h + 120.0), v(h), v(h - 120.0))
}

// ---------------------------------------------------------------------------
// Paleta resultante
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct ThemeData {
    pub theme_name: String,
    pub dark: bool,
    pub window_bg: Rgba,
    pub window_fg: Rgba,
    pub view_bg: Rgba,
    pub headerbar_bg: Rgba,
    pub accent_bg: Rgba,
    pub accent_fg: Rgba,
    /// Acento apto para texto e iconos sobre el fondo de la ventana.
    pub accent: Rgba,
    pub border: Rgba,
    pub error: Rgba,
    pub warning: Rgba,
    pub success: Rgba,
    pub font_family: Option<String>,
    pub font_size_pt: Option<f64>,
    pub icon_theme: Option<String>,
}

// ---------------------------------------------------------------------------
// Lectura de ajustes del escritorio
// ---------------------------------------------------------------------------

#[derive(Default, Debug)]
struct DesktopPrefs {
    theme: Option<String>,
    icon_theme: Option<String>,
    font: Option<String>,
    prefer_dark: Option<bool>,
    accent: Option<Rgba>,
}

fn desktop() -> String {
    std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .to_lowercase()
}

fn non_empty(s: String) -> Option<String> {
    let s = s.trim().to_string();
    (!s.is_empty()).then_some(s)
}

fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(cmd)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).to_string())
        .and_then(non_empty)
}

fn gsettings(schema: &str, key: &str) -> Option<String> {
    let v = run("gsettings", &["get", schema, key])?;
    non_empty(v.trim().trim_matches('\'').to_string())
}

fn xfconf(prop: &str) -> Option<String> {
    run("xfconf-query", &["-c", "xsettings", "-p", prop])
}

fn settings_ini(key: &str) -> Option<String> {
    for v in ["gtk-4.0", "gtk-3.0"] {
        let Ok(text) = std::fs::read_to_string(config_home().join(v).join("settings.ini")) else {
            continue;
        };
        for line in text.lines() {
            if let Some((k, val)) = line.split_once('=') {
                if k.trim() == key {
                    return non_empty(val.trim().trim_matches('"').to_string());
                }
            }
        }
    }
    None
}

fn read_prefs() -> DesktopPrefs {
    let de = desktop();
    let mut p = DesktopPrefs::default();
    let gnome = "org.gnome.desktop.interface";

    if de.contains("xfce") {
        p.theme = xfconf("/Net/ThemeName");
        p.icon_theme = xfconf("/Net/IconThemeName");
        p.font = xfconf("/Gtk/FontName");
    } else if de.contains("cinnamon") {
        let s = "org.cinnamon.desktop.interface";
        p.theme = gsettings(s, "gtk-theme");
        p.icon_theme = gsettings(s, "icon-theme");
        p.font = gsettings(s, "font-name");
    } else if de.contains("mate") {
        let s = "org.mate.interface";
        p.theme = gsettings(s, "gtk-theme");
        p.icon_theme = gsettings(s, "icon-theme");
        p.font = gsettings(s, "font-name");
    } else if de.contains("kde") || de.contains("lxqt") {
        p.theme = settings_ini("gtk-theme-name");
        p.icon_theme = settings_ini("gtk-icon-theme-name");
        p.font = settings_ini("gtk-font-name");
    }
    p.theme = p
        .theme
        .or_else(|| gsettings(gnome, "gtk-theme"))
        .or_else(|| settings_ini("gtk-theme-name"));
    p.icon_theme = p
        .icon_theme
        .or_else(|| gsettings(gnome, "icon-theme"))
        .or_else(|| settings_ini("gtk-icon-theme-name"));
    p.font = p
        .font
        .or_else(|| gsettings(gnome, "font-name"))
        .or_else(|| settings_ini("gtk-font-name"));

    let portal = portal::Settings::connect();
    p.prefer_dark = portal
        .as_ref()
        .and_then(|s| s.color_scheme())
        .and_then(|c| match c {
            1 => Some(true),
            2 => Some(false),
            _ => None,
        })
        .or_else(|| {
            gsettings(gnome, "color-scheme")
                .map(|v| v == "prefer-dark")
                .filter(|d| *d)
        })
        .or_else(|| {
            settings_ini("gtk-application-prefer-dark-theme").map(|v| v == "1" || v == "true")
        });
    p.accent = portal
        .as_ref()
        .and_then(|s| s.accent_color())
        .map(|(r, g, b)| Rgba { r, g, b, a: 1.0 })
        .or_else(|| gsettings(gnome, "accent-color").and_then(|n| adwaita_accent(&n)));
    p
}

fn adwaita_accent(name: &str) -> Option<Rgba> {
    Some(match name {
        "blue" => Rgba::rgb(0x35, 0x84, 0xe4),
        "teal" => Rgba::rgb(0x21, 0x90, 0xa4),
        "green" => Rgba::rgb(0x3a, 0x94, 0x4a),
        "yellow" => Rgba::rgb(0xc8, 0x88, 0x00),
        "orange" => Rgba::rgb(0xed, 0x5b, 0x00),
        "red" => Rgba::rgb(0xe6, 0x2d, 0x42),
        "pink" => Rgba::rgb(0xd5, 0x61, 0x99),
        "purple" => Rgba::rgb(0x91, 0x41, 0xac),
        "slate" => Rgba::rgb(0x6f, 0x83, 0x96),
        _ => return None,
    })
}

/// "Inter Semi-Bold 10" -> ("Inter", 10.0)
pub fn parse_font(desc: &str) -> (Option<String>, Option<f64>) {
    let mut words: Vec<&str> = desc.split_whitespace().collect();
    let size = words
        .last()
        .and_then(|w| w.trim_end_matches("px").parse::<f64>().ok());
    if size.is_some() {
        words.pop();
    }
    const STYLE: &[&str] = &[
        "bold",
        "italic",
        "oblique",
        "light",
        "medium",
        "regular",
        "thin",
        "book",
        "heavy",
        "black",
        "semi-bold",
        "semibold",
        "demi-bold",
        "extra-bold",
        "ultra-bold",
        "extra-light",
        "ultra-light",
        "condensed",
        "normal",
        "semi-light",
    ];
    while words
        .last()
        .is_some_and(|w| STYLE.contains(&w.to_lowercase().as_str()))
    {
        words.pop();
    }
    let family = words.join(" ");
    let family = family.split(',').next().unwrap_or("").trim().to_string();
    (
        (!family.is_empty()).then_some(family),
        size.filter(|s| *s > 3.0 && *s < 72.0),
    )
}

// ---------------------------------------------------------------------------
// CSS del tema
// ---------------------------------------------------------------------------

fn data_dirs() -> Vec<PathBuf> {
    let mut v = vec![data_home()];
    let sys = std::env::var("XDG_DATA_DIRS").unwrap_or_default();
    let sys = if sys.is_empty() {
        "/usr/local/share:/usr/share".to_string()
    } else {
        sys
    };
    v.extend(sys.split(':').filter(|s| !s.is_empty()).map(PathBuf::from));
    v
}

fn theme_css(name: &str, dark: bool) -> Option<PathBuf> {
    let home = home();
    let mut bases: Vec<PathBuf> = vec![data_dirs()[0].join("themes"), home.join(".themes")];
    bases.extend(data_dirs().into_iter().skip(1).map(|d| d.join("themes")));
    for base in bases {
        let dir = base.join(name);
        for sub in ["gtk-3.0", "gtk-4.0"] {
            let d = dir.join(sub);
            if dark && d.join("gtk-dark.css").is_file() {
                return Some(d.join("gtk-dark.css"));
            }
            if d.join("gtk.css").is_file() {
                return Some(d.join("gtk.css"));
            }
        }
    }
    None
}

fn strip_comments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("/*") {
        out.push_str(&rest[..i]);
        match rest[i + 2..].find("*/") {
            Some(j) => rest = &rest[i + 2 + j + 2..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

fn collect_defines(
    path: &Path,
    depth: u32,
    defs: &mut HashMap<String, String>,
    seen: &mut HashSet<PathBuf>,
) {
    if depth > 6 || !seen.insert(path.to_path_buf()) {
        return;
    }
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    let text = strip_comments(&text);
    let dir = path.parent().unwrap_or(Path::new("/"));
    for stmt in text.split(';') {
        let stmt = stmt.trim();
        // El bloque puede venir precedido de reglas anteriores en la misma "frase".
        let stmt = match stmt.rfind('}') {
            Some(i) => stmt[i + 1..].trim(),
            None => stmt,
        };
        if let Some(rest) = stmt.strip_prefix("@define-color") {
            let rest = rest.trim();
            if let Some((name, value)) = rest.split_once(char::is_whitespace) {
                defs.insert(name.trim().to_string(), value.trim().to_string());
            }
        } else if let Some(rest) = stmt.strip_prefix("@import") {
            let rest = rest.trim();
            let inner = rest
                .strip_prefix("url(")
                .and_then(|r| r.strip_suffix(')'))
                .unwrap_or(rest);
            let file = inner.trim().trim_matches(|c| c == '"' || c == '\'');
            if file.starts_with("resource:") {
                continue;
            }
            let file = file.strip_prefix("file://").unwrap_or(file);
            let p = if Path::new(file).is_absolute() {
                PathBuf::from(file)
            } else {
                dir.join(file)
            };
            collect_defines(&p, depth + 1, defs, seen);
        }
    }
}

struct ColorParser<'a> {
    defs: &'a HashMap<String, String>,
    resolving: HashSet<String>,
}

impl<'a> ColorParser<'a> {
    fn named(&mut self, name: &str) -> Option<Rgba> {
        if !self.resolving.insert(name.to_string()) {
            return None;
        }
        let r = self.defs.get(name).and_then(|v| self.parse(v));
        self.resolving.remove(name);
        r
    }

    fn parse(&mut self, s: &str) -> Option<Rgba> {
        let s = s.trim();
        if let Some(n) = s.strip_prefix('@') {
            return self.named(n.trim());
        }
        if let Some(h) = s.strip_prefix('#') {
            return parse_hex(h);
        }
        let (fname, args) = match s.find('(') {
            Some(i) if s.ends_with(')') => (s[..i].trim().to_lowercase(), &s[i + 1..s.len() - 1]),
            _ => return named_color(&s.to_lowercase()),
        };
        let args = split_args(args);
        let num = |x: &str| -> Option<f64> {
            let x = x.trim();
            if let Some(p) = x.strip_suffix('%') {
                p.trim().parse::<f64>().ok().map(|v| v / 100.0)
            } else {
                x.parse::<f64>().ok()
            }
        };
        let channel = |x: &str| -> Option<f64> {
            let x = x.trim();
            if let Some(p) = x.strip_suffix('%') {
                p.trim().parse::<f64>().ok().map(|v| v / 100.0)
            } else {
                x.parse::<f64>().ok().map(|v| v / 255.0)
            }
        };
        match (fname.as_str(), args.len()) {
            ("rgb", 3) => Some(Rgba {
                r: channel(&args[0])?,
                g: channel(&args[1])?,
                b: channel(&args[2])?,
                a: 1.0,
            }),
            ("rgba", 4) => Some(Rgba {
                r: channel(&args[0])?,
                g: channel(&args[1])?,
                b: channel(&args[2])?,
                a: num(&args[3])?,
            }),
            ("shade", 2) => Some(self.parse(&args[0])?.shade(num(&args[1])?)),
            ("lighter", 1) => Some(self.parse(&args[0])?.shade(1.3)),
            ("darker", 1) => Some(self.parse(&args[0])?.shade(0.7)),
            ("alpha", 2) => {
                let c = self.parse(&args[0])?;
                Some(c.with_alpha((c.a * num(&args[1])?).clamp(0.0, 1.0)))
            }
            ("mix", 3) => {
                let a = self.parse(&args[0])?;
                let b = self.parse(&args[1])?;
                Some(a.mix(b, num(&args[2])?.clamp(0.0, 1.0)))
            }
            _ => None,
        }
    }
}

fn split_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0;
    let mut cur = String::new();
    for c in s.chars() {
        match c {
            '(' => {
                depth += 1;
                cur.push(c)
            }
            ')' => {
                depth -= 1;
                cur.push(c)
            }
            ',' if depth == 0 => out.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

fn parse_hex(h: &str) -> Option<Rgba> {
    let h = h.trim();
    let d = |s: &str| u8::from_str_radix(s, 16).ok();
    let (r, g, b, a) = match h.len() {
        3 | 4 => {
            let c: Vec<u8> = h
                .chars()
                .map(|c| d(&format!("{c}{c}")))
                .collect::<Option<_>>()?;
            (c[0], c[1], c[2], c.get(3).copied().unwrap_or(255))
        }
        6 => (d(&h[0..2])?, d(&h[2..4])?, d(&h[4..6])?, 255),
        8 => (d(&h[0..2])?, d(&h[2..4])?, d(&h[4..6])?, d(&h[6..8])?),
        _ => return None,
    };
    Some(Rgba::rgb(r, g, b).with_alpha(a as f64 / 255.0))
}

fn named_color(n: &str) -> Option<Rgba> {
    Some(match n {
        "white" => Rgba::rgb(255, 255, 255),
        "black" => Rgba::rgb(0, 0, 0),
        "transparent" => Rgba::rgb(0, 0, 0).with_alpha(0.0),
        "red" => Rgba::rgb(255, 0, 0),
        "green" => Rgba::rgb(0, 128, 0),
        "blue" => Rgba::rgb(0, 0, 255),
        "gray" | "grey" => Rgba::rgb(128, 128, 128),
        "silver" => Rgba::rgb(192, 192, 192),
        "orange" => Rgba::rgb(255, 165, 0),
        "yellow" => Rgba::rgb(255, 255, 0),
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Construcción de la paleta
// ---------------------------------------------------------------------------

fn adwaita(dark: bool, accent: Option<Rgba>) -> ThemeData {
    let accent_bg = accent.unwrap_or(Rgba::rgb(0x35, 0x84, 0xe4));
    let (wbg, wfg, vbg, hbg) = if dark {
        (
            Rgba::rgb(0x22, 0x22, 0x26),
            Rgba::rgb(255, 255, 255),
            Rgba::rgb(0x1d, 0x1d, 0x20),
            Rgba::rgb(0x2e, 0x2e, 0x32),
        )
    } else {
        (
            Rgba::rgb(0xfa, 0xfa, 0xfb),
            Rgba::rgb(0x32, 0x32, 0x37),
            Rgba::rgb(255, 255, 255),
            Rgba::rgb(255, 255, 255),
        )
    };
    ThemeData {
        theme_name: "Adwaita".into(),
        dark,
        window_bg: wbg,
        window_fg: wfg,
        view_bg: vbg,
        headerbar_bg: hbg,
        accent_bg,
        accent_fg: Rgba::rgb(255, 255, 255),
        accent: readable_accent(accent_bg, wbg),
        border: if dark {
            Rgba::rgb(255, 255, 255).with_alpha(0.15)
        } else {
            Rgba::rgb(0, 0, 6).with_alpha(0.15)
        },
        error: if dark {
            Rgba::rgb(0xff, 0x93, 0x8c)
        } else {
            Rgba::rgb(0xc3, 0x00, 0x00)
        },
        warning: if dark {
            Rgba::rgb(0xff, 0xc2, 0x52)
        } else {
            Rgba::rgb(0x90, 0x5c, 0x00)
        },
        success: if dark {
            Rgba::rgb(0x78, 0xe9, 0xab)
        } else {
            Rgba::rgb(0x00, 0x7c, 0x3d)
        },
        font_family: None,
        font_size_pt: None,
        icon_theme: None,
    }
}

/// Ajusta el acento hasta que tenga contraste suficiente para texto.
fn readable_accent(accent: Rgba, bg: Rgba) -> Rgba {
    let mut c = accent;
    let dark_bg = bg.luminance() < 0.5;
    for _ in 0..12 {
        if c.contrast(&bg) >= 3.2 {
            break;
        }
        c = if dark_bg {
            c.mix(Rgba::rgb(255, 255, 255), 0.15)
        } else {
            c.mix(Rgba::rgb(0, 0, 0), 0.15)
        };
    }
    c
}

pub fn load() -> ThemeData {
    let prefs = read_prefs();
    let env_theme = std::env::var("GTK_THEME").ok().and_then(non_empty);
    let (theme_name, forced_dark) = match &env_theme {
        Some(t) => {
            let (n, variant) = t.split_once(':').unwrap_or((t.as_str(), ""));
            (
                n.to_string(),
                variant.eq_ignore_ascii_case("dark").then_some(true),
            )
        }
        None => (
            prefs.theme.clone().unwrap_or_else(|| "Adwaita".into()),
            None,
        ),
    };
    let name_dark = theme_name.to_lowercase().contains("dark");
    let want_dark = forced_dark.or(prefs.prefer_dark).unwrap_or(name_dark);

    let builtin = matches!(
        theme_name.as_str(),
        "Adwaita" | "Adwaita-dark" | "Default" | "HighContrast"
    );
    let css = if builtin {
        None
    } else {
        theme_css(&theme_name, want_dark)
    };

    let mut data = match css {
        Some(path) => {
            let mut defs = HashMap::new();
            collect_defines(&path, 0, &mut defs, &mut HashSet::new());
            from_defines(&theme_name, &defs, want_dark, prefs.accent)
        }
        None => None,
    }
    .unwrap_or_else(|| {
        let dark = want_dark || theme_name == "Adwaita-dark";
        let mut d = adwaita(dark, prefs.accent);
        d.theme_name = theme_name.clone();
        d
    });

    if let Some(font) = &prefs.font {
        let (fam, size) = parse_font(font);
        data.font_family = fam;
        data.font_size_pt = size;
    }
    data.icon_theme = prefs.icon_theme;
    data
}

fn from_defines(
    name: &str,
    defs: &HashMap<String, String>,
    want_dark: bool,
    sys_accent: Option<Rgba>,
) -> Option<ThemeData> {
    let mut p = ColorParser {
        defs,
        resolving: HashSet::new(),
    };
    let mut look = |names: &[&str]| names.iter().find_map(|n| p.named(n));

    let window_bg = look(&["window_bg_color", "theme_bg_color", "bg_color"])?;
    let window_fg = look(&["window_fg_color", "theme_fg_color", "fg_color"])?;
    let window_bg = window_bg.over(if want_dark {
        Rgba::rgb(0, 0, 0)
    } else {
        Rgba::rgb(255, 255, 255)
    });
    let dark = window_bg.luminance() < 0.4;
    let base = adwaita(dark, sys_accent);

    let view_bg = look(&["view_bg_color", "theme_base_color", "base_color"])
        .unwrap_or(window_bg)
        .over(window_bg);
    let accent_bg = look(&[
        "accent_bg_color",
        "theme_selected_bg_color",
        "selected_bg_color",
    ])
    .map(|c| c.over(window_bg))
    .unwrap_or(base.accent_bg);
    let accent_fg = look(&[
        "accent_fg_color",
        "theme_selected_fg_color",
        "selected_fg_color",
    ])
    .unwrap_or(base.accent_fg);
    let accent = look(&["accent_color"]).unwrap_or(accent_bg);
    let headerbar_bg = look(&["headerbar_bg_color"])
        .map(|c| c.over(window_bg))
        .unwrap_or_else(|| window_bg.shade(if dark { 1.12 } else { 0.97 }));
    let border = look(&["borders", "border_color", "unfocused_borders"]).unwrap_or(base.border);
    let error = look(&["error_color", "error_fg_color", "destructive_color"]).unwrap_or(base.error);
    let warning = look(&["warning_color", "warning_fg_color"]).unwrap_or(base.warning);
    let success = look(&["success_color", "success_fg_color"]).unwrap_or(base.success);

    Some(ThemeData {
        theme_name: name.to_string(),
        dark,
        window_bg,
        window_fg,
        view_bg,
        headerbar_bg,
        accent_bg,
        accent_fg,
        accent: readable_accent(accent, window_bg),
        border,
        error,
        warning,
        success,
        font_family: None,
        font_size_pt: None,
        icon_theme: None,
    })
}

// ---------------------------------------------------------------------------
// Tema de iconos
// ---------------------------------------------------------------------------

fn icon_theme_dirs(theme: &str) -> Vec<PathBuf> {
    let home = home();
    let mut bases = vec![data_dirs()[0].join("icons"), home.join(".icons")];
    bases.extend(data_dirs().into_iter().skip(1).map(|d| d.join("icons")));
    bases
        .into_iter()
        .map(|b| b.join(theme))
        .filter(|d| d.is_dir())
        .collect()
}

fn inherits(theme: &str) -> Vec<String> {
    for dir in icon_theme_dirs(theme) {
        if let Ok(text) = std::fs::read_to_string(dir.join("index.theme")) {
            for line in text.lines() {
                if let Some(v) = line.strip_prefix("Inherits=") {
                    return v
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                }
            }
        }
    }
    Vec::new()
}

fn walk(
    dir: &Path,
    depth: u32,
    wanted: &HashSet<String>,
    found: &mut HashMap<String, (i32, PathBuf)>,
) {
    if depth > 4 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if let Some(stem) = name.strip_suffix(".svg") {
            if wanted.contains(stem) {
                let p = path.to_string_lossy();
                let score = if p.contains("symbolic") {
                    3
                } else if p.contains("scalable") {
                    2
                } else if p.contains("/16") {
                    1
                } else {
                    0
                };
                let better = found.get(stem).is_none_or(|(s, _)| score > *s);
                if better && path.is_file() {
                    found.insert(stem.to_string(), (score, path));
                }
            }
        } else if !name.contains('.')
            && entry
                .file_type()
                .map(|t| t.is_dir() || t.is_symlink())
                .unwrap_or(false)
            && path.is_dir()
        {
            walk(&path, depth + 1, wanted, found);
        }
    }
}

/// Busca en el tema de iconos (y los que hereda) las variantes simbólicas.
/// `names` son nombres sin el sufijo `-symbolic`.
pub fn find_icons(theme: Option<&str>, names: &[&str]) -> HashMap<String, PathBuf> {
    let mut chain: Vec<String> = Vec::new();
    let mut queue: Vec<String> = theme.map(|t| vec![t.to_string()]).unwrap_or_default();
    while let Some(t) = queue.pop() {
        if chain.contains(&t) || chain.len() > 6 {
            continue;
        }
        let parents = inherits(&t);
        chain.push(t);
        queue.extend(parents.into_iter().rev());
    }
    let mut result = HashMap::new();
    let mut pending: HashSet<String> = names.iter().map(|n| format!("{n}-symbolic")).collect();
    for t in chain.iter().filter(|t| t.as_str() != "hicolor") {
        if pending.is_empty() {
            break;
        }
        let mut found = HashMap::new();
        for dir in icon_theme_dirs(t) {
            walk(&dir, 0, &pending, &mut found);
        }
        for (stem, (_, path)) in found {
            pending.remove(&stem);
            result.insert(stem.trim_end_matches("-symbolic").to_string(), path);
        }
    }
    result
}

// ---------------------------------------------------------------------------
// Vigilancia de cambios
// ---------------------------------------------------------------------------

fn spawn_monitor(cmd: &str, args: &[&str], on_change: std::sync::Arc<dyn Fn() + Send + Sync>) {
    let mut c = Command::new(cmd);
    c.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    unsafe {
        c.pre_exec(|| {
            // Sólo Linux tiene `prctl`; en macOS el hijo vive por su cuenta.
            #[cfg(target_os = "linux")]
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    let Ok(mut child) = c.spawn() else { return };
    let Some(out) = child.stdout.take() else {
        return;
    };
    std::thread::spawn(move || {
        for _ in BufReader::new(out).lines().map_while(Result::ok) {
            on_change();
        }
        let _ = child.wait();
    });
}

/// Llama a `on_change` (desde otros hilos) cuando cambia algo del tema.
pub fn watch(on_change: impl Fn() + Send + Sync + 'static) {
    let cb: std::sync::Arc<dyn Fn() + Send + Sync> = std::sync::Arc::new(on_change);
    let c = cb.clone();
    portal::watch_settings(move || c());
    let de = desktop();
    if de.contains("xfce") {
        spawn_monitor("xfconf-query", &["-c", "xsettings", "-m"], cb.clone());
    }
    let schema = if de.contains("cinnamon") {
        "org.cinnamon.desktop.interface"
    } else if de.contains("mate") {
        "org.mate.interface"
    } else {
        "org.gnome.desktop.interface"
    };
    if crate::ytdlp::find_in_path("gsettings").is_some() && !de.contains("xfce") {
        spawn_monitor("gsettings", &["monitor", schema], cb);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fonts() {
        assert_eq!(parse_font("Inter 10"), (Some("Inter".into()), Some(10.0)));
        assert_eq!(
            parse_font("Cantarell Bold 11.5"),
            (Some("Cantarell".into()), Some(11.5))
        );
        assert_eq!(parse_font("Noto Sans"), (Some("Noto Sans".into()), None));
    }

    #[test]
    fn colors() {
        let mut defs = HashMap::new();
        defs.insert("bg".to_string(), "#1A1E21".to_string());
        defs.insert("wm".to_string(), "shade(@bg, 1.2)".to_string());
        defs.insert("b".to_string(), "rgba(12, 14, 21, 0.8)".to_string());
        defs.insert("s".to_string(), "alpha(black, 0.35)".to_string());
        defs.insert("m".to_string(), "mix(@bg, white, 0.5)".to_string());
        let mut p = ColorParser {
            defs: &defs,
            resolving: HashSet::new(),
        };
        assert_eq!(p.named("bg"), Some(Rgba::rgb(0x1a, 0x1e, 0x21)));
        assert!(p.named("wm").unwrap().luminance() > p.named("bg").unwrap().luminance());
        assert!((p.named("b").unwrap().a - 0.8).abs() < 1e-9);
        assert!((p.named("s").unwrap().a - 0.35).abs() < 1e-9);
        assert!(p.named("m").unwrap().r > 0.5);
    }
}
