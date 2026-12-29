# compare.py PDF ROUNDS NAME[:KEYS]=COMMAND...: opens PDF in each app in turn, on a
# hidden screen (gamescope), so it needs no mouse, keyboard or free desktop.
# Every app gets a window of the same size and a fresh profile each time, but
# keeps its cache folder (fonts, shaders), as it would between two launches.
# A first round fills those and isn't counted. KEYS is what goes to the last
# page in that app, such as ctrl+End.
# Reports, per app and as the median of all rounds:
#   open    launch until a page with text is on the (hidden) screen: ROUNDS
#           launches, each looked at once, 20 ms later every time (24 or more
#           is a good number; 5 will do for the rest)
#   end     that key until the last page's text is in the window
#   memory  PSS of all the app's processes, four seconds after opening
#   cpu     CPU time for 30 presses of Page Down, 0.1 s apart
#   blank   how many samples of the page area had no text while doing so
# ONLY=open or ONLY=rest measures just that part.
# Pictures of every step go to $BENCH_OUT for checking.
import os, shlex, shutil, signal, statistics, subprocess, sys, time

OUT = os.environ.get("BENCH_OUT", "/tmp/quire-bench")
SIZE = (1400, 900)

if not os.environ.get("BENCH_INNER"):
    os.makedirs(OUT, exist_ok=True)
    w, h = map(str, SIZE)
    env = dict(os.environ, BENCH_INNER="1")
    log = open(OUT + "/gamescope.txt", "w")
    sys.exit(subprocess.run(["gamescope", "--backend", "headless", "-W", w, "-H", h, "-w", w, "-h", h,
                             "--force-windows-fullscreen", "--", sys.executable, *sys.argv],
                            env=env, stderr=log).returncode)

from PIL import Image
from Xlib import XK, X, display
from Xlib.ext import xtest

d = display.Display()
root = d.screen().root
TICK = os.sysconf("SC_CLK_TCK")
# A black window behind the apps, or the last app's picture stays on screen.
back = root.create_window(0, 0, *SIZE, 0, d.screen().root_depth, X.InputOutput, X.CopyFromParent,
                          background_pixel=d.screen().black_pixel)
back.map(); d.sync()


def window():
    todo, best = [root], None
    while todo:
        for w in todo.pop().query_tree().children:
            try:
                g = w.get_geometry()
                if w.id != back.id and g.width > 600 and g.height > 400 and w.get_attributes().map_state == X.IsViewable:
                    best = best or w
                todo.append(w)
            except Exception:
                pass
    return best


def grab(w, box=None):
    g = w.get_geometry()
    x, y, bw, bh = box or (0, 0, g.width, g.height)
    r = w.get_image(x, y, bw, bh, X.ZPixmap, 0xFFFFFFFF)
    return Image.frombytes("RGB", (bw, bh), r.data, "raw", "BGRX")


X0, Y0 = SIZE[0] * 60 // 100, SIZE[1] // 2 - 100


def has_text(im):
    """Whether there is text on paper in this 200 by 200 piece."""
    h, n = im.histogram(), 200 * 200
    return sum(h[230:]) / n > 0.3 and 0.003 < sum(h[:140]) / n < 0.4


def page(w):
    """The middle of the page area, and whether there is text in it."""
    im = grab(w, (X0, Y0, 200, 200)).convert("L")
    return im.tobytes(), has_text(im)


