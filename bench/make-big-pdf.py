# make-big-pdf.py OUT.pdf: writes a ~1280-page text PDF (621 chapters of
# generated prose, 11 pt Georgia) through headless Chromium, the document
# the README's measurements use. Deterministic: the same seed gives the same
# words, though page count can differ slightly between Chromium versions.
import os, random, subprocess, sys, tempfile

WORDS = ("page between travel reflection surface signal disturbance stone pond pattern sample "
         "energy interference document trough reader amplitude guide water measure frequency "
         "spread medium circle field boundary crest fade wave phase ripple refraction").split()
out = os.path.abspath(sys.argv[1])
rng = random.Random(1278)
parts = ['<html><head><meta charset="utf-8"><style>body{font:11pt Georgia,serif;margin:0}'
         'h2{font:bold 15pt sans-serif;margin:18pt 0 6pt}p{margin:0 0 7pt;text-align:justify}'
         '</style></head><body>']
for ch in range(1, 622):
    parts.append(f"<h2>Chapter {ch}: {rng.choice(WORDS).capitalize()} and {rng.choice(WORDS)}</h2>")
    for _ in range(24):
        words = [rng.choice(WORDS) for _ in range(rng.randint(40, 80))]
        parts.append("<p>" + " ".join(words).capitalize() + ".</p>")
# A few more, so that the last page is full of text too.
for _ in range(6):
    parts.append("<p>" + " ".join(rng.choice(WORDS) for _ in range(60)).capitalize() + ".</p>")
parts.append("</body></html>")
with tempfile.TemporaryDirectory() as tmp:
    html = os.path.join(tmp, "big.html")
    open(html, "w").write("\n".join(parts))
    subprocess.run(["chromium", "--headless=new", "--disable-gpu", f"--user-data-dir={tmp}/profile",
                    "--no-pdf-header-footer", f"--print-to-pdf={out}", "file://" + html],
                   check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
print(out)
