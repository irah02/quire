//! Fonts for the scripts that the ones in every PDF app don't have, and
//! fetching them the first time.
//!
//! What Quire writes on a page has to be drawn with a font it may put into
//! the file. Latin, Greek and Cyrillic letters are built in. The others are
//! Noto fonts (SIL Open Font License), each fetched once, when someone first
//! writes in its script. Only the shapes of the characters used go into the
//! PDF.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use pdfcraft_engine::Edit;
use pdfcraft_fonts::EmbeddedFace;
use ripplet::command::{CommandResult, Param, ParamKind};
use ripplet::gpui;
use ripplet::prelude::*;
use serde_json::json;

use crate::doc::{Doc, Workspace, with_document};
use crate::jobs::{self, Outcome};
use crate::view::use_theme;

struct Font {
    /// What it writes, as people call it.
    writes: &'static str,
    family: &'static str,
    /// The scripts' ISO 15924 names, by which the engine finds it.
    scripts: &'static [&'static str],
    /// From the first to the last of each block.
    characters: &'static [(u32, u32)],
    /// Whether text that is already on a page can be changed to it, too. The
    /// others can be added, not put into an existing paragraph.
    in_paragraphs: bool,
    folder: &'static str,
    file: &'static str,
    size: u64,
    sha256: &'static str,
}

/// Where the fonts are: these copies never change.
const CRAFT: &str =
    "https://raw.githubusercontent.com/storytold/craft-fonts/b076417b5880bd4154bd22f00695b1d28c6bea83/fonts/";
const GOOGLE: &str =
    "https://raw.githubusercontent.com/google/fonts/8b0a1d0f5983c89bc2b93f1b5fb55f9e252744b5/ofl/";

