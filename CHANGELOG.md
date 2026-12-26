# Novedades

## 0.3.14

- Un ajuste fijado en una fuente que coincida con el general ya no se pierde al
  reiniciar: la limpieza de la herencia se hace una sola vez y queda anotada.
- Aplicar los ajustes de una fuente ya no mueve el interruptor «Priorizar H.264» del
  panel, que sigue siendo el general; la descarga usa el valor de la fuente.
- Elegir la misma opción no reescribe el fichero, y un ajuste que no se pueda guardar
  se avisa en pantalla en vez de quedarse en silencio.
- El registro de una fuente desaparece cuando se le quita el último ajuste.
- Los ajustes de la fuente caben en la ventana: sus filas se desplazan dentro de la
  sección en vez de estirar el menú.
- «Sin cuenta propia» se conserva como valor en la fuente.

## 0.3.13

- Ajustes por fuente: en el menú de ajustes, lo que se fija para una fuente manda
  sobre el ajuste general y lo que no, se hereda y sigue al general. Son cinco
  (antibloqueo, modo de dibujo, H.264, incrustar subtítulos y altura máxima), con la
  opción de heredar delante.
- Una fuente con valor propio deja de heredar: cambiar el ajuste general ya no la toca.
- La protección contra bloqueos se puede apagar sólo en una fuente sin apagar la de
  las demás.

## 0.3.12

- La copia de la versión anterior se conserva hasta la actualización siguiente, en vez
  de borrarse al arrancar: si la nueva arranca pero luego va mal, todavía hay vuelta atrás.

## 0.3.11

- Nada nuevo: versión para comprobar en un equipo de verdad que la actualización deja
  la copia de la versión anterior y se reinicia con la nueva.

## 0.3.10

- La actualización aguanta mejor los imprevistos: se guarda una copia de la versión
  anterior (si la nueva no arrancase, se puede volver a ella), se comprueba que el
  programa nuevo contesta antes de cambiarlo, y el archivo se deja entero en el disco
  antes del cambio. Si la versión publicada desaparece mientras tanto, se dice en vez de
  intentar instalarla. Las descargas a medias de una sesión cerrada se borran solas.

## 0.3.9

- Hay versión para macOS (Apple Silicon): el binario compila y pasa las pruebas allí.
  Para usarlo hace falta \`brew install mpv\`.

## 0.3.8

- Compila y pasa las pruebas también en macOS: lo de Linux (`prctl` para que los procesos
  hijos mueran con la aplicación, `malloc_trim` para devolver memoria) va bajo condición.

## 0.3.7

- La aplicación se actualiza sola: al abrirla y cada hora mira si hay una versión nueva en
  GitHub, y en el menú está «Buscar actualizaciones». Con el `.deb` avisa en el escritorio y
  se instala al pulsar el aviso; el programa suelto se cambia solo. La nueva se usa al volver
  a abrir.
- Si YouTube limita los subtítulos (error 429), la descarga sigue sin ellos en vez de fallar,
  y durante diez minutos no se vuelven a pedir.

## 0.3.6

- Al cancelar una descarga o cerrar la aplicación ya no quedan procesos en marcha.

## 0.3.5

- Barra de reproducción: al pasar el puntero se ve una miniatura del fotograma de ese momento,
  con el tiempo y el capítulo debajo.
- Barra lateral: Inicio, Shorts, Suscripciones, Historial y Descargados. Se pliega a sólo
  iconos con el botón de arriba a la izquierda (y sola si la ventana es estrecha), y recuerda
  cómo la dejaste.
- Tus canales en la barra lateral, con su foto, un punto si tienen vídeos nuevos y un buscador.
  Con la cuenta conectada por código salen todas tus suscripciones (se renuevan cada 12 h como
  mucho); si no, los canales que sigues desde aquí. Las fotos cargan sólo al verse.
- Filtros como los de YouTube encima de las miniaturas, en lugar de las pestañas: temas de
  Inicio, tipos de resultado y pestañas del canal.
- Vídeos y Shorts que tardaban en empezar: YouTube niega el audio a parte de las sesiones sin
  cuenta. Ahora se comprueba, se cambia de sesión si hace falta y se recuerda la buena. Lo que
  se prepara de antemano ya no retrasa al vídeo que abres.
- Los capítulos de la barra de reproducción son segmentos separados con los extremos
  redondeados.
- Las flechas del teclado desplazan el panel en el que estás. La barra lateral se puede
  ensanchar y plegar con su tirador, y plegada tiene más margen.
- Subtítulos traducidos: si YouTube no da la traducción (error 429), se traducen los originales
  con el traductor de Google.
- Menos CPU y memoria al reproducir: el vídeo ya no se copia entre la gráfica y la memoria, y
  al cerrarlo se devuelve lo que ocupaba.
- Iconos con píxeles sueltos en gráficas Intel mientras hay un vídeo.
- El modo ligero automático caduca a los 7 días, por si fue algo puntual.

## 0.3.4

- Idioma de la interfaz: español (por defecto) o inglés, en el menú. Se cambia al momento, y
  YouTube responde también en ese idioma.
- Subtítulos: nueva ventana «Apariencia» (tamaño, color, contorno, fondo con su opacidad y
  altura), desde el menú de subtítulos o el principal. «Traducir a otro idioma…» permite elegir
  cualquier traducción.
- Subtítulos generados: la puntuación va pegada a la palabra (comas, puntos y coma, «¿», «¡»…),
  con las reglas del francés.
- Protección contra bloqueos (opcional, con aviso de lo que cuesta): cuando YouTube pide
  confirmar que no eres un robot, se genera el token que usa su web (bgutil-pot, ~50 MB que se
  descargan al activarla).
- «Para ti» ya no se corta a los ~90 vídeos: el scroll es infinito.
- Pestaña Shorts más rápida: empieza con menos vídeos, recuerda dónde iba y pide primero las
  miniaturas visibles. Al pasar Shorts se preparan tres por delante y uno por detrás, y el
  círculo de carga sólo aparece si tarda más de 0,7 s.
- Vistas previas al pasar el puntero también en el modo automático de equipos modestos (sólo se
  quitan con renderizado por software).
- Todas las miniaturas verticales o con franjas negras llevan el fondo difuminado a los lados.
- Barra de progreso de las miniaturas rediseñada (ya no la cortan las esquinas redondeadas).
- Pasar el vídeo a segundo plano ya no hace petardear el audio, y al volver se ve al instante
  (se prepara al pasar el puntero por el reproductor pequeño).
