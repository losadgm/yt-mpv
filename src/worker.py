# yt-dlp residente de YT-MPV: arrancar Python y cargar yt-dlp cuesta más que
# extraer un vídeo, así que se hace una vez y se atienden peticiones por la
# entrada estándar, varias a la vez (una línea por petición y por respuesta:
# su número y el JSON).
#
# Petición: 7 {"args": [opciones de yt-dlp], "url": "...", "bearer": "..."}
# Respuesta: 7 {"ok": true, "info": {...}} o 7 {"ok": false, "error": "..."}
#
# Con «--run opciones…» hace de yt-dlp normal (descargas), con los mismos
# ajustes; la sesión llega entonces en la variable YTMPV_BEARER.
import glob
import json
import os
import sys
import threading
from concurrent.futures import ThreadPoolExecutor

bin_path = sys.argv[1] if len(sys.argv) > 1 else None
run_args = sys.argv[3:] if sys.argv[2:3] == ["--run"] else None
if bin_path:
    # yt-dlp descargado por la app: un zipapp que Python importa directamente.
    sys.path.insert(0, bin_path)

try:
    import yt_dlp
except ImportError:
    # yt-dlp no es un módulo de Python (p. ej. el ejecutable autónomo): se
    # usa tal cual, sin la sesión por código.
    if run_args is not None and bin_path:
        os.execv(bin_path, [bin_path, *run_args])
    raise

# Permiso de la sesión por código (el de «YouTube en la tele»). yt-dlp ya no
# admite este tipo de sesión, pero YouTube la sigue aceptando en el cliente
# de las teles, el único al que se le añade.
env_bearer = os.environ.pop("YTMPV_BEARER", None)
# Lo de cada hilo: el permiso de su petición y sus `YoutubeDL`, que no se
# pueden compartir.
own = threading.local()
try:
    from yt_dlp.extractor.youtube._base import YoutubeBaseInfoExtractor

    api_headers = YoutubeBaseInfoExtractor.generate_api_headers

    def with_session(self, *args, **kwargs):
        headers = api_headers(self, *args, **kwargs)
        bearer = getattr(own, "bearer", env_bearer)
        if bearer and str(headers.get("X-YouTube-Client-Name")) == "7":
            headers["Authorization"] = "Bearer " + bearer
        return headers

    YoutubeBaseInfoExtractor.generate_api_headers = with_session
except (ImportError, AttributeError):
    pass

# Guarda el reproductor de YouTube ya preparado para los retos de JavaScript:
# QuickJS tarda ~7 s en prepararlo y luego ~2 s por vídeo. yt-dlp lo trae
# desactivado porque ocupa ~5 MB y no borra los viejos; se deja sólo el último.
try:
    from yt_dlp.extractor.youtube.jsc._builtin.ejs import EJSBaseJCP

    EJSBaseJCP._ENABLE_PREPROCESSED_PLAYER_CACHE = True
    cache = os.path.join(os.environ.get("XDG_CACHE_HOME") or os.path.expanduser("~/.cache"), "yt-dlp", EJSBaseJCP._CACHE_SECTION)
    for old in sorted(glob.glob(os.path.join(cache, "player,*")), key=os.path.getmtime)[:-1]:
        os.remove(old)
except (ImportError, AttributeError, OSError):
    pass

if run_args is not None:
    sys.exit(yt_dlp.main(run_args))


def compact(info, lang):
    # Un directo recién terminado llega en miles de trozos con su enlace
    # (~60 MB): la app sólo necesita el primero y cuántos hay.
    for f in (info.get("formats") or []) + (info.get("requested_formats") or []):
        frags = f.get("fragments")
        if isinstance(frags, list) and len(frags) > 1:
            first = dict(frags[0])
            first["fragment_count"] = len(frags)
            f["fragments"] = [first]
    # Las traducciones automáticas a ~150 idiomas ocupan ~0,5 MB: la app sólo
    # guarda la original y la del idioma de la interfaz, y de las demás, el
    # idioma (su enlace es el de la original con «tlang», ver la app).
    auto = info.get("automatic_captions")
    if auto:
        keep = (info.get("language"), lang)
        info["translation_langs"] = sorted(
            [k, (v[0].get("name") if v else None) or k] for k, v in auto.items() if not k.endswith("-orig"))
        info["automatic_captions"] = {k: v for k, v in auto.items() if k.endswith("-orig") or k in keep}
    return info


# Lo que yt-dlp escriba (avisos, progreso) no debe mezclarse con las respuestas.
answers = sys.stdout
sys.stdout = sys.stderr


def session_date(args):
    """Fecha de la copia de la sesión: si se copia otra, hay que volver a leerla."""
    try:
        return os.path.getmtime(args[args.index("--cookies") + 1])
    except (ValueError, IndexError, OSError):
        return 0


