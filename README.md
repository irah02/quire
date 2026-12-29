# Quire

A fast, native PDF reader and workbench for the desktop, built with
[Ripplet](https://github.com/irah02/ripplet) (a reactive framework for
[GPUI](https://www.gpui.rs)) on top of the PdfCraft rendering and editing engine.

| | |
|---|---|
| ![Find in document](docs/find.png) | ![Pages of mixed sizes](docs/mixed-sizes.png) |

## Features

* **Pixel-exact pages.** Each page is rendered at exactly as many device pixels as it covers on
  screen and placed on the pixel grid, so text stays as sharp as the PDF allows at any zoom and
  display scale. Pages render on the engine's thread pool. Pages you have scrolled past are
  never rendered, and a page at the previous zoom fills in while the sharp one renders.
* **Smooth zoom and scroll.** Ctrl+scroll, a touchpad pinch or the status bar's zoom slider
  zoom around the pointer, and Ctrl with + and − (main or keypad) steps the zoom. While the zoom
  changes, pages show their nearest rendered size and sharpen once it holds still. Fit width,
  fit page, actual size and zoom steps keep the page you were reading in view.
* **Fast, measured.** On a ~1280-page text PDF and a 144 Hz laptop panel: 140 fps while scrolling
  or zooming continuously with no blank pages, about 30 ms to show a page far away, under 1 ms of
  CPU per frame. See [Performance](#performance) for how this compares and how to reproduce it.
* **Tools at hand.** A floating tool strip beside the page switches between select, hand,
  comment, fill & sign, edit text and redact, with undo and redo below. Select text and a bar
  offers highlight, underline, strike-out, squiggle, comment, copy, redact and find
  (Ctrl+Alt+H / U / S / M); select a comment and it offers colours, edit, reply and delete.
  Comments, signatures and shapes move by dragging and resize by their handles.
* **Comments and markup.** Notes, highlights, underlines, strike-outs, shapes, lines, arrows,
  clouds, free text, callouts, ink and attachments, threaded replies and statuses. The eraser
  rubs out ink and removes the highlights it crosses.
* **Scan & OCR, compare, standards, export.** Recognize text in scanned pages (searchable or
  editable), compare two versions of a document word by word and visually, check and convert to
  PDF/A, and export to Word, PowerPoint, HTML, RTF, text or images.
* **Forms.** Fill forms, detect blank fields in a flat document, and author fields by hand.
* **Find.** Ctrl+F searches the whole document as you type. Text is extracted on a background
  thread, every match is highlighted and the current one is scrolled into view. Match case and
  whole words are options.
* **Sidebar.** Page thumbnails in a virtualized list (each row as tall as its page, with
  multi-select), the bookmark outline, and document properties. Its width and the open
  panel are remembered.
* **Links that peek.** Rest on a link to see the page it leads to; click to go there, and
  Previous View brings you back. Each file reopens where you left off,
  in the layout you read it in.
* **Carry comments over.** Got a new version of a document? Tools → Carry Over Comments moves
  the old version's comments to the same words. It shows you the unsure ones one by one, with
  a picture of the likely spot.
* **Research board.** Ctrl+Shift+B opens a canvas beside the document. Drag passages onto it from
  any PDF, add areas of pages as pictures, and write notes of your own; arrange, colour and tidy
  them up. Each card's source leads back to where you read it. Keep as many boards as you like.
* **Updates itself.** Quire looks for a new version once a day, says what's new, and installs it when
  you agree, after checking its signature. Help → Check for Updates Automatically turns that off;
  it is the only thing Quire goes online for by itself.
* **Organize pages.** Ctrl+Shift+O opens a virtualized grid of page thumbnails with a toolbar,
  click/Ctrl-click/Shift-click selection, keyboard navigation and drag reordering. Rotate,
  delete, insert blank pages or pages from another PDF, duplicate, reverse and move pages;
  every edit is undoable and Undo/Redo in the Edit menu name the step.
* **Tabs.** Open several documents at once, each with its own zoom, position and undo history.
* **Home screen.** With no document open, Quire shows its mark, a big Open button, recent files
  (with their last-opened times and missing files greyed out) and an All Tools catalogue of every
  command grouped by category. Drop PDFs onto the window or page view to open them.
* **Fill & Sign.** Type text onto a page, place checkmarks, crosses, dots, lines and today's
  date, and sign or initial with a drawn or typed signature saved in the app's data folder and
  reusable across documents. The Signature and Protect menus expose every tool, and the toolbar
  shows the saved signature and initials for change or removal.
* **Password protection.** Protect a document with open and permissions passwords, choose
  encryption (AES-256, AES-128, RC4-128 or RC4-40), printing, changes, copying and accessibility
  permissions, unlock a restricted document with its owner password, remove security and inspect
  Security properties. Protection is applied by the engine when the document is saved.
* **Menus and tools.** File ▸ Open Recent lists the recent files; every command appears with its
  shortcut in the menus, the palette and the All Tools catalogue.
* **Commands everywhere.** Every action is a command, so it has a shortcut, a menu item and an
  entry in the command palette (Ctrl+Shift+P). Commands can also run from the command line or
  over automation:

  ```sh
  quire report.pdf --run go.page '{"page": 4}'
  quire report.pdf --run find.search '{"query": "revenue"}'   # prints the matches as JSON
  ```

Quire is young; more of the engine's capabilities are still to come.

## Performance

Measured on one machine (Linux, Hyprland, 144 Hz laptop panel) with the same ~1280-page text
PDF, window size and input for each app. Numbers will differ on yours; `bench/` has the scripts
and `bench/README.md` the steps.

| | Quire 0.2.0 | PdfCraft 0.23.2 | Okular |
|---|---|---|---|
| Launch to a page with text on screen | 0.36–0.38 s | 0.31–0.33 s (1.7 s in 2 of 7 launches) | 0.31–0.34 s |
| Memory after opening (PSS) | 160 MB | 290–320 MB | 125 MB |
| 30 × Page Down: CPU used / page reached | 1.1 s / page 31 | 1.5 s / page 17 | – |
| Blank pages seen while scrolling | 0 | 0 | – |

Launch time here counts everything from starting the process. Quire's own
`QUIRE_STARTUP_BENCH`, which starts counting once `main` runs, reports about 200 ms to the first
complete frame. PdfCraft's Page Down moves one screen rather than one page, so it covered fewer
pages for its CPU time. These are measurements of three runs or more, not a controlled study.

## Download

Prebuilt binaries are on the [releases page](https://github.com/irah02/quire/releases):

* **Windows**: `Quire-windows-x86_64.zip`, then run `quire.exe`.
* **macOS** (Apple Silicon: M1 and later; Intel Macs aren't supported):
  `Quire-macos-apple-silicon.zip`. The app isn't notarized by
  Apple, so macOS blocks it the first time. Move `Quire.app` to Applications and try to open it,
  then go to **System Settings → Privacy & Security** and click **Open Anyway**. Or run
  `xattr -dr com.apple.quarantine /Applications/Quire.app` once (this also fixes a "damaged"
  message).
* **Linux**: `Quire-linux-x86_64.AppImage`: `chmod +x` it and run it.

## Build

Quire needs Rust 1.100 or later and, on Linux, the usual GPUI dependencies (Wayland or X11,
Vulkan, fontconfig, xkbcommon).

```sh
git clone https://github.com/irah02/quire && cd quire
cargo run --release -- samples/field-guide.pdf
```

The first build compiles the PDF engine and takes several minutes; after that, builds take
seconds. `samples/` holds small PDFs made for trying Quire and for its tests (comments, forms,
layers, attachments, bookmarks, encryption, a scan, two versions to compare, pages of mixed
sizes), most with the HTML they were printed from.

To build against a local checkout of Ripplet instead of GitHub, create `.cargo/config.toml`:

```toml
[patch."https://github.com/irah02/ripplet"]
ripplet = { path = "../ripplet/crates/ripplet" }
```

## How it's built

* `src/doc.rs` mirrors each engine document into Ripplet signals (pages, outline, dirty state,
  undo, scroll, zoom, selection), so views update when exactly the state they read changes.
* `src/pages.rs` is the page image cache. It is built on Ripplet's `paint::AsyncImages`, which
  handles stand-in images while sharp ones render and a GPU memory budget. Quire adds the
  engine's render queues.
* `src/viewer.rs` lays out and paints the page view on a GPUI canvas.
* `src/sidebar.rs`, `src/find.rs` and `src/organize.rs` hold the sidebar, find and the page
  organizer. `src/commands.rs` holds every command.

## Credits and license

The PDF engine is the `pdfcraft-engine` and `pdfcraft-render` crates from
[PdfCraft](https://github.com/storytold/pdfcraft), used under MIT OR Apache-2.0. Quire is an
independent app with its own interface, and the PdfCraft project does not maintain or endorse it.

The interface is set in [Instrument Sans](https://github.com/Instrument/instrument-sans), under the
[SIL Open Font License](assets/fonts/OFL.txt).

Quire is licensed under either of [Apache License 2.0](LICENSE-APACHE) or
[MIT License](LICENSE-MIT), at your option.