def ask(path):
    """Asks for a picture of the hidden screen; returns when."""
    if os.path.exists(path): os.remove(path)
    subprocess.Popen(["gamescopectl", "screenshot", path], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    return time.perf_counter()


def shows_text(path, limit=2):
    """Whether that picture has text in the page area; None if it never came."""
    t = time.perf_counter()
    while True:
        try:
            im = Image.open(path); im.load()
            return has_text(im.convert("L").crop((X0, Y0, X0 + 200, Y0 + 200)))
        except Exception:
            if time.perf_counter() - t >= limit: return None
            time.sleep(0.005)


def key(*names):
    codes = [d.keysym_to_keycode(XK.string_to_keysym(n)) for n in names]
    for c in codes: xtest.fake_input(d, X.KeyPress, c)
    for c in reversed(codes): xtest.fake_input(d, X.KeyRelease, c)
    d.sync()


def family(mark):
    for p in filter(str.isdigit, os.listdir("/proc")):
        try:
            if mark in open(f"/proc/{p}/environ", "rb").read(): yield int(p)
        except OSError:
            pass


def cpu(pids):
    t = 0
    for p in pids:
        try: f = open(f"/proc/{p}/stat").read().rsplit(")", 1)[1].split(); t += int(f[11]) + int(f[12])
        except OSError: pass
    return t / TICK


def pss(pids):
    t = 0
    for p in pids:
        try: t += next(int(l.split()[1]) for l in open(f"/proc/{p}/smaps_rollup") if l.startswith("Pss:"))
        except (OSError, StopIteration): pass
    return t / 1024


def until(test, limit=12):
    t = time.perf_counter()
    while time.perf_counter() - t < limit:
        try:
            if test(): return time.perf_counter()
        except Exception:
            pass
        time.sleep(0.004)


def start(name, command, pdf, n, direct):
    prof, mark = f"{OUT}/profile-{name}", f"BENCH_RUN={name}-{n}-{os.getpid()}"
    for k in ("DATA", "CONFIG", "STATE"): shutil.rmtree(f"{prof}/{k}", ignore_errors=True)
    env = dict(os.environ, QT_QPA_PLATFORM="xcb", GDK_BACKEND="x11", ENABLE_GAMESCOPE_WSI=direct)
    env.pop("WAYLAND_DISPLAY", None)
    env[mark.split("=")[0]] = mark.split("=")[1]
    for k in ("DATA", "CONFIG", "STATE", "CACHE"):
        env[f"XDG_{k}_HOME"] = f"{prof}/{k}"; os.makedirs(f"{prof}/{k}", exist_ok=True)
    t0 = time.perf_counter()
    app = subprocess.Popen(shlex.split(command) + [pdf], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    return app, mark, t0


def stop(app, mark):
    for p in family(mark.encode()):
        try: os.kill(p, signal.SIGTERM)
        except OSError: pass
    try: app.wait(3)
    except subprocess.TimeoutExpired: app.kill()
    until(lambda: window() is None, 3)


def launch(name, command, pdf, n, wait):
    """Whether the page is on the screen `wait` seconds after launching."""
    # Straight to the screen ("1"): through the X server, the hidden screen
    # sometimes holds an app's last picture back until the next one.
    app, mark, t0 = start(name, command, pdf, n, "1")
    path = f"{OUT}/{name}-0-launch.png"
    time.sleep(max(0, t0 + wait - time.perf_counter()))
    t = ask(path)
    seen = shows_text(path)
    stop(app, mark)
    time.sleep(0.2)
    return seen, (t - t0) * 1000


def run(name, last, command, pdf, n):
    # Through the X server ("0"), whose windows can be read quickly.
    app, mark, t0 = start(name, command, pdf, n, "0")
    out = {}
    try:
        until(lambda: page(window())[1])
        time.sleep(4)
        w = window(); pids = list(family(mark.encode()))
        grab(w).save(f"{OUT}/{name}-1-open.png")
        out["memory"] = pss(pids)
        c0, blank, total = cpu(pids), 0, 0
        for _ in range(30):
            key("Next"); t = time.perf_counter()
            while time.perf_counter() - t < 0.1:
                total += 1; blank += not page(w)[1]; time.sleep(0.02)
        time.sleep(1)
        out["cpu"], out["blank"], out["samples"] = cpu(pids) - c0, blank, total
        grab(w).save(f"{OUT}/{name}-2-down.png")
        before = page(w)[0]
        t0 = time.perf_counter(); key(*last)
        t = until(lambda: (lambda p: p[0] != before and p[1])(page(w)), 6)
        out["end"] = t and (t - t0) * 1000
        time.sleep(1); grab(w).save(f"{OUT}/{name}-3-end.png")
    except Exception as e:
        print(f"{name}: {e!r}", flush=True)
    finally:
        stop(app, mark)
    return out


pdf, rounds = os.path.abspath(sys.argv[1]), int(sys.argv[2])
apps = {}
for a in sys.argv[3:]:
    name, command = a.split("=", 1)
    name, _, keys = name.partition(":")
    apps[name] = [k.replace("ctrl", "Control_L") for k in (keys or "ctrl+End").split("+")], command
only = os.environ.get("ONLY")

if only != "rest":
    # One picture per launch, 20 ms later each time: taking many of one launch
    # would slow it down.
    at = {a: [] for a in apps}
    for n in range(-1, rounds):
        for a, (_, c) in apps.items():
            seen, ms = launch(a, c, pdf, n + 1, 1.0 if n < 0 else 0.12 + 0.02 * n)
            if n >= 0 and seen is not None: at[a].append((ms, seen))
    for a, v in at.items():
        print(f"{a}: " + " ".join(f"{ms:.0f}{'+' if seen else '-'}" for ms, seen in v))
        never = [ms for ms, seen in v if not seen]; shown = [ms for ms, seen in v if seen]
        if shown: print(f"  open    first seen at {min(shown):.0f} ms, last missing at {max(never or [0]):.0f} ms", flush=True)
    if only == "open": sys.exit()

got = {a: [] for a in apps}
for n in range(rounds + 1):
    for a, (last, c) in apps.items():
        r = run(a, last, c, pdf, n)
        if n: got[a].append(r)
        print(a if n else f"(warm-up) {a}", {k: round(v, 2) if v else v for k, v in r.items()}, flush=True)
for a, rs in got.items():
    print(f"\n{a}")
    for k in ("end", "memory", "cpu", "blank"):
        v = sorted(r[k] for r in rs if r.get(k) is not None)
        if v: print(f"  {k:7s} median {statistics.median(v):8.2f}   from {v[0]:.2f} to {v[-1]:.2f}   ({len(v)} runs)")
