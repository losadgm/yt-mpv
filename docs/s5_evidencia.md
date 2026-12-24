# S5 — runtime y credenciales por fuente: evidencia de cierre

Pasos: S5-1 `693c28c` (runtime), S5-3 `cc4e36a` (costuras con fuente), S5-4 `bbb3af3`
(creds), S5-6 `d976bff` / S5-7 `9588d03` (relevo por época, cerrojo por fuente,
adopción), S5-8 `cd599a5` (puerta del legado por `Alcance`), S5-9 `4ff0c2d` (dureza
de credenciales), S5-10 `da3adf8` (cosecha sin hilos), S5-11 `8db65d1` (cierre de
revisión), S5-12 `2fc059f` (ruta resuelta por lectura), S5-13 `bb9fa7c` (cosecha bajo
cerrojo).

Revisiones del nodo ciego: rondas A–K en `/tmp/obtickets/s5_*.txt` y sus `.clean.txt`
(saneado: siempre 0 reemplazos). Ronda K (firma): **firmable, sin bloqueos**.
Residuales aceptados y escritos: sin cerrojo de instancia única (dos procesos pueden
entrelazar comprobación y rename); `fsync` del directorio de configuración silencioso;
la lista de moribundos se acota por huecos, no por hijos.

## Verificación

- Suite: **110 pasan / 0 fallan / 5 ignorados** (45,0 s).
- Clippy `--all-targets`: exit 0, sin avisos nuevos en `creds.rs`, `source_rt.rs`,
  `proc.rs` ni `ytdlp.rs` (17 ubicaciones, todas del estilo previo del fichero).
- Puerta de tamaño: binario 19.642.544 B frente a base 19.627.168 B = **+0,078 %**
  (umbral +2 %).
- Ejecución real (Xvfb :99): reproducción completa de un vídeo, cierre por SIGTERM
  sin línea de aviso del drenaje, sin pánico en el registro y sin ayudantes huérfanos.

## Invariantes cubiertos por test

1. El legado sólo lo ve la fuente dueña (aserción de dueño único sobre `ALL`,
   coincidencia tabla/puerta con `SourceId::Primary` literal).
2. Adopción sólo si el legado es estrictamente más reciente; la copia conserva su
   fecha y nunca la eleva a «ahora».
3. Legado ilegible no esconde un jar válido; publicación fallida no pierde la sesión.
4. Cierre: vacía, borra el legado aunque el vaciado falle, vacía en el sitio si no
   puede publicar, barre temporales.
5. Cosecha: sembrado ocioso cae de inmediato, sembrado ocupado tiene 20 s de gracia;
   el barrido no bloquea; el drenaje de salida está acotado y avisa.
6. Grupo dado de baja bajo el mismo cerrojo que lo cosecha: sin señales a un pgid
   reutilizado.