def load_plugins(args):
    """Complementos de «--plugin-dirs» (la protección contra bloqueos): yt-dlp
    sólo los carga desde su `main`, que aquí no se usa."""
    if "--plugin-dirs" not in args or getattr(load_plugins, "done", False):
        return
    from yt_dlp.globals import plugin_dirs
    from yt_dlp.plugins import load_all_plugins
    plugin_dirs.value = [args[i + 1] for i, a in enumerate(args[:-1]) if a == "--plugin-dirs"]
    load_all_plugins()
    load_plugins.done = True


# Leer las opciones y cargar complementos cambia cosas globales de yt-dlp.
setup = threading.Lock()
answering = threading.Lock()
# Sin cuenta, YouTube apunta cada sesión en una prueba distinta, y a cerca de
# la mitad les niega el audio (403) de todos los vídeos. Al estrenar una se
# comprueba, y las cookies de la que va bien se usan en las demás y en los
# siguientes arranques. `turn` cambia al desecharla.
VISIT = "visit.txt"
visit = {"turn": 0, "cookies": [], "good": False}
try:
    jar = yt_dlp.cookies.YoutubeDLCookieJar(VISIT)
    jar.load()
    visit["cookies"] = list(jar)
except Exception:  # noqa: BLE001 (no hay o no se entiende: se estrena otra)
    pass


def drop_visit():
    visit.update(turn=visit["turn"] + 1, cookies=[], good=False)


def keep_visit(ydl):
    visit.update(cookies=list(ydl.cookiejar), good=True)
    try:
        ydl.cookiejar.save(VISIT)
        os.chmod(VISIT, 0o600)
    except OSError:
        pass


def refused(ydl, info):
    """Si YouTube niega el audio de este vídeo."""
    for f in info.get("formats") or []:
        if f.get("vcodec") == "none" and f.get("protocol") == "https":
            headers = {**(f.get("http_headers") or {}), "Range": "bytes=0-1"}
            try:
                ydl.urlopen(yt_dlp.networking.Request(f["url"], headers=headers)).close()
            except yt_dlp.networking.exceptions.HTTPError as e:
                return e.status == 403
            except Exception:  # noqa: BLE001 (sin red: ya se verá al reproducir)
                pass
            return False
    return False


def extract(req):
    own.bearer = req.get("bearer")
    if req.get("renew"):
        drop_visit()
    anonymous = not own.bearer and "--cookies" not in req["args"]
    for last in (False, False, True):
        turn = visit["turn"]
        mine = instance(req["args"], anonymous)
        ydl = mine["ydl"]
        try:
            info = ydl.extract_info(req["url"], download=False)
        except yt_dlp.utils.DownloadError as e:
            # La sesión ha quedado marcada como un robot: la próxima, otra.
            if anonymous and "not a bot" in str(e) and visit["turn"] == turn:
                drop_visit()
            raise
        if mine["checked"]:
            break
        if not refused(ydl, info):
            mine["checked"] = True
            if not visit["good"]:
                keep_visit(ydl)
            break
        if last:
            break
        own.instances.clear()
        # Si otro hilo ya tiene una buena, se usa ésa.
        if not visit["good"] and visit["turn"] == turn:
            drop_visit()
    return ydl.sanitize_info(compact(info, req.get("lang")))


def instance(args, anonymous):
    """El `YoutubeDL` de este hilo para esas opciones, y si su sesión ya está
    comprobada."""
    if not hasattr(own, "instances"):
        own.instances = {}
    key = tuple(args)
    date = (session_date(args), visit["turn"])
    found = own.instances.get(key)
    if not found or found["date"] != date:
        with setup:
            load_plugins(args)
            # Las mismas opciones que en la línea de órdenes.
            opts = yt_dlp.parse_options(args).ydl_opts
            # Errores como excepción (con su mensaje), no un resultado vacío.
            opts.update(quiet=True, noprogress=True, ignoreerrors=False)
            ydl = yt_dlp.YoutubeDL(opts)
        found = {"date": date, "ydl": ydl, "checked": not anonymous or visit["good"]}
        if anonymous:
            for c in visit["cookies"]:
                ydl.cookiejar.set_cookie(c)
        own.instances[key] = found
    return found


def answer(line):
    number, request = line.split(" ", 1)
    try:
        out = {"ok": True, "info": extract(json.loads(request))}
    except BaseException as e:  # noqa: BLE001 (DownloadError, SystemExit de opciones no válidas…)
        out = {"ok": False, "error": str(e)}
    text = json.dumps(out, separators=(",", ":"))
    with answering:
        answers.write(f"{number} {text}\n")
        answers.flush()


# Una preparación y el vídeo que se abre (ver `prefetch_then` en ytdlp.rs).
pool = ThreadPoolExecutor(2)
for line in sys.stdin:
    pool.submit(answer, line)
# La app se ha cerrado: sin esperar a lo que quede a medias.
os._exit(0)
