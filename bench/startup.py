# startup.py NAME PDF CMD...: launches CMD on PDF with a throwaway profile and
# reports when its window appears and when a page with text is first on
# screen (sampled with grim). Hyprland + Wayland; see bench/README.md.
import json, os, subprocess, sys, time, shutil
C = os.environ.get("BENCH_OUT", "/tmp/quire-bench")
os.makedirs(C, exist_ok=True)
name, pdf, cmd = sys.argv[1], sys.argv[2], sys.argv[3:] + [sys.argv[2]]
prof = f"{C}/prof-{name}"; shutil.rmtree(prof, ignore_errors=True); os.makedirs(prof + "/d"); os.makedirs(prof + "/c")
env = dict(os.environ, XDG_DATA_HOME=prof + "/d", XDG_CONFIG_HOME=prof + "/c")
t0 = time.time()
p = subprocess.Popen(cmd, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
def geom():
    for c in json.loads(subprocess.run(["hyprctl", "clients", "-j"], capture_output=True, text=True).stdout):
        if c["pid"] == p.pid: return c["at"], c["size"]
def page_with_text(at, size):
    w, h = 200, 200
    x, y = at[0] + size[0] * 68 // 100 - w // 2, at[1] + size[1] // 2 - h // 2
    raw = subprocess.run(["grim", "-g", f"{x},{y} {w}x{h}", "-t", "ppm", "-"], capture_output=True).stdout
    parts = raw.split(b"\n", 3); data = parts[3]
    n = len(data) // 3; white = dark = 0
    for i in range(0, len(data), 3 * 7):
        v = data[i] + data[i + 1] + data[i + 2]
        if v > 690: white += 1
        elif v < 420: dark += 1
    s = n / 7
    return white / s > 0.3 and 0.003 < dark / s < 0.4
result = None; mapped = None
while time.time() - t0 < 15:
    g = geom()
    if g and mapped is None: mapped = time.time() - t0
    if g and g[1][0] > 300 and page_with_text(*g):
        result = time.time() - t0; break
    time.sleep(0.01)
print(f"{name}: window {mapped*1000:.0f} ms, page with text {result*1000:.0f} ms" if result else f"{name}: no page seen")
os.killpg(p.pid, 15)