/// The engine writes the others through its way of writing Thai, and wants a
/// font for that: the first comes with each.
const FONTS: [Font; 19] = [
    Font {
        writes: "Thai",
        family: "Noto Sans Thai",
        scripts: &["Thai"],
        characters: &[(0x0E00, 0x0E7F)],
        in_paragraphs: true,
        folder: "noto-sans-thai",
        file: "NotoSansThai.ttf",
        size: 218_652,
        sha256: "5a1c559bb539583c8a1fd99d1c5b9491e5e14478c9cd2bd0970d5c3096cc9ef8",
    },
    Font {
        writes: "Chinese, Japanese and Korean",
        family: "Noto Sans CJK SC",
        scripts: &["Jpan", "Hans", "Hant", "Hani", "Hang", "Kore", "Latn"],
        characters: &[
            (0x1100, 0x11FF),
            (0x2E80, 0x31FF),
            (0x3200, 0x9FFF),
            (0xA960, 0xA97F),
            (0xAC00, 0xD7FF),
            (0xF900, 0xFAFF),
            (0xFE30, 0xFE4F),
            (0xFF00, 0xFFEF),
            (0x20000, 0x3FFFF),
        ],
        in_paragraphs: true,
        folder: "noto-sans-cjk-sc",
        file: "NotoSansCJKsc-Regular.otf",
        size: 16_437_364,
        sha256: "2c76254f6fc379fddfce0a7e84fb5385bb135d3e399294f6eeb6680d0365b74b",
    },
    Font {
        writes: "Arabic, Persian and Urdu",
        family: "Noto Sans Arabic",
        scripts: &["Arab"],
        characters: &[
            (0x0600, 0x06FF),
            (0x0750, 0x077F),
            (0x0870, 0x08FF),
            (0xFB50, 0xFDFF),
            (0xFE70, 0xFEFC),
        ],
        in_paragraphs: false,
        folder: "noto-sans-arabic",
        file: "NotoSansArabic.ttf",
        size: 844_676,
        sha256: "63111b5b2e074dd48cc67692e0a2726d86ee94c1c37fe8598257b7b4e87e869e",
    },
    Font {
        writes: "Hebrew",
        family: "Noto Sans Hebrew",
        scripts: &["Hebr"],
        characters: &[(0x0590, 0x05FF), (0xFB1D, 0xFB4F)],
        in_paragraphs: true,
        folder: "noto-sans-hebrew",
        file: "NotoSansHebrew-Regular.ttf",
        size: 66_156,
        sha256: "671951828bd5c95db818e5bb12dcea2d0c0dda00311888522be061ee6835125e",
    },
    Font {
        writes: "Hindi, Marathi and Nepali",
        family: "Noto Sans Devanagari",
        scripts: &["Deva"],
        characters: &[(0x0900, 0x097F), (0xA8E0, 0xA8FF)],
        in_paragraphs: false,
        folder: "noto-sans-devanagari",
        file: "NotoSansDevanagari-Regular.ttf",
        size: 277_680,
        sha256: "573e525d9f4923d34645fe752475419f45f8dec5a8e43f3e83c5c5f43d1f2ff9",
    },
    Font {
        writes: "Bengali",
        family: "Noto Sans Bengali",
        scripts: &["Beng"],
        characters: &[(0x0980, 0x09FF)],
        in_paragraphs: false,
        folder: "notosansbengali",
        file: "NotoSansBengali%5Bwdth,wght%5D.ttf",
        size: 463_668,
        sha256: "dcd42978094e584a849c84a51450eeac40c8826057d566ea6d4b9627a403a05a",
    },
    Font {
        writes: "Tamil",
        family: "Noto Sans Tamil",
        scripts: &["Taml"],
        characters: &[(0x0B80, 0x0BFF)],
        in_paragraphs: false,
        folder: "notosanstamil",
        file: "NotoSansTamil%5Bwdth,wght%5D.ttf",
        size: 340_668,
        sha256: "aa3a9b321f4b0bb2c40203ffbde9af89713227866e0e13f76e5b9eeea727cf88",
    },
    Font {
        writes: "Telugu",
        family: "Noto Sans Telugu",
        scripts: &["Telu"],
        characters: &[(0x0C00, 0x0C7F)],
        in_paragraphs: false,
        folder: "notosanstelugu",
        file: "NotoSansTelugu%5Bwdth,wght%5D.ttf",
        size: 888_808,
        sha256: "e618af7bf999df192ed4f388eba2e563f2b5015034e9cbb317b5bd793bd7334d",
    },
    Font {
        writes: "Kannada",
        family: "Noto Sans Kannada",
        scripts: &["Knda"],
        characters: &[(0x0C80, 0x0CFF)],
        in_paragraphs: false,
        folder: "notosanskannada",
        file: "NotoSansKannada%5Bwdth,wght%5D.ttf",
        size: 641_372,
        sha256: "cca4f3b3a8cb12fb261f1b43baf5d2f7f59d90fe123d41f0065ed3a183997ec9",
    },
    Font {
        writes: "Malayalam",
        family: "Noto Sans Malayalam",
        scripts: &["Mlym"],
        characters: &[(0x0D00, 0x0D7F)],
        in_paragraphs: false,
        folder: "notosansmalayalam",
        file: "NotoSansMalayalam%5Bwdth,wght%5D.ttf",
        size: 504_204,
        sha256: "312e0e7c3cc15fa09eb42a8f749eeb246b593ed420e3c81aafe8d910c3a6fb56",
    },
    Font {
        writes: "Gujarati",
        family: "Noto Sans Gujarati",
        scripts: &["Gujr"],
        characters: &[(0x0A80, 0x0AFF)],
        in_paragraphs: false,
        folder: "notosansgujarati",
        file: "NotoSansGujarati%5Bwdth,wght%5D.ttf",
        size: 672_904,
        sha256: "9901d8552f1dd5d2c50dbd4caa6f6e174e74e8264f06594ab259ae6e7b1ac428",
    },
    Font {
        writes: "Punjabi",
        family: "Noto Sans Gurmukhi",
        scripts: &["Guru"],
        characters: &[(0x0A00, 0x0A7F)],
        in_paragraphs: false,
        folder: "notosansgurmukhi",
        file: "NotoSansGurmukhi%5Bwdth,wght%5D.ttf",
        size: 268_608,
        sha256: "1e6f728fa620e566f842d81e220265813faa12771214765d289c98e035adc5f2",
    },
    Font {
        writes: "Sinhala",
        family: "Noto Sans Sinhala",
        scripts: &["Sinh"],
        characters: &[(0x0D80, 0x0DFF)],
        in_paragraphs: false,
        folder: "notosanssinhala",
        file: "NotoSansSinhala%5Bwdth,wght%5D.ttf",
        size: 1_181_956,
        sha256: "9bd93e407a278075be403324063bc94a7e306c44de4df81214e932330c22eecf",
    },
    Font {
        writes: "Burmese",
        family: "Noto Sans Myanmar",
        scripts: &["Mymr"],
        characters: &[(0x1000, 0x109F)],
        in_paragraphs: false,
        folder: "notosansmyanmar",
        file: "NotoSansMyanmar%5Bwdth,wght%5D.ttf",
        size: 784_832,
        sha256: "7abbbfbe2514105d7ce94937aee3feb2ba89b73a256c8b77b5866bd9b83e32ec",
    },
    Font {
        writes: "Khmer",
        family: "Noto Sans Khmer",
        scripts: &["Khmr"],
        characters: &[(0x1780, 0x17FF)],
        in_paragraphs: false,
        folder: "notosanskhmer",
        file: "NotoSansKhmer%5Bwdth,wght%5D.ttf",
        size: 359_788,
        sha256: "f37a8431a0c5d5ed2f81a767417546aca576a81fb7eff9c924d46aecf828f2ca",
    },
    Font {
        writes: "Lao",
        family: "Noto Sans Lao",
        scripts: &["Laoo"],
        characters: &[(0x0E80, 0x0EFF)],
        in_paragraphs: false,
        folder: "notosanslao",
        file: "NotoSansLao%5Bwdth,wght%5D.ttf",
        size: 176_620,
        sha256: "9608b94603a82d09a8038946f9775242f99e3b3459b7f1e4d5b335b578cd7ab3",
    },
    Font {
        writes: "Georgian",
        family: "Noto Sans Georgian",
        scripts: &["Geor"],
        characters: &[(0x10A0, 0x10FF), (0x1C90, 0x1CBF), (0x2D00, 0x2D2F)],
        in_paragraphs: false,
        folder: "notosansgeorgian",
        file: "NotoSansGeorgian%5Bwdth,wght%5D.ttf",
        size: 231_988,
        sha256: "dc591156f36842d38996c4a7a17fee9bb58e45da3e2cac7a31b7d33de700adb9",
    },
    Font {
        writes: "Armenian",
        family: "Noto Sans Armenian",
        scripts: &["Armn"],
        characters: &[(0x0530, 0x058F)],
        in_paragraphs: false,
        folder: "notosansarmenian",
        file: "NotoSansArmenian%5Bwdth,wght%5D.ttf",
        size: 221_936,
        sha256: "0870908d8318435a5daf1cd280ae15063f990cd9ad60f3e94c734ce9e1ffef71",
    },
    Font {
        writes: "Amharic",
        family: "Noto Sans Ethiopic",
        scripts: &["Ethi"],
        characters: &[(0x1200, 0x139F), (0x2D80, 0x2DDF)],
        in_paragraphs: false,
        folder: "notosansethiopic",
        file: "NotoSansEthiopic%5Bwdth,wght%5D.ttf",
        size: 1_143_168,
        sha256: "0dbccc00b22d180ebd6a4bd8a733918a29e709fa6798023adc3e6cd40da65077",
    },
];

