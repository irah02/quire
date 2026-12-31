//! What reads the text of scans, and fetching it the first time.
//!
//! Quire's own engine reads English. Its two model files, by Robert Knight
//! (github.com/robertknight/ocrs, CC BY-SA 4.0), are fetched once, when
//! someone first needs them. Tesseract reads the other languages, and English
//! too if it is there and the models aren't.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use pdfcraft_engine::ocr::{self, EngineChoice, Models, Ocr, OcrSettings};
use ripplet::command::CommandResult;
use ripplet::prelude::*;
use ripplet_update::{Download, Files, Need};
use serde_json::json;

use crate::doc::Doc;
use crate::jobs;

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

fn files(folder: &Path) -> Files {
    let files = FILES.iter().fold(jobs::files(), |files, f| {
        files.file(Download::new(f.address, f.size, f.sha256), folder.join(f.name))
    });
    #[cfg(test)]
    if let Some(from) = std::env::var_os("QUIRE_OCR") {
        return files.from_folder(from);
    }
    files
}

pub fn folder() -> Result<PathBuf, String> {
    Ok(crate::data_dir().ok_or("There is no folder for the text recognition files")?.join("ocr"))
}

/// Whether Quire's own engine can read: from the files it fetched, or ones
/// that whoever packaged it put beside it.
fn have_models() -> bool {
    folder().is_ok_and(|f| files(&f).are_here()) || Models::find().is_some()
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
            let need = Need::new(
                "ocr-offer",
                "Recognize Text",
                "To read text in scans and pictures, Quire needs two files.",
                files(&folder()?),
            )
            .label(LABEL)
            .more(
                "After that it works offline: your documents never leave this computer. It reads English; for \
                 other languages, install Tesseract.",
            );
            jobs::need(need, move || {
                // Its document may have been closed meanwhile.
                if doc.is_none_or(|doc| crate::doc::with_document(doc.id, |_| ()).is_some())
                    && let Err(e) = again(settings)
                {
                    toast::error(e);
                }
            })?;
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
    if let Some(models) = folder.filter(|f| files(f).are_here()).and_then(Models::in_dir) {
        ocr::install(Ocr::load(&models).map_err(|e| format!("Text recognition couldn't start: {e}"))?);
        *loaded = true;
    }
    Ok(())
}

const LABEL: &str = "Downloading text recognition";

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
                jobs::fetch(LABEL, files(&folder()?), || Ok(json!({ "downloaded": true })))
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
        assert_eq!(files(&folder).missing().bytes(), FILES[0].size + FILES[1].size);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
