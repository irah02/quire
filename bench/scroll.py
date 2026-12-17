# scroll.py NAME PDF CMD...: opens PDF floating at 60,50 1400x790 (Hyprland),
# measures idle CPU for 5 s, then presses Page Down (KEYS=1) or the wheel
# NOTCHES times GAP seconds apart, sampling the page area for blank frames.
# Reports CPU seconds, memory (PSS) and blank samples; leaves a screenshot.
import json, os, subprocess, sys, time, shutil
C = os.environ.get("BENCH_OUT", "/tmp/quire-bench")
os.makedirs(C, exist_ok=True)
name, pdf, cmd = sys.argv[1], sys.argv[2], sys.argv[3:] + [sys.argv[2]]
prof = f"{C}/prof-{name}"; shutil.rmtree(prof, ignore_errors=True); os.makedirs(prof + "/d"); os.makedirs(prof + "/c")
env = dict(os.environ, XDG_DATA_HOME=prof + "/d", XDG_CONFIG_HOME=prof + "/c")
p = subprocess.Popen(cmd, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
def h(*a): subprocess.run(["hyprctl", "dispatch", *a], capture_output=True)
for _ in range(50):
    time.sleep(0.1)
    if any(c["pid"] == p.pid for c in json.loads(subprocess.run(["hyprctl","clients","-j"],capture_output=True,text=True).stdout)): break
h(f'hl.dsp.window.float({{ window = "pid:{p.pid}" }})')
h(f'hl.dsp.window.resize({{ window = "pid:{p.pid}", x = 1400, y = 790 }})')
h(f'hl.dsp.window.move({{ window = "pid:{p.pid}", x = 60, y = 50 }})')
h(f'hl.dsp.focus({{ window = "pid:{p.pid}" }})')
time.sleep(4)
def front(): return json.loads(subprocess.run(["hyprctl","activewindow","-j"],capture_output=True,text=True).stdout).get("pid") == p.pid
def cpu():
    f = open(f"/proc/{p.pid}/stat").read().rsplit(")", 1)[1].split()
    return (int(f[11]) + int(f[12])) / os.sysconf("SC_CLK_TCK")
def pss():
    for l in open(f"/proc/{p.pid}/smaps_rollup"):
        if l.startswith("Pss:"): return int(l.split()[1]) // 1024
h('hl.dsp.cursor.move({ x = 1000, y = 450 })'); time.sleep(0.3)
if not front(): print(name, ": not in front, stopping"); os.killpg(p.pid, 15); sys.exit(1)
ci = cpu(); time.sleep(5); idle = cpu() - ci
mem0, c0 = pss(), cpu()
# a sampling thread: grab a strip of the page area and count frames where it is blank
import threading
blank = total = 0; stop = False
def sampler():
    global blank, total
    while not stop:
        raw = subprocess.run(["grim","-g","800,200 300x300","-t","ppm","-"],capture_output=True).stdout
        d = raw.split(b"\n",3)[3]; dark = 0
        for i in range(0, len(d), 3*11):
            if d[i]+d[i+1]+d[i+2] < 420: dark += 1
        total += 1
        if dark == 0: blank += 1
        time.sleep(0.05)
t = threading.Thread(target=sampler); t.start()
t0 = time.time()
NOTCHES = int(os.environ.get("NOTCHES", "400"))
for i in range(NOTCHES):
    if os.environ.get("KEYS"): subprocess.run(["ydotool","key","109:1","109:0"],capture_output=True)
    else: subprocess.run(["ydotool","mousemove","--wheel","-x","0","-y","-1"],capture_output=True)
    time.sleep(float(os.environ.get("GAP", "0.015")))
dt = time.time() - t0
time.sleep(1.0); stop = True; t.join()
c1 = cpu(); mem1 = pss()
subprocess.run(["grim","-g","60,50 1400x790",f"{C}/end-{name}.png"]) if front() else None
print(f"{name:9s} idle 5s CPU {idle:.2f}s |", end=" ")
print(f"{name:9s} scroll {dt:.1f}s: CPU {c1-c0:.2f}s ({(c1-c0)/dt*100:.0f}% of a core) | PSS {mem0}->{mem1} MB | blank samples {blank}/{total}")
os.killpg(p.pid, 15)