impl Font {
    fn address(&self) -> String {
        let from = if self.folder.starts_with("noto-") { CRAFT } else { GOOGLE };
        format!("{from}{}/{}", self.folder, self.file)
    }

    fn has(&self, c: char) -> bool {
        self.characters.iter().any(|&(first, last)| (first..=last).contains(&u32::from(c)))
    }

    /// Its name in Quire's folder.
    fn name(&self) -> String {
        self.file.split(['[', '%']).next().unwrap_or(self.file).trim_end_matches(".ttf").to_string()
            + if self.file.ends_with(".otf") { "" } else { ".ttf" }
    }

    fn there(&self, folder: &Path) -> bool {
        #[cfg(test)]
        return folder.join(self.name()).exists();
        #[cfg(not(test))]
        std::fs::metadata(folder.join(self.name())).is_ok_and(|m| m.len() == self.size)
    }

    fn megabytes(&self) -> String {
        let tenths = self.size.div_ceil(100_000);
        if tenths >= 100 {
            format!("{} MB", tenths.div_ceil(10))
        } else {
            format!("{}.{} MB", tenths / 10, tenths % 10)
        }
    }
}

/// The fonts the engine has been given. It keeps them until Quire ends.
static GIVEN: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

fn folder() -> Result<PathBuf, String> {
    Ok(crate::data_dir().ok_or("There is no folder for the fonts")?.join("fonts"))
}

