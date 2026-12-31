//! Fonts from the optional craft-fonts build input (<https://github.com/storytold/craft-fonts>).
//!
//! `build.rs` embeds every font in craft-fonts' manifest when PdfCraft is built with
//! `CRAFT_FONTS_DIR=<checkout>`; otherwise [`CRAFT_FONTS`] is empty and everything here returns
//! nothing. Callers must work either way.

/// A font from the optional craft-fonts build input, with the manifest line's face index and role
/// (`ui`, `mono`, `signature`), which the interface font stack reads.
pub use craft_fonts_build::EmbeddedFace;

/// Quire's change to this crate: the faces are given by the app while it runs, instead of being
/// built in, so that they can be downloaded when they are needed.
pub struct Faces(std::sync::RwLock<&'static [EmbeddedFace]>);

/// The faces given with [`install_faces`]; none before.
pub static CRAFT_FONTS: Faces = Faces(std::sync::RwLock::new(&[]));

impl std::ops::Deref for Faces {
    type Target = [EmbeddedFace];

    fn deref(&self) -> &[EmbeddedFace] {
        *self.0.read().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl Faces {
    pub(crate) fn all(&self) -> &'static [EmbeddedFace] {
        *self.0.read().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Uses `faces` too for text that the built-in ones can't write, from now on. They are kept until
/// the program ends, and each keeps its place in the list.
pub fn install_faces(faces: Vec<EmbeddedFace>) {
    let mut all = CRAFT_FONTS.0.write().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut longer = all.to_vec();
    longer.extend(faces);
    *all = Vec::leak(longer);
}

/// The `Jpan` craft-fonts faces in the order the interface prefers them: BIZ UDPGothic (a UI
/// face) first, then the rest in manifest order. Empty without craft-fonts.
pub fn ui_japanese_fonts() -> Vec<&'static EmbeddedFace> {
    let mut fonts: Vec<&EmbeddedFace> = CRAFT_FONTS.all().iter().filter(|f| f.has_script("Jpan")).collect();
    // Stable: manifest order within each group.
    fonts.sort_by_key(|f| f.family != "BIZ UDPGothic");
    fonts
}

/// The `Hans` craft-fonts faces for Simplified Chinese interface text, in manifest order.
/// Empty when built without craft-fonts (Chinese text then shows the font system's
/// replacement glyph, the same degraded mode as Japanese without craft-fonts).
pub fn ui_chinese_fonts() -> Vec<&'static EmbeddedFace> {
    CRAFT_FONTS.all().iter().filter(|f| f.has_script("Hans")).collect()
}

/// The `Arab` craft-fonts faces for Arabic-script interface text (file names, document titles),
/// in manifest order. Empty when built without craft-fonts or when it has no Arabic face.
pub fn ui_arabic_fonts() -> Vec<&'static EmbeddedFace> {
    arabic(CRAFT_FONTS.all().iter())
}

/// The face for Arabic text written into PDFs: the first `Arab` face. `None` when built without
/// craft-fonts or when its revision has no Arabic face.
pub fn document_arabic_font() -> Option<&'static EmbeddedFace> {
    ui_arabic_fonts().into_iter().next()
}

fn arabic<'a>(faces: impl IntoIterator<Item = &'a EmbeddedFace>) -> Vec<&'a EmbeddedFace> {
    faces.into_iter().filter(|f| f.has_script("Arab")).collect()
}

/// The `Telu` craft-fonts faces for Telugu interface text (the Telugu catalog, file names,
/// document titles), in manifest order. Empty when built without craft-fonts or when it has no
/// Telugu face.
pub fn ui_telugu_fonts() -> Vec<&'static EmbeddedFace> {
    CRAFT_FONTS.all().iter().filter(|f| f.has_script("Telu")).collect()
}

/// Thai faces shared by the interface and PDF text writer.
pub fn ui_thai_fonts() -> Vec<&'static EmbeddedFace> {
    CRAFT_FONTS.all().iter().filter(|f| f.has_script("Thai")).collect()
}

pub fn document_thai_font() -> Option<&'static EmbeddedFace> {
    ui_thai_fonts().into_iter().next()
}

/// The `Deva` craft-fonts faces for Devanagari interface text (the Hindi catalog, file names,
/// document titles), in manifest order. Empty when built without craft-fonts or when its revision
/// has no Devanagari face; a desktop build then falls back to one font already installed on the
/// machine (`SYSTEM_DEVANAGARI_FALLBACK`), and the web build shows replacement boxes.
pub fn ui_devanagari_fonts() -> Vec<&'static EmbeddedFace> {
    CRAFT_FONTS.all().iter().filter(|f| f.has_script("Deva")).collect()
}

/// The face for Devanagari text written into PDFs: the first `Deva` face. `None` when built
/// without craft-fonts or when its revision has no Devanagari face.
pub fn document_devanagari_font() -> Option<&'static EmbeddedFace> {
    ui_devanagari_fonts().into_iter().next()
}

/// The `Hebr` craft-fonts faces for Hebrew interface text (file names, document titles, text
/// being edited), in manifest order. Empty when built without craft-fonts or when it has no
/// Hebrew face.
pub fn ui_hebrew_fonts() -> Vec<&'static EmbeddedFace> {
    CRAFT_FONTS.all().iter().filter(|f| f.has_script("Hebr")).collect()
}

/// The face for Hebrew text written into PDFs: the `Hebr` face of the asked weight, else its
/// Regular, else any `Hebr` face. `None` without craft-fonts or without a Hebrew face.
pub fn document_hebrew_font(bold: bool) -> Option<&'static EmbeddedFace> {
    hebrew_face(CRAFT_FONTS.all(), bold)
}

