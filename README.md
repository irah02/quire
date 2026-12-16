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
* **Smooth zoom and scroll.** Ctrl+scroll zooms around the pointer. Fit width, fit page,
  actual size and zoom steps keep the page you were reading in view when the window resizes.
* **Find.** Ctrl+F searches the whole document as you type. Text is extracted on a background
  thread, every match is highlighted and the current one is scrolled into view. Match case and
  whole words are options.
* **Sidebar.** Page thumbnails in a virtualized list (each row as tall as its page, with
  multi-select), the bookmark outline, and document properties. Its width and the open
  panel are remembered.
* **Tabs.** Open several documents at once, each with its own zoom, position and undo history.
* **Commands everywhere.** Every action is a command, so it has a shortcut, a menu item and an
  entry in the command palette (Ctrl+Shift+P). Commands can also run from the command line or
  over automation:

  ```sh
  quire report.pdf --run go.page '{"page": 4}'
  quire report.pdf --run find.search '{"query": "revenue"}'   # prints the matches as JSON
  ```

Quire is young: organizing pages (rotate, reorder, delete, extract), annotations and forms are
next. The engine already supports them.

## Download

Prebuilt binaries are on the [releases page](https://github.com/irah02/quire/releases):

* **Windows**: `Quire-windows-x86_64.zip`, then run `quire.exe`.
* **macOS** (Apple Silicon and Intel): `Quire-macos-universal.zip`. The app isn't notarized by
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
seconds. `samples/` holds two small PDFs made for trying Quire, with their HTML sources.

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
* `src/sidebar.rs` and `src/find.rs` hold the sidebar and find. `src/commands.rs` holds every
  command.

## Credits and license

The PDF engine is the `pdfcraft-engine` and `pdfcraft-render` crates from
[PdfCraft](https://github.com/storytold/pdfcraft), used under MIT OR Apache-2.0. Quire is an
independent app with its own interface, and the PdfCraft project does not maintain or endorse it.

Quire is licensed under either of [Apache License 2.0](LICENSE-APACHE) or
[MIT License](LICENSE-MIT), at your option.