/// Gives the engine the fonts that have been fetched.
fn give(folder: &Path) {
    let mut given = GIVEN.lock().unwrap_or_else(|e| e.into_inner());
    let mut faces = Vec::new();
    for font in &FONTS {
        if given.contains(&font.family) || !font.there(folder) {
            continue;
        }
        let Ok(bytes) = std::fs::read(folder.join(font.name())) else { continue };
        given.push(font.family);
        faces.push(EmbeddedFace::new(font.family, "Regular", font.scripts, Vec::leak(bytes)));
    }
    if !faces.is_empty() {
        pdfcraft_fonts::install_faces(faces);
    }
}

/// Call before the engine writes on a page: it knows the fetched fonts then.
pub fn ready() {
    thread_local! {
        static DONE: Cell<bool> = const { Cell::new(false) };
    }
    if !DONE.replace(true)
        && let Ok(folder) = folder()
    {
        give(&folder);
    }
}

/// The font still to be fetched for the first character in `text` that
/// needs one.
fn needed(text: &str) -> Option<&'static Font> {
    let given = GIVEN.lock().unwrap_or_else(|e| e.into_inner());
    text.chars().find_map(|c| FONTS.iter().find(|f| f.has(c) && !given.contains(&f.family)))
}

/// What was being written when a font was missing.
struct Wanted {
    font: &'static Font,
    /// A document that shows ? where the font is needed.
    shows_marks: Option<Doc>,
}

#[derive(Clone, Copy)]
struct Ui {
    ws: Workspace,
    open: Signal<bool>,
}

thread_local! {
    static UI: Cell<Option<Ui>> = const { Cell::new(None) };
    static WANTED: RefCell<Option<Wanted>> = const { RefCell::new(None) };
    /// Fonts not wanted, for text that is kept without them as well.
    static DECLINED: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
}

/// Call once in the app's root component setup.
pub fn init(ws: Workspace) {
    let open = signal(false);
    UI.set(Some(Ui { ws, open }));
    // Closed in any way but by downloading, it is not offered again.
    effect(move || {
        if !open.get()
            && let Some(wanted) = WANTED.take()
        {
            DECLINED.with_borrow_mut(|d| d.push(wanted.font.family));
        }
    });
    on_cleanup(|| {
        UI.set(None);
        WANTED.take();
        DECLINED.take();
    });
}

fn ask(wanted: Wanted) {
    let Some(ui) = UI.get() else { return };
    WANTED.set(Some(wanted));
    ui.open.set(true);
}

/// Whether `edit` changes text that is on the page already.
pub fn rewrites(edit: &Edit) -> bool {
    matches!(edit, Edit::EditTextBlock { .. } | Edit::EditTextLine { .. })
}

