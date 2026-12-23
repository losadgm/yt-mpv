# Roadmap Media Center — firmado por Oblivious (Independent Review Node, ronda 3)

## Máximas del proyecto (owner, 2026-12-23 — load-bearing)

- **Ligero**: sin regresión medible de RAM/CPU/arranque en el núcleo; nada siempre-activo.
- **Presupuesto RAM**: ronda los 200-400 MB en uso normal (no 1 GB). Escala de referencia para toda decisión.
- **Modular**: componentes opcionales; quien solo quiera la app actual no carga nada extra.
- **Lo que funciona, funciona bien**: la app puede evolucionar (incluso su core), pero sin degeneración; sin regresiones de recursos.
- **Sin amalgama**: diseño cohesionado, no apps pegadas.

**Decisión estratégica (consultada y firmada): EVOLUCIÓN EN SITIO**, no fork:
- Artefacto por defecto «lean» (features off) + `full` opcional; solo dos configuraciones soportadas.
- Puertas (gate en CI): tamaño, libs enlazadas, deps y tiempos/PSS contra baseline S1 (>2% o ruido ⇒ falla).
- `SourceEntry` lazy en el registry (metadata+ctor, cero I/O antes del primer frame); sin plugins dinámicos.
- Regla de admisión de componentes: es adaptador u opener externo, no añade nada a lean, y se borra quitando un crate + una línea.
- El adaptador-fixture entra JUNTO al trait (no en S10); split del core obligatorio antes de cualquier componente con vista propia.
- Tripwires de bifurcación (fork): otro toolkit/player/runtime; <20% de fixes tocando core compartido; 2 cambios de API core sin beneficio para la fuente primaria; formato sin migración lossless; segundo mantenedor. Paso a frontend (b) fino: componente con vista top-level; `cfg` fuera del composition root; lean incumple presupuesto sin poder gated.

Fecha: 2026-12-23 · Fuente: /tmp/obtickets/t_r3.clean.txt (auditoría r1, evidencia r2, roadmap r3); decisión estratégica: t_fork.clean.txt (oblivious-deep).

## Veredictos finales (PARTE A)

- **A1** Propiedad Rc<Mpv>/RenderContext correcta; falta teardown ordenado de la superficie GL (riesgo si sobrevive al app sin contexto GL). Fix: soltar la superficie en RenderingTeardown + limpiar celda de estado antes de soltar app; fallback `mem::forget(RenderContext)`.
- **A2** En main.rs:1492 el préstamo `tools.borrow()` dura hasta el fin del bloque `if let`; si `start_playback` entra en `borrow_mut` → panic (con panic=abort, muerte). Fix: vincular a un `let` primero.
- **A3** El Mode SÍ se persiste en `launch_download` (main:1823) incluso si el spawn falla → no hay bucle Fast→Js por esa causa. Añadir guard `tried` en S8. Defecto adyacente: launch diferido de Account (1791) ignora cancelación durante la ventana.
- **A4** `note_error` es detector de reto ("not a bot"), 3 call sites, aguja en inglés crudo; pero errores localizados TAMBIÉN llegan a `next_mode` (1259) y una etiqueta localizada se cachea global (1574→1220).
- **A5** Huérfanos posibles: hijo directo cubierto vía hilo que muere; nietos no. Fix: grupo de procesos + PR_SET_PDEATHSIG(SIGINT) desde hilo longevo + barrido de grupos al salir/panico.
- **A6** 19 globales; 6 deben ser por-fuente: CLIENT, TURN, FOUND (youtube.rs), BOT_CHECK, NEW_VISIT, WORKER (ytdlp.rs). REAPER global pero debe iterar workers.

## Roadmap (PARTE B) — mantener app compilando tras CADA paso

| Paso | Contenido | ¿Puerta 2º fuente? | LOC ±50% |
|---|---|---|---|
| S0 | Fixes seguridad (teardown GL, préstamo A2, cancelación pre-launch Account) | No | 40 |
| S1 | `proc.rs`: contención de procesos (grupo + PDEATHSIG + barrido) | Vía S6 | 170 |
| S2 | `ids.rs` hoja: `SourceId` + `ContentId` (serde retrocompatible) + romper ciclo nav↔fetch | Sí | 180 |
| S3 | `fail.rs`: enum `Fail` tipado en fronteras; `classify()` único punto de match de texto | Sí | 380 |
| S4 | `ContentId` en stores persistidos (progress/seen/history/thumbs) | Sí | 200 |
| S5 | `source_rt.rs`+`creds.rs`: runtime y credenciales por-fuente | Sí | 280 |
| S6 | Trait `SourceAdapter` + `Registry` (+Attempt, Caps, PageReq…) | Sí | 550 |
| S7 | Config por-fuente (`sources: BTreeMap<String,SourceCfg>`) | Sí | 160 |
| S8 | `DownloadService` extraído (independiente, tras S6) | No | 420 |
| S9 | Split del core (Core+Effect; independiente, tras S6) | No | 650 |
| S10 | HITO: segunda fuente (fixture + contrato + real) | Hito | — |

Camino crítico: S1→S2→S3→S4→S5→S6→S7→S10. S0/S8/S9 independientes.

Reservado para fases posteriores: capa library + openers externos (emuladores, lectores).

## Criterios de aceptación del hito (S10)

- El mismo id crudo en dos fuentes no colisiona en seen/historial/progreso/thumbs.
- Un reto o logout en una fuente no afecta a la otra.
- Acciones no soportadas ocultas vía `Caps`.

## Tras cada paso

`cargo check` + `cargo test` + `cargo clippy` + prueba manual (abrir ítem, resumir, descargar, cancelar, salir durante reproducción).

Cada paso: un commit serie; rollback = revertir la serie. Cambios revisados/firmados por Oblivious antes de fusionar.