fn hebrew_face(faces: &[EmbeddedFace], bold: bool) -> Option<&EmbeddedFace> {
    let hebr = || faces.iter().filter(|f| f.has_script("Hebr"));
    let style = if bold { "Bold" } else { "Regular" };
    hebr().find(|f| f.style == style).or_else(|| hebr().find(|f| f.style == "Regular")).or_else(|| hebr().next())
}

/// Interface CJK faces in fallback order for the UI language: Simplified Chinese first when
/// `prefer_hans`, otherwise Japanese first (the historical default).
///
/// The order matters beyond glyph shapes. egui renders each character with the FIRST face that
/// has its glyph, so with Japanese first a Simplified-only character (e.g. U+6B22 欢, absent
/// from Japanese faces) lands in a different face than its neighbours; the mixed vertical
/// metrics then sink it below the line. Preferring the UI language's face keeps one line in
/// one face with one baseline.
pub fn ui_cjk_fonts(prefer_hans: bool) -> Vec<&'static EmbeddedFace> {
    order_cjk(CRAFT_FONTS.all().iter(), prefer_hans)
}

fn order_cjk<'a>(faces: impl IntoIterator<Item = &'a EmbeddedFace>, prefer_hans: bool) -> Vec<&'a EmbeddedFace> {
    let mut out: Vec<&'a EmbeddedFace> = faces.into_iter().filter(|f| f.has_script("Hans") || f.has_script("Jpan")).collect();
    let first = if prefer_hans { "Hans" } else { "Jpan" };
    // The preferred script's faces first (a face covering both counts as preferred); within each
    // group the Japanese UI face (BIZ UDPGothic, not a serif) leads, otherwise manifest order
    // (the sort is stable).
    out.sort_by_key(|f| (!f.has_script(first), f.family != "BIZ UDPGothic"));
    out
}

/// The face for Japanese text written into PDFs (serif document text): Shippori Mincho, then
/// BIZ UDMincho, then any other regular `Jpan` face. `None` without craft-fonts.
pub fn document_japanese_font() -> Option<&'static EmbeddedFace> {
    document_face(CRAFT_FONTS.all(), true, false)
}

/// A real Japanese document face matching serif/sans and weight where available.
/// Sans text prefers BIZ UDPGothic Bold or Regular. Missing weights fall back to Regular;
/// serif text keeps the document Mincho preference. No synthetic weight or slant is applied.
/// `None` without craft-fonts. The small web input currently has only Gothic Regular.
pub fn document_japanese_font_for_style(serif: bool, bold: bool) -> Option<&'static EmbeddedFace> {
    document_face(CRAFT_FONTS.all(), serif, bold)
}

/// Every `Jpan` face that can stand in for the document text, the best match for the style first
/// (the face [`document_japanese_font_for_style`] returns), then the others. Not every face has
/// every glyph (their coverage of e.g. Cyrillic differs), so a caller can move on to the next one.
/// Empty without craft-fonts.
pub fn document_japanese_fonts_for_style(serif: bool, bold: bool) -> Vec<&'static EmbeddedFace> {
    document_faces(CRAFT_FONTS.all(), serif, bold)
}

/// The scripts the bundled Inter faces are for.
static LATIN_SCRIPTS: &[&str] = &["Latn", "Cyrl", "Grek"];

/// The bundled Latin document faces (`assets/fonts`, OFL): every build has them, unlike
/// craft-fonts. The Japanese faces carry only part of the Cyrillic (`привет` yes, Uzbek `қизил`
/// and Kazakh `әже` no), so letters like қ, ғ, ҳ, ә, ө, ү, ұ and һ have no face at all without
/// these.
static INTER_REGULAR_FACE: EmbeddedFace = EmbeddedFace {
    family: "Inter",
    style: "Regular",
    scripts: LATIN_SCRIPTS,
    index: 0,
    bytes: include_bytes!("../assets/fonts/Inter-Regular.ttf"),
    role: None,
};
static INTER_SEMIBOLD_FACE: EmbeddedFace = EmbeddedFace {
    family: "Inter",
    style: "SemiBold",
    scripts: LATIN_SCRIPTS,
    index: 0,
    bytes: include_bytes!("../assets/fonts/Inter-SemiBold.ttf"),
    role: None,
};

/// The face for Latin, Greek and Cyrillic text written into PDFs: the bundled Inter Regular, or
/// SemiBold for bold text. Present in every build, crafted ones included.
pub fn document_latin_fonts(bold: bool) -> Vec<&'static EmbeddedFace> {
    vec![if bold { &INTER_SEMIBOLD_FACE } else { &INTER_REGULAR_FACE }]
}

fn document_face(faces: &[EmbeddedFace], serif: bool, bold: bool) -> Option<&EmbeddedFace> {
    document_faces(faces, serif, bold).into_iter().next()
}

fn document_faces(faces: &[EmbeddedFace], serif: bool, bold: bool) -> Vec<&EmbeddedFace> {
    let jpan = || faces.iter().filter(|f| f.has_script("Jpan"));
    let mut preferred = Vec::new();
    if !serif {
        let style = if bold { "Bold" } else { "Regular" };
        preferred.extend(jpan().find(|f| f.family == "BIZ UDPGothic" && f.style == style));
        preferred.extend(jpan().find(|f| f.family == "BIZ UDPGothic" && f.style == "Regular"));
    }
    for family in ["Shippori Mincho", "BIZ UDMincho"] {
        preferred.extend(jpan().find(|f| f.family == family && f.style == "Regular"));
    }
    let mut out: Vec<&EmbeddedFace> = Vec::new();
    for face in preferred.into_iter().chain(jpan().filter(|f| f.style == "Regular")).chain(jpan()) {
        if !out.iter().any(|f| std::ptr::eq(*f, face)) {
            out.push(face);
        }
    }
    out
}

