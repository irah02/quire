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

`startup.py` and `scroll.py` drive any reader from outside, so the same
input reaches each app. They need Linux with Hyprland (window placement),
`grim` (screen samples) and `ydotool` (input). Each run uses a throwaway
profile; nothing of yours is read or written.

```sh
python3 bench/startup.py quire    big.pdf quire
python3 bench/startup.py pdfcraft big.pdf pdfcraft
KEYS=1 NOTCHES=30 GAP=0.2 python3 bench/scroll.py quire    big.pdf quire
KEYS=1 NOTCHES=30 GAP=0.2 python3 bench/scroll.py pdfcraft big.pdf pdfcraft
```

`startup.py` counts from launching the process until a page with text is on
screen, so it includes loading the program and the window appearing, which
`QUIRE_STARTUP_BENCH` does not. Use Page Down (`KEYS=1`) to compare
scrolling: readers move different distances per wheel notch, and some speed
up when notches come quickly, so wheel input doesn't cover the same pages.
Check where each app ended up in the screenshot `scroll.py` leaves.