/// Call with what came of an edit of `doc`. If it lacked a font, Quire offers
/// to fetch it, and the error, if there is one, says so.
pub fn after(doc: Doc, rewrites: bool, result: Result<(), String>) -> Result<(), String> {
    let automated = command::from_automation();
    let Err(error) = result else {
        // It is written, but shows ? where the font is missing.
        let missing = with_document(doc.id, |d| {
            d.edit_notices.iter().find_map(|n| match n {
                pdfcraft_engine::EditNotice::Undrawn(text) => needed(&text.ch.to_string()),
                _ => None,
            })
        });
        if let Some(font) = missing.flatten()
            && !automated
            && !DECLINED.with_borrow(|d| d.contains(&font.family))
        {
            ask(Wanted { font, shows_marks: Some(doc) });
        }
        return Ok(());
    };
    // What the engine says has the character in it.
    let written = not_drawn(&error).chars().find_map(|c| FONTS.iter().find(|f| f.has(c)));
    if let Some(font) = written.filter(|f| rewrites && !f.in_paragraphs) {
        return Err(format!(
            "Quire can't put {} text into a paragraph that is already there. Use Add Text for it",
            font.writes
        ));
    }
    Err(lacking(error))
}

/// The characters `error` says no font can draw. The engine gives their codes. Any other error may
/// have such characters in a file's name.
fn not_drawn(error: &str) -> String {
    let codes: String = error
        .split("U+")
        .skip(1)
        .filter_map(|rest| {
            let digits = rest.find(|c: char| !c.is_ascii_hexdigit()).unwrap_or(rest.len());
            char::from_u32(u32::from_str_radix(&rest[..digits], 16).ok()?)
        })
        .collect();
    if codes.is_empty() && ["draw", "glyph"].iter().any(|w| error.contains(w)) {
        error.to_string()
    } else {
        codes
    }
}

/// What to say when `error` names a character whose font can be fetched,
/// after offering that; `error` itself otherwise.
pub fn lacking(error: String) -> String {
    let Some(font) = needed(&not_drawn(&error)) else { return error };
    if command::from_automation() {
        return format!(
            "Quire has no font for {} yet: run fonts.download with \"script\": \"{}\" first",
            font.writes, font.scripts[0]
        );
    }
    ask(Wanted { font, shows_marks: None });
    format!("Quire has no font for {} yet", font.writes)
}

/// Whether Quire is offering a font, or showing them.
pub fn is_open() -> bool {
    UI.get().is_some_and(|ui| ui.open.get_untracked())
}

pub fn dialog() -> AnyElement {
    let Some(ui) = UI.get() else { return div().into_any_element() };
    crate::view::dialog(ui.open, "Fonts", body).into_any_element()
}

fn body() -> AnyElement {
    match WANTED.with_borrow(|w| w.as_ref().map(|w| w.font)) {
        Some(font) => offer(font).into_any_element(),
        None => list().into_any_element(),
    }
}

fn close() {
    if let Some(ui) = UI.get() {
        ui.open.set(false);
    }
}

fn offer(font: &'static Font) -> impl IntoElement {
    let t = use_theme();
    div()
        .w(px(440.))
        .flex()
        .flex_col()
        .gap_3()
        .child(div().text_size(t.scaled(13.)).child(gpui::text!(format!(
            "To write {} on a page, Quire needs a font. It has to be downloaded once, {}.",
            font.writes,
            font.megabytes()
        ))))
        .child(div().text_size(t.scaled(13.)).text_color(t.muted).child(gpui::text!(
            "After that it works offline: your documents never leave this computer. Everyone who opens the PDF \
             sees the text, with or without the font."
        )))
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(
                    ui::button("fonts-offer-no", "Not Now", ui::Variant::Ghost).on_click(move |_, _, _| close()),
                )
                .child(ui::button("fonts-offer-yes", "Download", ui::Variant::Primary).on_click(
                    move |_, _, _| {
                        let wanted = WANTED.take();
                        close();
                        report(download(font, wanted));
                    },
                )),
        )
}

