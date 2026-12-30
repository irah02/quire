//! What reads the text of scans, and fetching it the first time.
//!
//! Quire's own engine reads English. Its two model files, by Robert Knight
//! (github.com/robertknight/ocrs, CC BY-SA 4.0), are fetched once, when
//! someone first needs them. Tesseract reads the other languages, and English
//! too if it is there and the models aren't.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use pdfcraft_engine::ocr::{self, EngineChoice, Models, Ocr, OcrSettings};
use ripplet::command::CommandResult;
use ripplet::gpui;
use ripplet::prelude::*;
use serde_json::json;

use crate::doc::{Doc, Workspace};
use crate::jobs::{self, Outcome};
use crate::view::use_theme;

struct File {
    name: &'static str,
    address: &'static str,
    size: u64,
    sha256: &'static str,
}

const FILES: [File; 2] = [
    File {
        name: ocr::DETECTION_MODEL,
        address: "https://ocrs-models.s3-accelerate.amazonaws.com/text-detection.onnx",
        size: 2_499_479,
        sha256: "a917b23dbd9524b465df7e922641b3ff2981623df4ded5a0234004ef2fee7cfe",
    },
    File {
        name: ocr::RECOGNITION_MODEL,
        address: "https://ocrs-models.s3-accelerate.amazonaws.com/text-recognition.onnx",
        size: 9_713_177,
        sha256: "86c145c2edb96c8caed5b1ebb8f44d706408922211451c309c625157dd6061c5",
    },
];

/// What was asked for before the files were here.
struct Wanted {
    doc: Option<Doc>,
    go: Box<dyn FnOnce() -> CommandResult>,
}

#[derive(Clone, Copy)]
struct Ui {
    ws: Workspace,
    offer: Signal<bool>,
}

thread_local! {
    static UI: std::cell::Cell<Option<Ui>> = const { std::cell::Cell::new(None) };
    static WANTED: RefCell<Option<Wanted>> = const { RefCell::new(None) };
}

/// Call once in the app's root component setup.
pub fn init(ws: Workspace) {
    let ui = Ui { ws, offer: signal(false) };
    UI.set(Some(ui));
    on_cleanup(|| {
        UI.set(None);
        WANTED.with(|w| w.borrow_mut().take());
    });
}

fn ui() -> Ui {
    UI.get().expect("ocr_files::init was called")
}

pub fn folder() -> Result<PathBuf, String> {
    Ok(crate::data_dir().ok_or("There is no folder for the text recognition files")?.join("ocr"))
}

/// Files get their name only once they are complete.
fn missing(folder: &Path) -> Vec<&'static File> {
    let there = |f: &File| std::fs::metadata(folder.join(f.name)).is_ok_and(|m| m.len() == f.size);
    FILES.iter().filter(|f| !there(f)).collect()
}

/// Whether Quire's own engine can read: from the files it fetched, or ones
/// that whoever packaged it put beside it.
fn have_models() -> bool {
    folder().is_ok_and(|f| missing(&f).is_empty()) || Models::find().is_some()
}

fn have_tesseract() -> bool {
    #[cfg(test)]
    if let Some(there) = tests::TESSERACT.get() {
        return there;
    }
    ocr::tesseract_program_path(None).is_some()
}

/// Which engine reads `language`, if one can.
#[derive(Debug, PartialEq)]
enum Reads {
    With(EngineChoice),
    /// Quire's own engine could, once its files are here.
    NeedsFiles,
}

fn choose(engine: EngineChoice, language: &str, models: bool, tesseract: bool) -> Result<Reads, String> {
    let english = language.eq_ignore_ascii_case("en");
    match engine {
        EngineChoice::Tesseract if tesseract => Ok(Reads::With(engine)),
        EngineChoice::Tesseract => {
            Err("Tesseract isn't installed on this computer. Install it, or choose the built-in engine for English"
                .into())
        }
        EngineChoice::Ocrs if !english => {
            Err("The built-in engine reads English only. Choose Tesseract for other languages".into())
        }
        EngineChoice::Auto if !english && tesseract => Ok(Reads::With(EngineChoice::Tesseract)),
        EngineChoice::Auto if !english => {
            Err("Quire reads English by itself. For other languages, install Tesseract with their language data"
                .into())
        }
        _ if models => Ok(Reads::With(engine)),
        EngineChoice::Auto if tesseract => Ok(Reads::With(EngineChoice::Tesseract)),
        _ => Ok(Reads::NeedsFiles),
    }
}

/// The settings to read with, or `None` if the files have to be fetched
/// first: Quire asks, and then calls `again`.
pub fn ready(
    mut settings: OcrSettings,
    doc: Option<Doc>,
    again: impl FnOnce(OcrSettings) -> CommandResult + 'static,
) -> Result<Option<OcrSettings>, String> {
    match choose(settings.engine, &settings.language, have_models(), have_tesseract())? {
        Reads::With(engine) => {
            if engine != settings.engine {
                settings.strategy = engine.default_strategy();
            }
            settings.engine = engine;
            Ok(Some(settings))
        }
        Reads::NeedsFiles if command::from_automation() => {
            Err("The text recognition files aren't here yet: run ocr.download first".into())
        }
        Reads::NeedsFiles => {
            WANTED.with(|w| *w.borrow_mut() = Some(Wanted { doc, go: Box::new(move || again(settings)) }));
            ui().offer.set(true);
            Ok(None)
        }
    }
}

