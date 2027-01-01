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
* **Smooth zoom and scroll.** Ctrl+scroll or a touchpad pinch zooms around the pointer, and Ctrl with + and − (main or keypad) steps the zoom. While the zoom
  changes, pages show their nearest rendered size and sharpen once it holds still. Fit width,
  fit page, actual size and zoom steps keep the page you were reading in view.
* **Fast, measured.** On a 1276-page text PDF: no blank pages while scrolling
  or zooming continuously, about 50 ms to show a page far away, under 1 ms of
  CPU per frame. See [Performance](#performance) for how this compares and how to reproduce it.
* **Tools at hand.** A dock below the page switches between select, hand, comment, fill &
  sign, edit text and redact, with undo and redo beside them. It slides away while you scroll. Select text and a bar
  offers highlight, underline, strike-out, squiggle, comment, copy, redact and find
  (Ctrl+Alt+H / U / S / M); select a comment and it offers colours, edit, reply and delete.
  Comments, signatures and shapes move by dragging and resize by their handles.
* **Comments and markup.** Notes, highlights, underlines, strike-outs, shapes, lines, arrows,
  clouds, free text, callouts, ink and attachments, threaded replies and statuses. The eraser
  rubs out ink and removes the highlights it crosses.
* **Read Aloud.** A natural voice reads to you and marks each word as you hear it; click a word to go on
  from there. It runs on your own computer, after one download that Quire asks about first. English only.
* **Edit pages.** Change the text and pictures that are already there, find and replace, and add text, pictures,
  links, watermarks, backgrounds, headers, footers, page numbers and Bates numbers.
* **Redact.** Mark text, areas or whole pages, or search for what to remove. Applying it takes the content out of the
  file rather than covering it. Sanitize removes hidden information such as metadata, scripts and attachments.
* **Sign and check signatures.** Sign or certify with a digital ID, and see whether the signatures in a document are
  valid and what changed since.
* **Measure.** Distances, perimeters and areas at the drawing's scale, snapping to its lines, with CSV export.
* **Accessible PDFs.** Check a document for accessibility, tag it automatically and describe its pictures.
* **Do it to many files.** Combine and split documents, and run a series of steps over a folder of them with the Action
  Wizard.
* **Scan & OCR, compare, standards, export.** Recognize text in scanned pages (searchable or
  editable), compare two versions of a document word by word and visually, check and convert to
  PDF/A, and export to Word, PowerPoint, HTML, RTF, text or images.
* **Forms.** Fill forms with the mouse or the keyboard, detect blank fields in a flat document, and author
  fields by hand. Press a signature field to sign it. Buttons work, and a switch in Preferences turns the scripts in documents off.
* **Screen readers.** They read the document as well as the buttons: headings, lists, tables and picture
  descriptions where the PDF has them, and paragraphs in reading order where it doesn't.
* **Many languages.** Add text, comments and form answers in Arabic, Hindi, Chinese, Japanese, Korean, Thai and other
  scripts. Quire writes Latin, Greek and Cyrillic by itself, and asks once before it downloads the font for another.
* **Printing.** Choose a printer, both sides, black and white, and fit pages to its paper.
* **Find.** Ctrl+F searches the whole document as you type. Text is extracted on a background
  thread, every match is highlighted and the current one is scrolled into view. Match case and
  whole words are options.
* **Sidebar.** Page thumbnails in a virtualized list (each row as tall as its page, with
  multi-select), the bookmark outline, and document properties. The
  pictures are as big as the panel is wide. Its width and the open panel are remembered.
* **Links that peek.** Rest on a link to see the page it leads to; click to go there, and
  Previous View brings you back. Each file reopens where you left off,
  in the layout you read it in.
* **Carry comments over.** Got a new version of a document? Tools → Carry Over Comments moves
  the old version's comments to the same words. It shows you the unsure ones one by one, with
  a picture of the likely spot.
* **Research board.** The Board button (Ctrl+Shift+B) opens a canvas beside the document. Drag passages onto it from
  any PDF, add areas of pages as pictures, and write notes of your own; arrange, colour and tidy
  them up. Each card's source leads back to where you read it. Keep as many boards as you like.
* **Updates itself.** Quire looks for a new version once a day, says what's new, and installs it when
  you agree, after checking its signature. Help → Check for Updates Automatically turns that off;
  it is the only thing Quire goes online for by itself. The voice (174 MB), the files for recognizing
  text (12 MB) and further fonts are downloaded once, when you first need them and say yes.
* **Organize pages.** Ctrl+Shift+O opens a virtualized grid of page thumbnails with a toolbar,
  click/Ctrl-click/Shift-click selection, keyboard navigation and drag reordering. Rotate,
  delete, insert blank pages or pages from another PDF, duplicate, reverse and move pages;
  every edit is undoable and Undo/Redo in the Edit menu name the step.
* **Your colour.** Dark and light themes, eight accent colours in View ▸ Accent Colour, and any
  other in Preferences.
* **Tabs.** Open several documents at once, each with its own zoom, position and undo history.
* **Home screen.** With no document open, Quire shows an Open button, the first page of your
  recent files (missing ones greyed out) and an All Tools catalogue of every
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

  `quire --mcp` offers the same commands to an AI agent as an MCP server.

### What it can't do yet

* A paragraph that is already on a page can be changed to Latin, Greek, Cyrillic, Chinese, Japanese, Korean, Hebrew
  or Thai text, but not to Arabic, Hindi and the other scripts whose letters join. Those can be added as new text, and
  written in forms and comments.
* Read Aloud speaks English only. Recognizing text in other languages than English needs
  [Tesseract](https://github.com/tesseract-ocr/tesseract).
* Opening Word, Excel and PowerPoint files needs [LibreOffice](https://www.libreoffice.org).
* Printing has been tested with a stand-in for a printer, not with many real ones. There is no print preview and no
  booklet printing. On Linux it needs CUPS (`lp`).
* Redaction refuses a few files with content it can't clean safely, and says so, instead of leaving something behind.
* On pages turned by 90, 180 or 270 degrees, callouts and Replace Text are refused, with the reason: the engine draws
  them sideways or upside down there. Fixes are proposed to the engine for
  [callouts](https://github.com/storytold/pdfcraft/pull/5354) and [Replace Text](https://github.com/storytold/pdfcraft/pull/10777), and Quire will allow both once it has them.
* An eraser stroke through the empty part of a drawing erases nothing but still adds an "Erase" step to Undo. We have
  [sent the engine a fix](https://github.com/storytold/pdfcraft/pull/11920).
* Quire is developed on Linux. On macOS and Windows, automated tests check every change; if something looks wrong
  there, please [open an issue](https://github.com/irah02/quire/issues).

[docs/FEATURES.md](docs/FEATURES.md) compares it with PdfCraft command by command.

## Performance

Measured in December 2026 on one Linux computer, with the same 1276-page text PDF, window size and
input for each app. Numbers will differ on yours; `bench/` has the script.

| | Quire 0.6.0 | PdfCraft 0.23.2 | Okular 26.08.3 |
|---|---|---|---|
| Made for | editing | editing | viewing |
| Launch to a page with text on screen | 0.32 s | 0.31 s | 0.19 s |
| Jump to the last page | 0.06 s | 0.09 s | 0.07 s (0.03–0.25) |
| Memory after opening (PSS) | 180 MB | 273 MB | 123 MB |
| 30 × Page Down: CPU used / page reached | 1.1 s / page 31 | 1.7 s / page 21 | 0.7 s / page 15 |
| Blank pages seen while scrolling | 0 | 0 | 0 |

Quire and PdfCraft are full editors. Okular is a viewer: it adds comments, fills in forms and signs, but
it isn't made for changing a PDF's text or pages. It is the lightest and the first on screen. It glides to
a far page instead of jumping, so its time varies. In PdfCraft and Okular, Page Down moves one screen rather
than one page, so they covered fewer pages for their CPU time. Launch times are for the packaged apps (Quire's AppImage) with warm
caches, from 24 launches each, to within 20 ms. The other rows are medians of five runs.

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
Vulkan, fontconfig, xkbcommon) and ALSA for sound.

```sh
git clone https://github.com/irah02/quire && cd quire
cargo run --release -- samples/field-guide.pdf
```

The first build compiles the PDF engine and takes several minutes; after that, builds take
seconds. `samples/` holds small PDFs made for trying Quire and for its tests (comments, forms,
layers, attachments, bookmarks, encryption, a scan, two versions to compare, pages of mixed
sizes), most with the HTML they were printed from.

To build against a local checkout of Ripplet instead of the released one, create `.cargo/config.toml`:

```toml
[patch.crates-io]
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

Read Aloud speaks with [Kokoro](https://huggingface.co/hexgrad/Kokoro-82M) (Apache-2.0), and knows how words are
said from [Misaki](https://github.com/hexgrad/misaki) (Apache-2.0) and
[voice-g2p](https://github.com/rgbkrk/voicers) (MIT); see [`voice/`](voice/README.md).

Text in other scripts is written with the [Noto](https://fonts.google.com/noto) fonts, under the SIL Open Font License.
Each is downloaded when its script is first written. `vendor/pdfcraft-fonts` is the engine's font crate with a small
change of ours for that.

Recognize Text reads with [ocrs](https://github.com/robertknight/ocrs) by Robert Knight; its models (CC BY-SA 4.0) are
downloaded when they are first needed.

Quire is licensed under either of [Apache License 2.0](LICENSE-APACHE) or
[MIT License](LICENSE-MIT), at your option.
