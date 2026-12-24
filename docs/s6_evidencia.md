# S6 — costura de fuentes (trait, registro, capacidades, intento): evidencia

Pasos: S6-1 `3bcfc09` (error de frontera + capacidades + barandilla), S6-2 `62eae3c`
(trait y registro), S6-3 `e2d28a2` (la interfaz pide al registro), S6-4 `8bced80`
(capacidades consultadas), S6-5 `1188aad` (intento), S6-6 `845b48a` (fuente de prueba),
S6-7 `cc6a3a1` (`YTMPV_SOURCE`), S6-8 `2fdd819` (la página hereda la fuente del
elemento), S6-9 `c4cdc8f` (cierre de la primera revisión), S6-10 `1d69359` (una sola
lista de fuentes), S6-11 `302bef6` (cierre de la segunda), S6-12 `50fcefe` (contrato
ejecutable desde la app; prefijo inerte probado en release), S6-13 `afc920e`
(resolución por `fuente_de`).

Revisiones del nodo ciego (`/tmp/obtickets/s6_r1..r4.clean.txt`, 0 reemplazos en el
saneado): r1 NOT signable (7 preguntas, 6 defectos), r2 NOT signable (cancelación,
prefijo ajeno, evidencia del contrato), r3 NOT signable (mismas dos, más pruebas),
r4 **firmable** con una condición (guardar también fuera de la apertura de elementos),
cerrada en S6-13.

## Verificación

- Suite: **130 pasan / 0 fallan / 6 ignorados** (45 s). Compilación de pruebas en
  release también compila y su prueba de prefijo inerte pasa.
- Clippy `--all-targets`: sin avisos nuevos en los ficheros tocados.
- Puerta de tamaño: 19.654.384 B frente a base 19.627.168 B = **+0,162 %** (umbral 2 %).
- Contrato de la fuente real ejecutado **desde la app** (`YTMPV_CONTRATO=1`, cliente
  caliente): `contrato fuente real: OK`, sin pánico.
- Ejecución real (release, Xvfb): búsqueda «me at the zoo» por el intento con
  resultados reales, salida limpia por SIGTERM, cero procesos residuales.
- Recorrido manual de la fuente de prueba (`YTMPV_SOURCE=fx`): inicio, elementos,
  canales, listas, página de vídeo con relacionados.

## Invariantes cubiertos por test

1. Una sola lista manda en la identidad (enum, `ALL`, clave y vuelta salen del mismo
   macro); el registro es un `match` sin comodín.
2. La fuente de prueba no es candidata ajena y no entra en release (0 cadenas suyas).
3. El intento es determinista, con plazo compartido, cancelación por entrada, primer
   fallo y fuente vencedora sellada en la página.
4. Ninguna respuesta vieja cae en otra lista (petición global por carga).
5. Nada se pide a la fuente equivocada cuando el id es de otra compilación
   (`fuente_de`, `inerte`).
6. Las capacidades se consultan antes de ofrecer; lo ausente contesta `NotSupported`.
7. El contrato se aplica a toda fuente de `ALL`, y la real en ejecución real.

## Residuales aceptados

- Sin plazo por candidato dentro del trait (la HTTP tiene sus tiempos).
- El error se formatea antes de cruzar a la interfaz (no viaja el tipo).
- El sellado del módulo antiguo se apoya en la barandilla y el `match` sin comodín,
  no en la privacidad del módulo.