/// Has the engine use the fetched files. Slow the first time: call it where
/// the reading is done.
pub fn load(folder: Option<&Path>) -> Result<(), String> {
    static LOADED: Mutex<bool> = Mutex::new(false);
    let mut loaded = LOADED.lock().unwrap_or_else(|e| e.into_inner());
    if *loaded {
        return Ok(());
    }
    if let Some(models) = folder.filter(|f| missing(f).is_empty()).and_then(Models::in_dir) {
        ocr::install(Ocr::load(&models).map_err(|e| format!("Text recognition couldn't start: {e}"))?);
        *loaded = true;
    }
    Ok(())
}

/// Asks before the files are fetched.
pub fn dialog() -> AnyElement {
    crate::view::dialog(ui().offer, "Recognize Text", offer).into_any_element()
}

fn offer() -> impl IntoElement {
    let t = use_theme();
    let open = ui().offer;
    let size = FILES.iter().map(|f| f.size).sum::<u64>().div_ceil(1_000_000);
    div()
        .w(px(440.))
        .flex()
        .flex_col()
        .gap_3()
        .child(div().text_size(t.scaled(13.)).child(gpui::text!(format!(
            "To read text in scans and pictures, Quire needs two files. They have to be downloaded once, {size} MB."
        ))))
        .child(div().text_size(t.scaled(13.)).text_color(t.muted).child(gpui::text!(
            "After that it works offline: your documents never leave this computer. It reads English; for other \
             languages, install Tesseract."
        )))
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    ui::button("ocr-offer-no", "Not Now", ui::Variant::Ghost)
                        .on_click(move |_, _, _| open.set(false)),
                )
                .child(ui::button("ocr-offer-yes", "Download", ui::Variant::Primary).on_click(
                    move |_, _, _| {
                        open.set(false);
                        if let Err(e) = download() {
                            toast::error(e);
                        }
                    },
                )),
        )
}

/// Fetches what is missing, then does what was asked for.
fn download() -> CommandResult {
    let folder = folder()?;
    #[cfg(test)]
    if let Some(from) = std::env::var_os("QUIRE_OCR") {
        std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
        for f in &FILES {
            std::fs::copy(Path::new(&from).join(f.name), folder.join(f.name)).map_err(|e| e.to_string())?;
        }
        return go_on();
    }
    crate::outside_the_app()?;
    jobs::run(
        "Downloading text recognition",
        move |ctx| {
            let files = missing(&folder);
            let all = files.iter().map(|f| f.size).sum::<u64>().max(1) as f32;
            let mut before = 0.;
            for f in files {
                let file = ripplet_update::Download::new(f.address, f.size, f.sha256);
                file.fetch(concat!("Quire/", env!("CARGO_PKG_VERSION")), &folder.join(f.name), |done| {
                    ctx.progress((before + done * f.size as f32) / all);
                    !ctx.cancelled()
                })
                .map_err(|e| if ctx.cancelled() { jobs::CANCELLED.to_string() } else { e })?;
                before += f.size as f32;
            }
            Ok(Outcome { value: json!({ "downloaded": true }), open: None, toast: None })
        },
        |result| {
            let value = result?.value;
            go_on()?;
            Ok(value)
        },
    )
}

fn go_on() -> CommandResult {
    let Some(wanted) = WANTED.with(|w| w.borrow_mut().take()) else { return Ok(json!({})) };
    // Its document may have been closed meanwhile.
    let open = |doc: Doc| ui().ws.docs.with_untracked(|d| d.iter().any(|d| d.id == doc.id));
    if wanted.doc.is_none_or(open) { (wanted.go)() } else { Ok(json!({})) }
}

pub fn register_commands() {
    command::register(
        Command::new("ocr.download", "Download Text Recognition")
            .category("Scan & OCR")
            .description("Fetch the files Quire reads scans with, so that it works offline")
            .run_with(|_| {
                if have_models() {
                    toast::info("Text recognition is already here");
                    return Ok(json!({ "downloaded": false }));
                }
                WANTED.with(|w| w.borrow_mut().take());
                download()
            }),
    );
}

#[cfg(test)]
pub mod tests {
    use super::*;

    thread_local! {
        /// Stands in for whether Tesseract is installed.
        pub static TESSERACT: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    }

    #[test]
    fn the_engine_is_one_that_can_read_the_language() {
        use EngineChoice::{Auto, Ocrs, Tesseract};
        let (yes, no) = (true, false);
        assert_eq!(choose(Auto, "en", yes, no), Ok(Reads::With(Auto)));
        assert_eq!(choose(Auto, "en", no, yes), Ok(Reads::With(Tesseract)), "no question asked");
        assert_eq!(choose(Auto, "en", no, no), Ok(Reads::NeedsFiles));
        assert_eq!(choose(Ocrs, "en", no, yes), Ok(Reads::NeedsFiles));
        assert_eq!(choose(Auto, "de", yes, yes), Ok(Reads::With(Tesseract)), "not the one for English");
        assert!(choose(Auto, "de", yes, no).unwrap_err().contains("install Tesseract"));
        assert!(choose(Ocrs, "de", yes, yes).is_err() && choose(Tesseract, "en", yes, no).is_err());
    }

    #[test]
    fn a_file_that_is_not_whole_is_missing() {
        let folder = std::env::temp_dir().join(format!("quire-ocr-files-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(FILES[0].name), b"half").unwrap();
        assert_eq!(missing(&folder).len(), 2);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