fn report(result: CommandResult) {
    if let Err(e) = result {
        toast::error(e);
    }
}

/// Every font, to fetch before going offline.
fn list() -> impl IntoElement {
    let t = use_theme();
    let folder = folder().ok();
    div()
        .w(px(440.))
        .flex()
        .flex_col()
        .gap_3()
        .child(div().text_size(t.scaled(13.)).text_color(t.muted).child(gpui::text!(
            "Quire writes Latin, Greek and Cyrillic letters by itself. For other scripts it needs a font each, and \
             asks when you first write in one. You can also download them here."
        )))
        .child(div().id("fonts-list").max_h(px(378.)).p(px(3.)).overflow_y_scroll().flex().flex_col().gap_1().children(
            FONTS.iter().enumerate().map(|(i, font)| {
                let there = folder.as_ref().is_some_and(|f| font.there(f));
                let row = div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .min_h(t.scaled(30.))
                    .child(div().text_size(t.scaled(13.)).child(font.writes));
                if there {
                    return row.child(div().text_size(t.scaled(13.)).text_color(t.muted).child("Downloaded"));
                }
                let label = format!("Download, {}", font.megabytes());
                row.child(
                    ui::button(SharedString::from(format!("fonts-get-{i}")), label, ui::Variant::Ghost)
                        .on_click(move |_, _, _| {
                            close();
                            report(download(font, None));
                        }),
                )
            }),
        ))
}

/// Fetches `font`, then has it drawn where it was missing.
fn download(font: &'static Font, wanted: Option<Wanted>) -> CommandResult {
    let folder = folder()?;
    let mut files: Vec<_> = [&FONTS[0], font].into_iter().filter(|f| !f.there(&folder)).collect();
    files.dedup_by_key(|f| f.family);
    #[cfg(test)]
    {
        let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/test_fonts");
        std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
        for f in &files {
            std::fs::copy(from.join(f.name()), folder.join(f.name())).map_err(|e| e.to_string())?;
        }
        if !files.is_empty() {
            return arrived(font, &folder, wanted);
        }
    }
    crate::outside_the_app()?;
    let to = folder.clone();
    jobs::run(
        format!("Downloading the font for {}", font.writes),
        move |ctx| {
            let all = files.iter().map(|f| f.size).sum::<u64>().max(1) as f32;
            let mut before = 0.;
            for f in &files {
                let address = f.address();
                let file = ripplet_update::Download::new(&address, f.size, f.sha256);
                file.fetch(concat!("Quire/", env!("CARGO_PKG_VERSION")), &to.join(f.name()), |done| {
                    ctx.progress((before + done * f.size as f32) / all);
                    !ctx.cancelled()
                })
                .map_err(|e| if ctx.cancelled() { jobs::CANCELLED.to_string() } else { e })?;
                before += f.size as f32;
            }
            Ok(Outcome { value: json!({}), open: None, toast: None })
        },
        move |result| {
            result?;
            arrived(font, &folder, wanted)
        },
    )
}

fn arrived(font: &'static Font, folder: &Path, wanted: Option<Wanted>) -> CommandResult {
    give(folder);
    let redrawn = match wanted.as_ref().and_then(|w| w.shows_marks) {
        // It may have been closed meanwhile.
        Some(doc)
            if UI.get().is_some_and(|ui| ui.ws.docs.with_untracked(|d| d.iter().any(|d| d.id == doc.id))) =>
        {
            redraw(doc, font)?
        }
        _ => 0,
    };
    toast::success(match wanted {
        Some(w) if w.shows_marks.is_none() => format!("Quire can write {} now: try again", font.writes),
        _ => format!("Quire can write {} now", font.writes),
    });
    Ok(json!({ "downloaded": true, "writes": font.writes, "redrawn": redrawn }))
}

