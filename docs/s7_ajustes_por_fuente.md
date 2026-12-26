# Ajustes por fuente

Pasos S7-5. La pestaña permite fijar, para la fuente abierta, cinco ajustes que
antes sólo existían globales: antibloqueo, modo de dibujo, preferencia por
H.264, incrustar subtítulos al descargar y altura máxima.

## Cómo se guarda

Cada campo es un `Option` en el registro de la fuente (`sources.guardados`).
Sin valor propio, el campo está en `None` y **se hereda** del ajuste general;
con valor, manda. La primera opción de cada desplegable es siempre la de
heredar, y elegirla borra el campo del registro en vez de copiar el valor
general.

La entrada de la fuente nace vacía (`get_mut` inserta `SourceCfg::default`).
Antes nacía con todos los valores por omisión, de forma que tocar un solo campo
volvía propios los demás y el ajuste general dejaba de servir para nada.

Al cargar la configuración se descartan los campos que ya dicen lo mismo que el
ajuste general (`Sources::normalizar`), para que una migración vieja —o un
valor copiado a mano— no deje la fuente atada sin motivo.

Esa limpieza se hace **una sola vez** y queda anotada en el fichero
(`herencia_normalizada`). Al hacerla en cada arranque se perdía lo que uno
hubiera fijado justo al valor del general: se soltaba, el general cambiaba y el
valor ya no volvía. Un fichero nuevo puede no traer `sources` por no tener nada
fijado, así que la migración de campos planos también mira esa marca: si no,
volvería a copiar el ajuste general en la fuente.

## Qué se aplica y cuándo

- El **modo de dibujo** se aplica en caliente: `aplicar_fuente` llama a
  `apply_performance` con el valor ya resuelto.
- **H.264 y altura máxima** entran por las propiedades de la aplicación, que es
  de donde leen la reproducción y la descarga. El interruptor del panel sigue
  siendo el ajuste general: lo que la fuente fija va a `h264-efectivo`, que es
  lo que lee la descarga, para que aplicar una fuente no cambie el general.
  La altura entra al componer la lista de calidades del vídeo siguiente.
- El **antibloqueo** lo resuelve `State::antibot` y viaja en las herramientas
  de cada llamada (`tools_de_fuente`): apagado en la fuente, la descarga va sin
  los ficheros del navegador aunque el ajuste general los tenga.
- **Incrustar subtítulos** se lee al preparar la descarga.

Un valor que no está en la lista (una altura puesta a mano) se añade como
opción extra, en vez de perderse.

## Comprobaciones

- `pruebas_fuente` (config): hereda lo no fijado; el crudo no rellena; olvidar
  quita un solo campo; un valor mal tipado no rompe el que había; la sección
  aguanta el viaje a disco; normalizar suelta lo igual al general.
- `pruebas_ajustes` (main): las opciones van y vuelven; lo que no está en la
  lista se marca; cada ajuste tiene su campo de verdad.
- De punta a punta, en `:99` con Xvfb: elegir «Heredado» en H.264 borra el
  campo del registro y la pantalla pasa a «Heredado: no»; elegir «Sí» guarda
  `true` con el general en `false` y enciende el interruptor «Priorizar H.264»
  del panel; elegir 1440p guarda `1440` con el general en `1080`.
  Capturas: `/tmp/g1.png` (sección abierta), `/tmp/g2.png` (desplazada hasta
  la última fila), `/tmp/g4.png` (lista de alturas).
- Suite completa: 159 pruebas, 0 fallos. `fmt` y `clippy -D warnings` limpios.

## Disposición

La sección va plegada y al final de los ajustes que ya había. Sus filas viven
en un `ScrollView` de 210 px como mucho: abierta, el menú no crece más allá de
la ventana y la última fila se alcanza desplazando dentro de la sección.

## Abierto

- Cambiar el ajuste general no toca a una fuente que lo tenga fijado: es lo que
  se quiere, pero el interruptor general puede parecer que «no hace nada». Lo
  dice la línea de estado de cada fila.
- La calidad elegida en la descarga sigue escribiéndose en el ajuste general,
  también cuando la fuente tiene una altura fijada.
- Sólo hay una fuente abierta; `cambiar_fuente` ya deja el repintado hecho para
  cuando haya más.
