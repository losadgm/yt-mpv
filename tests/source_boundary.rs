//! Barandilla del límite: cuántas veces la interfaz llama DIRECTAMENTE al
//! módulo de la fuente antigua.
//!
//! Al prohibir la subida, la lista de llamadas sólo puede menguar. Cada paso
//! que se lleve un tramo baja su número. El último paso del plan (sellado)
//! borra este fichero y lo sustituye por la regla «sólo el módulo de fuentes
//! nombra a la antigua».

use std::fs;
use std::path::Path;

/// Llamadas directas permitidas HOY, por fichero. Congeladas: bajar, nunca subir.
const LIMITE: &[(&str, usize)] = &[
    ("src/account.rs", 3),
    ("src/library.rs", 1),
    ("src/main.rs", 1),
    ("src/nav.rs", 4),
    ("src/preview.rs", 3),
    ("src/sidebar.rs", 1),
    ("src/source_rt.rs", 3),
    ("src/thumbs.rs", 1),
];

fn contar(ruta: &str) -> usize {
    let texto = fs::read_to_string(Path::new(ruta)).expect("falta el fichero");
    texto.matches("youtube::").count()
}

#[test]
fn la_pantalla_no_llama_mas_de_lo_congelado() {
    let mut sobran = Vec::new();
    for (ruta, tope) in LIMITE {
        let hay = contar(ruta);
        if hay > *tope {
            sobran.push(format!("{ruta}: {hay} > {tope}"));
        }
    }
    assert!(sobran.is_empty(), "llamadas de más: {sobran:?}");
}

/// Ficheros de interfaz: no deben nombrar la fuente concreta.
const INTERFAZ: &[&str] = &[
    "src/nav.rs",
    "src/main.rs",
    "src/sidebar.rs",
    "src/library.rs",
    "src/preview.rs",
    "src/thumbs.rs",
];

/// Tope de `SourceId::default()` por fichero de interfaz (la fuente cableada
/// por omisión también es una atadura; se congela igual).
const OMISION: &[(&str, usize)] = &[("src/nav.rs", 1), ("src/main.rs", 5), ("src/sidebar.rs", 1)];

#[test]
fn la_omision_de_fuente_no_crece() {
    for (ruta, tope) in OMISION {
        let texto = fs::read_to_string(Path::new(ruta)).expect("falta el fichero");
        let n = texto.matches("SourceId::default()").count();
        assert!(n <= *tope, "{ruta}: {n} > {tope} omisiones");
    }
}

#[test]
fn la_interfaz_no_nombra_la_fuente_concreta() {
    // `SourceId::default()` sí; `SourceId::V1` en un fichero de interfaz es la
    // misma atadura que la llamada directa, pero con el contador limpio.
    let mut culpables = Vec::new();
    for ruta in INTERFAZ {
        let texto = fs::read_to_string(Path::new(ruta)).expect("falta el fichero");
        let n = texto.matches("SourceId::V1").count();
        if n > 0 {
            culpables.push(format!("{ruta}: {n}"));
        }
    }
    assert!(culpables.is_empty(), "nombran la fuente: {culpables:?}");
}

#[test]
fn la_lista_cubre_todos_los_ficheros_que_llaman() {
    // Si aparece un fichero nuevo llamando a la fuente antigua, la barandilla
    // no lo ve: esto lo delata.
    let mut sin_tope = Vec::new();
    for entrada in fs::read_dir("src").unwrap() {
        let p = entrada.unwrap().path();
        if p.extension().is_some_and(|e| e == "rs") {
            let nombre = p.to_string_lossy().to_string();
            if contar(&nombre) > 0 && !LIMITE.iter().any(|(r, _)| *r == nombre) {
                sin_tope.push(nombre);
            }
        }
    }
    assert!(sin_tope.is_empty(), "ficheros sin tope: {sin_tope:?}");
}
