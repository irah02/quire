# Benchmarks

Two kinds, both on a ~1280-page text PDF made by `make-big-pdf.py`
(`python3 bench/make-big-pdf.py big.pdf`, needs Chromium).

## Inside Quire

Environment variables make Quire measure itself and print `BENCH` lines to
stderr; see `src/bench.rs`.

| Variable | Measures |
|---|---|
| `QUIRE_STARTUP_BENCH=1` | from the start of `main` to the first frame with every visible page drawn |
| `QUIRE_SCROLL_BENCH=<px per frame>` | frame intervals, CPU per frame and blank pages while scrolling continuously |
| `QUIRE_ZOOM_BENCH=<percent per frame>` | the same while zooming in and out continuously |
| `QUIRE_JUMP_BENCH=<n>` | time from jumping to a far page until it is drawn, over n jumps |

## Against other readers

`compare.py` drives any reader from outside, so the same input reaches each
app. It runs them on a hidden screen, one at a time, in windows of the same
size and with throwaway profiles: your mouse, screen and files stay yours.
It needs Linux with `gamescope`, and Python with `python-xlib` and Pillow.

```sh
ONLY=open python3 bench/compare.py big.pdf 24 quire:End=quire pdfcraft=pdfcraft okular=okular
ONLY=rest python3 bench/compare.py big.pdf 5 quire:End=quire pdfcraft=pdfcraft okular=okular
```

`quire:End` names the key that goes to the last page, where that isn't
Ctrl+End. What each number means is at the top of the script. Launch time
counts from starting the process, so it includes loading the program and the
window appearing, which `QUIRE_STARTUP_BENCH` does not. Readers move different
distances per Page Down; the pictures in `$BENCH_OUT` show where each ended up.
Look at them before trusting the numbers.
