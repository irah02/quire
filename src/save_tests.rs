//! Round trips through the file system: what Quire writes is what it reads
//! back, saving never leaves a broken or half-written file, and redacted
//! text is gone from the saved bytes, not merely hidden.

use std::path::{Path, PathBuf};

use pdfcraft_engine::{Edit, NewAnnotation, Shape, Style};

use crate::doc::{Doc, write_atomically};

fn sample(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("samples").join(name)
}

/// A fresh folder under the system temp dir, removed when dropped.
struct TempDir(PathBuf);
impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("quire-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn open(path: &Path) -> Doc {
    Doc::open_with_password(path, None).unwrap_or_else(|_| panic!("open {}", path.display()))
}

pub fn all_text(doc: Doc) -> String {
    let total = doc.pages.with_untracked(|p| p.len());
    let pages: Vec<usize> = (0..total).collect();
    let mut out = String::new();
    crate::text::visit_pages(doc, &pages, |_, text| {
        for (i, g) in text.glyphs.iter().enumerate() {
            if text.space_before[i] {
                out.push(' ');
            }
            out.push_str(&g.text);
        }
        out.push('\n');
    })
    .unwrap();
    out
}

/// Temporary files left in `dir` (the writer's `.NAME.PID-N.craft_tmp`, or
/// the `quire-tmp` names Quire's own writer used to make).
fn leftovers(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| n.ends_with(".craft_tmp") || n.contains("quire-tmp"))
        .collect()
}

#[test]
fn atomic_write_replaces_the_file_and_leaves_no_temporary() {
    let t = TempDir::new("atomic");
    let path = t.0.join("a.pdf");
    write_atomically(&path, b"first").unwrap();
    write_atomically(&path, b"second, longer").unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"second, longer");
    assert!(leftovers(&t.0).is_empty());
}

#[test]
fn atomic_write_into_a_missing_folder_fails_cleanly() {
    let t = TempDir::new("missing");
    let path = t.0.join("no-such-folder").join("a.pdf");
    assert!(write_atomically(&path, b"x").is_err());
    assert!(leftovers(&t.0).is_empty());
}

#[cfg(unix)]
#[test]
fn atomic_write_keeps_permissions_and_symlinks() {
    use std::os::unix::fs::PermissionsExt;
    let t = TempDir::new("perms");
    let real = t.0.join("real.pdf");
    std::fs::write(&real, b"old").unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
    let link = t.0.join("link.pdf");
    std::os::unix::fs::symlink(&real, &link).unwrap();

    write_atomically(&link, b"new").unwrap();

    assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "the link stays a link");
    assert_eq!(std::fs::read(&real).unwrap(), b"new", "the file it points at is replaced");
    assert_eq!(std::fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o600);
    assert!(leftovers(&t.0).is_empty());
}

#[cfg(unix)]
#[test]
fn atomic_write_gives_a_new_file_the_default_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let t = TempDir::new("newperms");
    let reference = t.0.join("reference");
    std::fs::File::create(&reference).unwrap();
    let path = t.0.join("new.pdf");
    write_atomically(&path, b"x").unwrap();
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&path), mode(&reference), "as any new file would get");
}

#[cfg(unix)]
#[test]
fn atomic_write_replaces_a_stale_temporary_and_keeps_a_private_file_private() {
    use std::os::unix::fs::PermissionsExt;
    let t = TempDir::new("private");
    let path = t.0.join("private.pdf");
    std::fs::write(&path, b"old").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    // World-readable temporary files under the names this process would
    // pick next, as a crash could leave: the save doesn't reuse (and so
    // expose) them or stop at them, and leaves nothing new behind.
    let pid = std::process::id();
    let stale: Vec<String> = (0..3).map(|n| format!(".private.pdf.{pid}-{n}.craft_tmp")).collect();
    for name in &stale {
        let p = t.0.join(name);
        std::fs::write(&p, b"stale").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    write_atomically(&path, b"secret").unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"secret");
    assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    let mut left = leftovers(&t.0);
    left.retain(|n| !stale.contains(n));
    assert!(left.is_empty(), "left behind: {left:?}");
    for name in &stale {
        assert_eq!(std::fs::read(t.0.join(name)).unwrap(), b"stale", "someone else's file is untouched");
    }
}

