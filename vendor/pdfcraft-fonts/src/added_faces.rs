//! Quire's addition: text in the scripts that only a downloaded face can write.
//!
//! The engine draws Thai glyph by glyph in everything it writes: form fields, comments, headers,
//! watermarks and added text. Text of any other script that an added face has goes the same way,
//! as "Thai", so nothing else in the engine has to know about it. Its glyph ids carry the place
//! of their face in the list in their upper bits; Thai's own ids don't.

use std::collections::HashMap;
use std::sync::RwLock;

use harfrust::{BufferClusterLevel, Direction, Language, ShaperData, UnicodeBuffer};
use skrifa::{FontRef, MetadataProvider};

use crate::craft::CRAFT_FONTS;
use crate::shaping::{latin_has, shape_buffer, shape_only_thai};
use crate::{GlyphError, ShapedCluster, ShapedScript};

type Face = (FontRef<'static>, ShaperData);

/// Glyph ids take the bits below; a font has at most 65,536 glyphs.
const PLACE: u32 = 16;

/// The Thai block, which the Thai face draws.
pub(crate) fn thai(c: char) -> bool {
    matches!(u32::from(c), 0x0E00..=0x0E7F)
}

/// Whether `c` is written from right to left: Hebrew and Arabic, and their presentation forms.
pub fn is_right_to_left(c: char) -> bool {
    matches!(u32::from(c), 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFC)
}

/// Whether `c`, which neither the standard fonts nor the bundled face can draw, is drawn with an
/// added face.
pub fn added_has(c: char) -> bool {
    // Nothing below Hebrew needs one; most text ends here.
    u32::from(c) >= 0x0590 && !thai(c) && !CRAFT_FONTS.is_empty() && !crate::win_ansi_encodable(c) && !latin_has(c) && place(c, None).is_some()
}

/// The face at `place`, read once.
fn face(place: usize) -> Option<&'static Face> {
    static READ: RwLock<Option<HashMap<usize, &'static Face>>> = RwLock::new(None);
    if let Some(known) = READ.read().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref().and_then(|m| m.get(&place).copied()) {
        return Some(known);
    }
    let given = CRAFT_FONTS.all().get(place)?;
    let font = FontRef::from_index(given.bytes, given.index).ok()?;
    let data = ShaperData::new(&font);
    let mut read = READ.write().unwrap_or_else(std::sync::PoisonError::into_inner);
    Some(read.get_or_insert_default().entry(place).or_insert_with(|| Box::leak(Box::new((font, data)))))
}

/// The place of a face that has `c`: `current`, so that what scripts share stays in one face, or
/// else the first.
fn place(c: char, current: Option<usize>) -> Option<usize> {
    let has = |place: &usize| face(*place).is_some_and(|(font, _)| font.charmap().map(c).is_some_and(|g| g.to_u32() != 0));
    current.filter(has).or_else(|| (0..CRAFT_FONTS.all().len()).find(has))
}

/// The face and the glyph in it that `id` means, unless it is one of a script's own face.
pub(crate) fn glyph_of(id: u32) -> Option<(Result<&'static Face, GlyphError>, u32)> {
    let place = (id >> PLACE).checked_sub(1)?;
    // An id past every font's end is a mistake of the caller's: not found, rather than misread.
    Some((usize::try_from(place).ok().and_then(face).ok_or(GlyphError::Missing), id & 0xFFFF))
}

/// The clusters of a run of `text` in one direction, in the order they are drawn, each from a face
/// that has it.
pub(crate) fn shape(text: &str) -> Result<Vec<ShapedCluster>, GlyphError> {
    let mut runs: Vec<(Option<usize>, String)> = Vec::new();
    for c in text.chars() {
        let current = runs.last().and_then(|(place, _)| *place);
        let at = if thai(c) { None } else { Some(place(c, current).ok_or(GlyphError::Missing)?) };
        match runs.last_mut() {
            Some((known, s)) if *known == at => s.push(c),
            _ => runs.push((at, c.to_string())),
        }
    }
    let rtl = text.chars().any(is_right_to_left);
    if rtl {
        runs.reverse();
    }
    let mut out = Vec::new();
    for (at, run) in runs {
        let Some(at) = at else {
            out.extend(shape_only_thai(&run)?);
            continue;
        };
        let mut buffer = UnicodeBuffer::new();
        buffer.push_str(&run);
        buffer.guess_segment_properties();
        buffer.set_direction(if rtl { Direction::RightToLeft } else { Direction::LeftToRight });
        if let Some(language) = language(text) {
            buffer.set_language(language);
        }
        // Marks stay with their letter, except in Arabic: each keeps its own text there, as in
        // the engine's own writing of it.
        let arabic = run.chars().any(|c| is_right_to_left(c) && !matches!(u32::from(c), 0x0590..=0x05FF | 0xFB1D..=0xFB4F));
        buffer.set_cluster_level(if arabic { BufferClusterLevel::Characters } else { BufferClusterLevel::MonotoneGraphemes });
        let first = u32::try_from(at.saturating_add(1)).map_err(|_| GlyphError::Missing)? << PLACE;
        let mut clusters = shape_buffer(&run, buffer, ShapedScript::Thai, face(at).ok_or(GlyphError::NoFont)?)?;
        for (id, _) in clusters.iter_mut().flat_map(|c| &mut c.glyphs) {
            *id |= first;
        }
        out.extend(clusters);
    }
    Ok(out)
}

/// Japanese and Korean draw some of the characters they share with Chinese differently, and one
/// face has all forms. Text with kana is Japanese, and with Hangul Korean.
fn language(text: &str) -> Option<Language> {
    text.chars().find_map(|c| match u32::from(c) {
        0x3041..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9F => "ja".parse().ok(),
        0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7FF => "ko".parse().ok(),
        _ => None,
    })
}