/// Writes again, with the same text, what shows ? for want of `font`.
fn redraw(doc: Doc, font: &Font) -> Result<usize, String> {
    let ours = |text: &str| text.chars().any(|c| font.has(c));
    let mut edits = Vec::new();
    for field in doc.forms.get_untracked().iter() {
        if let Some(edit) = crate::forms::same_value(field).filter(|_| field.value.iter().any(|v| ours(v))) {
            edits.push(edit);
        }
    }
    for a in doc.annotations.get_untracked().iter().filter(|a| a.subtype == "FreeText") {
        if let Some(text) = a.contents.clone().filter(|text| ours(text)) {
            edits.push(Edit::SetAnnotationContents { page: a.page, index: a.index, text });
        }
    }
    let count = edits.len();
    if count > 0 {
        doc.apply(Edit::Batch { label: format!("Show {} text", font.writes), edits })?;
    }
    Ok(count)
}

pub fn register_commands() {
    command::register(
        Command::new("fonts.download", "Fonts for Other Languages…")
            .category("Edit")
            .description("Download a font to write Chinese, Arabic, Hindi and other scripts on pages")
            .param(
                Param::new(
                    "script",
                    ParamKind::String,
                    "Its language or script, such as Japanese, Arabic or Taml; without one, a list opens",
                )
                .optional(),
            )
            .run_with(|args| {
                let Some(wanted) = args.opt::<String>("script")? else {
                    if command::from_automation() {
                        let here = folder().ok();
                        let all: Vec<_> = FONTS
                            .iter()
                            .map(|f| {
                                let there = here.as_ref().is_some_and(|h| f.there(h));
                                json!({ "writes": f.writes, "script": f.scripts[0], "bytes": f.size, "downloaded": there })
                            })
                            .collect();
                        return Ok(json!({ "fonts": all }));
                    }
                    WANTED.take();
                    UI.get().ok_or("Quire is still starting")?.open.set(true);
                    return Ok(json!({}));
                };
                let built_in = ["Latin", "Latn", "Greek", "Grek", "Cyrillic", "Cyrl"];
                if built_in.iter().any(|s| s.eq_ignore_ascii_case(&wanted)) {
                    return Ok(json!({ "downloaded": false, "writes": "Latin, Greek and Cyrillic" }));
                }
                let is = |f: &&Font| {
                    f.scripts.iter().any(|s| s.eq_ignore_ascii_case(&wanted))
                        || f.writes.split([',', ' ']).any(|w| w != "and" && w.eq_ignore_ascii_case(&wanted))
                };
                let font = FONTS.iter().find(is).ok_or_else(|| format!("Quire knows no font for \"{wanted}\""))?;
                if folder().is_ok_and(|f| font.there(&f) && FONTS[0].there(&f)) {
                    ready();
                    return Ok(json!({ "downloaded": false, "writes": font.writes }));
                }
                download(font, None)
            }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_character_finds_its_font() {
        let writes = |c: char| FONTS.iter().find(|f| f.has(c)).map(|f| f.scripts[0]);
        for (c, script) in [
            ('日', "Jpan"),
            ('。', "Jpan"),
            ('한', "Jpan"),
            ('ب', "Arab"),
            ('ש', "Hebr"),
            ('க', "Taml"),
            ('ก', "Thai"),
        ] {
            assert_eq!(writes(c), Some(script), "{c}");
        }
        for c in ['a', 'é', 'Γ', 'ж', '€', '…', '😀'] {
            assert_eq!(writes(c), None, "{c}");
        }
    }

    #[test]
    fn files_have_plain_names() {
        let names: Vec<_> = FONTS.iter().map(Font::name).collect();
        assert!(
            names.iter().all(|n| n.chars().all(|c| c.is_ascii_alphanumeric() || "-.".contains(c))),
            "{names:?}"
        );
        assert!(
            names.contains(&"NotoSansCJKsc-Regular.otf".into())
                && names.contains(&"NotoSansTamil.ttf".into())
        );
        assert_eq!(names.iter().collect::<std::collections::HashSet<_>>().len(), FONTS.len());
    }
}