#[test]
fn an_annotation_survives_save_and_reopen() {
    let t = TempDir::new("annot");
    let path = t.0.join("doc.pdf");
    std::fs::copy(sample("field-guide.pdf"), &path).unwrap();
    let doc = open(&path);
    let before = doc.annotations.get_untracked().len();
    let shape = Shape::Rectangle { rect: [72.0, 72.0, 200.0, 140.0] };
    let style = Style::default_for(&shape);
    doc.apply(Edit::AddAnnotation(NewAnnotation {
        page: 0,
        shape,
        style,
        contents: "round trip".into(),
        author: "test".into(),
    }))
    .unwrap();
    // An ordinary save to the same file (appends the change).
    doc.save(None).unwrap();

    let again = open(&path);
    let annots = again.annotations.get_untracked();
    assert_eq!(annots.len(), before + 1);
    assert!(annots.iter().any(|a| a.contents.as_deref() == Some("round trip")));
    assert_eq!(again.pages.with_untracked(|p| p.len()), doc.pages.with_untracked(|p| p.len()));
}

/// Marks every match of `word`, applies the redactions and saves; returns the
/// saved file's bytes. `same_file` saves over the opened file (the ordinary,
/// appending save), else Save As to a new file.
fn redact_and_save(t: &TempDir, word: &str, same_file: bool) -> (Vec<u8>, Vec<u8>, PathBuf) {
    let path = t.0.join("in.pdf");
    std::fs::copy(sample("compare-old.pdf"), &path).unwrap();
    let original = std::fs::read(&path).unwrap();
    let doc = open(&path);
    assert!(all_text(doc).contains(word), "the sample has {word:?} to redact");

    let pages = doc.pages.get_untracked();
    let mut found = 0;
    for page in 0..pages.len() {
        let mut matches = Vec::new();
        crate::text::visit_pages(doc, &[page], |p, text| {
            matches.extend(crate::find::matches_in_page(p, text, word, true, true));
        })
        .unwrap();
        for m in matches {
            let quads = m.rects.iter().map(|r| pages[m.page].view_rect_to_quad(*r)).collect();
            doc.apply(crate::redact::mark_edit(m.page, quads, None)).unwrap();
            found += 1;
        }
    }
    assert!(found > 0);
    doc.apply(Edit::ApplyRedactions { pages: None }).unwrap();

    let out = if same_file { path.clone() } else { t.0.join("out.pdf") };
    doc.save(Some(&out)).unwrap();
    (original, std::fs::read(&out).unwrap(), out)
}

fn assert_redacted(original: &[u8], saved: &[u8], out: &Path, word: &str) {
    // The file was rewritten: an appending save would keep the original
    // bytes, and the redacted text with them, at its start.
    assert!(!saved.starts_with(original), "the saved file still holds the unredacted original");
    let again = open(out);
    let text = all_text(again);
    assert!(!text.contains(word), "{word:?} is still in the saved text:\n{text}");
    assert!(text.contains("Budget review"), "text outside the redaction is kept");
}

#[test]
fn redacted_text_is_gone_after_an_ordinary_save() {
    let t = TempDir::new("redact-same");
    let (original, saved, out) = redact_and_save(&t, "March", true);
    assert_redacted(&original, &saved, &out, "March");
}

#[test]
fn redacted_text_is_gone_after_save_as() {
    let t = TempDir::new("redact-new");
    let (original, saved, out) = redact_and_save(&t, "March", false);
    assert_redacted(&original, &saved, &out, "March");
}

/// What a worker prints is what the open document prints, layers included.
#[test]
fn a_worker_prints_what_the_document_shows() {
    use pdfcraft_engine::print::{Content, Layout, Orientation, PAPERS, Settings, SizeMode};
    let settings = Settings {
        pages: vec![0],
        paper: PAPERS[0].1,
        orientation: Orientation::Auto,
        layout: Layout::Size(SizeMode::Fit),
        content: Content::DocumentAndMarkups,
        raster: None,
        crops: Vec::new(),
        area: None,
    };
    let doc = open(&sample("layers.pdf"));
    let here = || crate::doc::with_session(|s| s.print_pdf(doc.id, &settings)).unwrap();
    let worker = || {
        let copy = crate::doc::WorkerCopy::of(doc.id).unwrap();
        let settings = settings.clone();
        std::thread::spawn(move || {
            let (session, id) = copy.open().unwrap();
            session.print_pdf(id, &settings).unwrap()
        })
        .join()
        .unwrap()
    };
    let as_opened = here();
    assert!(worker() == as_opened, "as opened");
    let layer = doc.layers.with_untracked(|l| l[0].clone());
    crate::layers::set_visible(doc, &layer.name, None, !layer.visible).unwrap();
    assert!(here() != as_opened, "the layer changes the print");
    assert!(worker() == here(), "with a layer switched");
    doc.close();
}
