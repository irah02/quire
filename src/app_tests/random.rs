//! Random edits and damaged files. What is checked isn't only that nothing
//! panics, but that the result is right: undoing everything gives the
//! original back, and a saved file is what was on the screen.

use super::*;

struct Dice(u64);

impl Dice {
    fn new(seed: u64) -> Self {
        Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % n
    }

    fn pick<T: Clone>(&mut self, of: &[T]) -> T {
        of[self.below(of.len())].clone()
    }
}

const SAMPLES: [&str; 8] = [
    "field-guide.pdf",
    "form.pdf",
    "commented.pdf",
    "mixed-sizes.pdf",
    "layers.pdf",
    "attachments.pdf",
    "scan-sample.pdf",
    "compare-old.pdf",
];

/// A picture of four by four dots.
const DOTS: &[u8] = b"\x89\x50\x4e\x47\x0d\x0a\x1a\x0a\x00\x00\x00\x0d\x49\x48\x44\x52\x00\x00\x00\x04\x00\x00\x00\x04\x08\x02\x00\x00\x00\x26\x93\x09\x29\x00\x00\x00\x1e\x49\x44\x41\x54\x78\x9c\x63\x38\xc1\xa0\x01\x47\x0c\x27\xe4\x34\xe0\x88\xe1\x84\x8d\x06\x1c\x31\x9c\x88\xd2\x80\x23\x00\xba\xeb\x11\xd1\x01\x4b\x5d\xa4\x00\x00\x00\x00\x49\x45\x4e\x44\xae\x42\x60\x82";

/// Commands that change the document, by how their names begin.
const EDITS: [&str; 15] = [
    "annot.",
    "comment.",
    "bookmark.",
    "pages.",
    "page.",
    "edit.",
    "form.",
    "prepress.",
    "redact.",
    "layers.",
    "measure.",
    "a11y.",
    "document.properties",
    "selection.",
    "optimize.",
];

/// These work on files or other documents, or can't be undone by design.
const NOT: [&str; 20] = [
    "edit.undo",
    "edit.redo",
    "edit.bates_files",
    "edit.advanced_search",
    "edit.snapshot",
    "edit.copy",
    "pages.extract",
    "page.copy",
    "page.cut",
    "comment.export",
    "comment.summarize",
    "comment.carry_over",
    "comment.hide_all",
    "form.merge_data",
    "form.export_data",
    "measure.export",
    "optimize.advanced",
    "optimize.audit",
    "a11y.report",
    "layers.set",
];

/// A value that could be given for an argument, most often a sensible one.
fn value(d: &mut Dice, command: &str, name: &str, kind: command::ParamKind, doc: Doc, dir: &Path) -> Value {
    let pages = doc.page_count();
    let page = 1 + d.below(pages.max(1));
    if d.below(25) == 0 {
        // Nonsense of the right type.
        return match kind {
            command::ParamKind::Boolean => json!(true),
            command::ParamKind::Integer => json!(d.pick(&[-1i64, 0, 999_999, i64::MAX, i64::MIN])),
            command::ParamKind::Number => json!(d.pick(&[-1f64, 0., 1e12, -1e300, 1e-9])),
            command::ParamKind::String => json!(d.pick(&["", " ", "\u{202e}x\0", "../..", "9999999999999"])),
            _ => {
                d.pick(&[json!(null), json!([]), json!({}), json!([1e300, -1, 0, 0]), json!("x"), json!(-5)])
            }
        };
    }
    let rect = |d: &mut Dice| {
        let (x, y) = (d.below(450) as f64, d.below(700) as f64);
        json!([x, y, x + 5. + d.below(250) as f64, y + 5. + d.below(150) as f64])
    };
    match name {
        "page" | "parent" | "from" | "to" | "to_page" | "src_from" => json!(page),
        "pages" | "range" => d.pick(&[
            json!("all"),
            json!("1"),
            json!("odd"),
            json!(format!("{page}")),
            json!(format!("1-{page}")),
        ]),
        "rect" | "region" => rect(d),
        "at" | "position" if kind == command::ParamKind::Json => json!([d.below(500), d.below(700)]),
        "offset" if kind == command::ParamKind::Json => json!([d.below(40), d.below(40)]),
        "points" => {
            json!([[d.below(500), d.below(700)], [d.below(500), d.below(700)], [d.below(500), d.below(700)]])
        }
        "strokes" => json!([[[10, 10], [60, d.below(90)], [90, 30]], [[5, 5], [5, 50]]]),
        "quads" => rect(d),
        "id" => doc
            .annotations
            .with_untracked(|list| (!list.is_empty()).then(|| list[d.below(list.len())].clone()))
            .map_or(json!("1:0"), |a| json!(format!("{}:{}", a.page + 1, a.index))),
        "index" | "block" | "widget" => json!(d.below(4)),
        "field" | "name" if command.starts_with("form.") => doc
            .forms
            .with_untracked(|f| (!f.is_empty()).then(|| f[d.below(f.len())].name.clone()))
            .map_or(json!("New"), |n| json!(n)),
        "text" | "name" | "title" | "label" | "author" | "description" | "subject" | "keywords"
        | "caption" | "tooltip" | "value" | "overlay" | "new_name" | "prefix" | "suffix" | "header_left"
        | "footer_center" | "header_center" | "alt" => {
            json!(d.pick(&[
                "Short",
                "A longer line, with (brackets) \\ and more",
                "Zwei\nZeilen",
                "é ß ñ",
                "7"
            ]))
        }
        "query" | "find" | "words" => json!(d.pick(&["the", "a", "field"])),
        "replace" if kind == command::ParamKind::String => json!(d.pick(&["xx", "", "the the"])),
        "path" | "file" | "paths" => {
            let file = dir.join(d.pick(&["compare-new.pdf", "dots.png"]));
            if name == "paths" { json!([file]) } else { json!(file) }
        }
        "report_path" => json!(dir.join("report.html")),
        "color" | "colour" | "fill" | "outline" | "font_color" => {
            json!(d.pick(&["#cc2200", "#000000", "#ffffff"]))
        }
        "type" => json!(d.pick(&[
            "highlight",
            "underline",
            "strikeout",
            "squiggly",
            "note",
            "text",
            "rectangle",
            "ellipse",
            "oval",
            "line",
            "arrow",
            "ink",
            "polygon",
            "polyline",
            "cloud",
            "callout",
            "freetext",
            "textbox",
            "caret",
        ])),
        "action" => {
            json!(d.pick(&["add", "list", "edit", "delete", "set", "replace", "insert", "remove", "move"]))
        }
        "image_action" => json!(d.pick(&["rotate", "delete", "flip_h", "flip_v", "move", "resize", "order"])),
        "stamp" => json!(d.pick(&["Approved", "Draft", "Confidential"])),
        "font" | "family" => json!(d.pick(&["Helvetica", "Times", "Courier"])),
        "align" => json!(d.pick(&["left", "center", "right"])),
        "direction" => json!(d.pick(&["clockwise", "counterclockwise", "180"])),
        "degrees" | "rotation" => json!(d.pick(&[90, 180, 270, 45, -90])),
        "box" => json!(d.pick(&["crop", "media", "trim", "bleed", "art"])),
        "margins" => {
            json!({ "left": d.below(40), "right": d.below(40), "top": d.below(40), "bottom": d.below(40) })
        }
        "style" => json!(d.pick(&["decimal", "roman", "Roman", "alpha", "none"])),
        "unit" => json!(d.pick(&["pt", "mm", "in", "cm"])),
        "target" => json!(d.pick(&["gray", "cmyk", "rgb"])),
        "order" if command.starts_with("page.") => json!(d.pick(&["row", "column", "structure"])),
        "opacity" => json!(d.pick(&[0.2, 0.5, 1.])),
        "scale" => json!(d.pick(&[0.5, 1., 2.])),
        "font_size" | "size" if kind == command::ParamKind::Number => json!(6 + d.below(40)),
        _ => match kind {
            command::ParamKind::Boolean => json!(d.below(2) == 0),
            command::ParamKind::Integer => json!(1 + d.below(9)),
            command::ParamKind::Number => json!(d.below(60) as f64 / 2.),
            command::ParamKind::String => json!(d.pick(&["a", "left", "1"])),
            _ => json!(d.below(5)),
        },
    }
}

/// How many edits can be undone.
fn depth(doc: Doc) -> usize {
    crate::doc::with_document(doc.id, |d| d.undo_depth()).unwrap()
}

/// What another program says about a file: its complaints, and how many pages.
fn elsewhere(path: &Path) -> Option<(String, usize)> {
    let run = |program: &str, args: &[&str]| {
        std::process::Command::new(program)
            .args(args)
            .arg(path)
            .args((program == "pdftotext").then_some("-"))
            .output()
            .ok()
    };
    let (info, text) = (run("pdfinfo", &[])?, run("pdftotext", &["-q"])?);
    let errors = String::from_utf8_lossy(&info.stderr).into_owned();
    let pages = String::from_utf8_lossy(&info.stdout)
        .lines()
        .find_map(|l| l.strip_prefix("Pages:")?.trim().parse().ok())
        .unwrap_or(0);
    Some((if text.status.success() { errors } else { format!("unreadable text; {errors}") }, pages))
}

/// Random edits to one sample. `QUIRE_EDITS=7,12` does seed 7 with 12 edits.
fn edits(cx: &mut TestAppContext, seed: u64, steps: usize) {
    let mut d = Dice::new(seed);
    let mut q = start(cx, &format!("edits-{seed}"));
    q.copy("compare-new.pdf");
    std::fs::write(q.dir.join("dots.png"), DOTS).unwrap();
    let sample = d.pick(&SAMPLES);
    let doc = q.open(sample);
    println!("== {seed} {sample}");
    let commands: Vec<_> = command::commands()
        .into_iter()
        .filter(|c| EDITS.iter().any(|e| c.id.starts_with(e)) && !NOT.contains(&&*c.id))
        .collect();
    let original = contents(doc);
    // What it looked like before each step that can be undone.
    let mut past = vec![];
    // To find out which steps a failure needs: `QUIRE_SKIP=3,7` leaves those out.
    let skip = std::env::var("QUIRE_SKIP").unwrap_or_default();
    let skip: Vec<usize> = skip.split(',').filter_map(|s| s.parse().ok()).collect();
    for step in 0..steps * 6 {
        if past.len() + skip.len() >= steps {
            break;
        }
        let c = d.pick(&commands);
        let pages = doc.page_count();
        doc.current.set(d.below(pages));
        doc.selected.set((0..1 + d.below(2)).map(|_| d.below(pages)).collect());
        let mut args = serde_json::Map::new();
        for p in &c.params {
            if p.required || d.below(5) < 2 {
                let v = value(&mut d, &c.id, &p.name, p.kind, doc, &q.dir);
                args.insert(p.name.to_string(), v);
            }
        }
        let (args, before) = (Value::Object(args), depth(doc));
        if skip.contains(&step) {
            continue;
        }
        let result = q.try_run(&c.id, args.clone());
        assert!(doc.is_open(), "{} closed the document", c.id);
        q.ws.active.set(Some(doc.id));
        let added = depth(doc) as i64 - before as i64;
        if added != 0 || result.is_ok() {
            println!(
                "{seed}.{step} {} {args} -> {} ({added:+})",
                c.id,
                if result.is_ok() { "ok" } else { "refused" }
            );
        }
        assert!(added >= 0, "{} forgot steps", c.id);
        for _ in 0..added {
            past.push(c.id.to_string());
        }
        assert!(added == 0 || result.is_ok(), "{} {args} changed the document and said {result:?}", c.id);
    }
    let edited = contents(doc);
    let bytes_before = bytes(doc);

    // Saved elsewhere: what is opened again is what was on the screen.
    let copy = q.dir.join("out.pdf");
    let before = elsewhere(&q.dir.join(sample));
    std::fs::write(q.dir.join("appended.pdf"), &**bytes_before).unwrap();
    if let (Some((was, _)), Some((now, pages))) = (&before, elsewhere(&q.dir.join("appended.pdf"))) {
        assert!(now.is_empty() || !was.is_empty(), "another program says of the added edits: {now}");
        assert_eq!(pages, doc.page_count(), "pages in another program");
    }
    let sessions_copy = crate::doc::with_session(|s| s.save_full_bytes(doc.id)).map_err(|e| e.to_string());
    match sessions_copy {
        Err(e) => panic!("can't be saved: {e}"),
        Ok(written) => {
            std::fs::write(&copy, &*written).unwrap();
            if let (Some((was, _)), Some((now, pages))) = (&before, elsewhere(&copy)) {
                assert!(now.is_empty() || !was.is_empty(), "another program says of the copy: {now}");
                assert_eq!(pages, doc.page_count(), "pages in another program");
            }
            let again = open(&copy);
            let reopened = contents(again);
            let skip = ["properties", "layers"]; // their ids and sizes are the file's own
            let keep = |c: &[(&'static str, String)]| -> Vec<_> {
                c.iter().filter(|(n, _)| !skip.contains(n)).cloned().collect()
            };
            assert_same("saved and opened again", &keep(&edited), &keep(&reopened));
            again.close();
        }
    }

    // All the way back, and forth again.
    for (n, id) in past.iter().enumerate().rev() {
        doc.undo().unwrap_or_else(|e| panic!("undo of step {n}, {id}: {e}"));
    }
    assert_eq!(doc.undo.get_untracked(), None, "more steps than were counted");
    assert_same("everything undone", &original, &contents(doc));
    for (n, id) in past.iter().enumerate() {
        doc.redo().unwrap_or_else(|e| panic!("redo of step {n}, {id}: {e}"));
    }
    assert_same("everything redone", &edited, &contents(doc));
}

#[gpui::test]
fn edits_can_be_undone_and_saved(cx: &mut TestAppContext) {
    let asked = std::env::var("QUIRE_EDITS").ok();
    let (seed, steps) = asked.as_deref().and_then(|a| a.split_once(',')).unwrap_or(("1", "8"));
    edits(cx, seed.parse().unwrap(), steps.parse().unwrap());
}

/// What the pages show of the sample's layers, one of which is hidden.
#[gpui::test]
fn hidden_layers_stay_hidden_when_the_file_is_rewritten(cx: &mut TestAppContext) {
    let mut q = start(cx, "layers-rewritten");
    let doc = q.open("layers.pdf");
    let shown = |doc: Doc| {
        let layers = doc.layers.get_untracked();
        (
            layers.iter().map(|l| (l.name.clone(), l.visible)).collect::<Vec<_>>(),
            all_text(doc).contains("DRAFT NOTES"),
        )
    };
    let first = shown(doc);
    assert!(!first.1 && first.0.iter().any(|l| !l.1), "{first:?}");
    q.run("pages.insert-blank", json!({}));
    let edits = [
        ("redact.mark", json!({ "page": 1, "rect": [10, 10, 20, 20] })),
        ("redact.apply", json!({})),
        ("pages.duplicate", json!({})),
        ("pages.delete", json!({})),
        ("document.properties", json!({ "title": "New" })),
    ];
    for (id, args) in &edits {
        q.run(id, args.clone());
        assert_eq!(shown(doc), first, "after {id}");
    }
    while doc.undo.get_untracked().is_some() {
        doc.undo().unwrap();
        assert_eq!(shown(doc), first, "undone");
    }
    while doc.redo.get_untracked().is_some() {
        doc.redo().unwrap();
        assert_eq!(shown(doc), first, "done again");
    }
    // And those that were turned by hand.
    let last = first.0.len() - 1;
    q.run("layers.set", json!({ "name": first.0[last].0, "visible": !first.0[last].1 }));
    let turned = shown(doc);
    assert_ne!(turned, first);
    q.run("pages.delete", json!({}));
    assert_eq!(shown(doc), turned);
}

/// A sample with a few bytes changed, cut or doubled.
fn damaged(d: &mut Dice) -> (String, Vec<u8>) {
    let sample = d.pick(&SAMPLES);
    let mut b = std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("samples").join(sample)).unwrap();
    for _ in 0..1 + d.below(12) {
        let at = d.below(b.len().max(1));
        match d.below(8) {
            0 => b.truncate(at.max(20)),
            1 => b.drain(at..(at + d.below(2000)).min(b.len())).for_each(drop),
            2 => {
                let part = b[at..(at + d.below(600)).min(b.len())].to_vec();
                let to = d.below(b.len());
                b.splice(to..to, part);
            }
            // A number in the file's structure, rather than in a picture.
            3..=6 => {
                let words: [&[u8]; 8] =
                    [b"/Kids", b"/Count", b"/Length", b"/MediaBox", b"/Parent", b" 0 R", b"/Rect", b"/W"];
                let word = d.pick(&words);
                let places: Vec<usize> =
                    b.windows(word.len()).enumerate().filter(|(_, w)| *w == word).map(|(i, _)| i).collect();
                if !places.is_empty() {
                    let place = d.pick(&places);
                    let end = (place + word.len() + 12).min(b.len());
                    let digits: Vec<usize> =
                        (place.saturating_sub(4)..end).filter(|&i| b[i].is_ascii_digit()).collect();
                    if !digits.is_empty() {
                        b[d.pick(&digits)] = d.pick(b"0123456789-");
                    }
                }
            }
            _ => b[at] = d.below(256) as u8,
        }
        if b.len() < 20 {
            break;
        }
    }
    (sample.to_string(), b)
}

/// Damaged files open, or are refused with a reason; what opens can be read
/// through, edited and closed. `QUIRE_DAMAGED=100,50` tries fifty from the 100th.
#[gpui::test]
fn damaged_files_do_no_harm(cx: &mut TestAppContext) {
    let asked = std::env::var("QUIRE_DAMAGED").ok();
    let (first, count) = asked.as_deref().and_then(|a| a.split_once(',')).unwrap_or(("1", "12"));
    let (first, count): (u64, u64) = (first.parse().unwrap(), count.parse().unwrap());
    let mut q = start(cx, &format!("damaged-{first}"));
    let mut opened = 0;
    for seed in first..first + count {
        let mut d = Dice::new(seed);
        let (sample, b) = damaged(&mut d);
        let path = q.dir.join(format!("{seed}.pdf"));
        std::fs::write(&path, b).unwrap();
        println!("{seed} {sample}");
        let begun = std::time::Instant::now();
        if let Err(e) = q.try_run("file.open", json!({ "path": path })) {
            assert!(!e.trim().is_empty());
            continue;
        }
        let Some(doc) = q.ws.doc() else { continue };
        opened += 1;
        for id in [
            "go.last-page",
            "view.thumbnails",
            "view.comments",
            "view.fields",
            "view.fit-page",
            "go.first-page",
        ] {
            let _ = q.try_run(id, json!({}));
        }
        let pages: Vec<usize> = (0..doc.page_count().min(40)).collect();
        let _ = crate::text::visit_pages(doc, &pages, |_, _| {});
        if q.try_run("pages.rotate-right", json!({})).is_ok() && doc.undo.get_untracked().is_some() {
            let _ =
                q.try_run("annot.add", json!({ "type": "highlight", "page": 1, "rect": [10, 10, 90, 40] }));
            if let Ok(written) = crate::doc::with_session(|s| s.save_bytes(doc.id)) {
                let saved = q.dir.join("saved.pdf");
                std::fs::write(&saved, &*written).unwrap();
                let again = Doc::open_with_password(&saved, None);
                let again = again.unwrap_or_else(|_| panic!("{seed}: what was saved doesn't open"));
                assert_eq!(again.page_count(), doc.page_count(), "{seed}: pages after saving");
                again.close();
            }
        }
        for doc in q.ws.docs.get_untracked() {
            q.ws.close(doc.id);
        }
        settle(q.cx);
        let took = begun.elapsed().as_secs_f32();
        if took > 8. {
            println!("SLOW {seed}: {took:.1} s");
        }
        let _ = std::fs::remove_file(path);
    }
    println!("{opened} of {count} opened");
}

/// One value of the settings turned into something nobody would have saved.
fn twist(d: &mut Dice, v: &mut Value) {
    match v {
        Value::Array(list) if !list.is_empty() && d.below(3) > 0 => {
            let at = d.below(list.len());
            twist(d, &mut list[at]);
        }
        Value::Object(map) if !map.is_empty() && d.below(4) > 0 => {
            let key = d.pick(&map.keys().cloned().collect::<Vec<_>>());
            twist(d, &mut map[&key]);
        }
        Value::Number(_) => {
            *v = d.pick(&[json!(0), json!(-1), json!(1e30), json!(1e-30), json!(u64::MAX), json!(0.5)])
        }
        Value::String(_) => {
            *v = d.pick(&[json!(""), json!("nonsense"), json!("\u{0}"), json!("/"), json!("é".repeat(300))])
        }
        Value::Bool(b) => *v = json!(!*b),
        Value::Array(list) => {
            if let Some(one) = list.first().cloned() {
                *list = vec![one; 40];
            }
        }
        other => *other = d.pick(&[json!(null), json!([]), json!({}), json!(7), json!("x")]),
    }
}

/// Settings from another version, or changed by hand: Quire starts, shows a
/// document and can be used. `QUIRE_SETTINGS=5,30` tries thirty from the 5th.
#[gpui::test]
fn odd_settings_do_no_harm(cx: &mut TestAppContext) {
    let asked = std::env::var("QUIRE_SETTINGS").ok();
    let (first, count) = asked.as_deref().and_then(|a| a.split_once(',')).unwrap_or(("1", "6"));
    let (first, count): (u64, u64) = (first.parse().unwrap(), count.parse().unwrap());
    // Settings as they are after some use.
    let mut q = start(cx, &format!("settings-{first}"));
    let dir = q.dir.clone();
    q.open("commented.pdf");
    for (id, args) in [
        ("view.zoom", json!({ "percent": 140 })),
        ("view.sidebar", json!({})),
        ("view.comments", json!({})),
        ("view.thumbnail-size", json!({ "percent": 150 })),
        ("view.rulers", json!({ "show": true })),
        ("view.two-up", json!({ "continuous": true })),
        ("go.page", json!({ "page": 2 })),
        ("board.add-area", json!({ "page": 1, "rect": [50, 50, 200, 150] })),
        ("board.note", json!({ "text": "A note" })),
        ("view.board", json!({})),
    ] {
        let _ = q.try_run(id, args);
    }
    ripplet::persist::flush();
    let file = dir.join("data/state.json");
    let good: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let sample = std::fs::read(dir.join("commented.pdf")).unwrap();
    drop(q);
    println!("{}", good.as_object().unwrap().keys().cloned().collect::<Vec<_>>().join(" "));
    for seed in first..first + count {
        let mut d = Dice::new(seed);
        let mut state = good.clone();
        for _ in 0..1 + d.below(12) {
            twist(&mut d, &mut state);
        }
        println!("{seed} {state}");
        std::fs::create_dir_all(dir.join("data")).unwrap();
        std::fs::write(&file, serde_json::to_vec(&state).unwrap()).unwrap();
        std::fs::write(dir.join("commented.pdf"), &sample).unwrap();
        let mut q = start_in(cx, dir.clone());
        ripplet::testing::screen_reader(q.cx);
        q.run("file.open", json!({ "path": dir.join("commented.pdf") }));
        for id in [
            "view.zoom-in",
            "view.sidebar",
            "view.sidebar",
            "view.board",
            "board.list",
            "view.board",
            "go.next-page",
        ] {
            let _ = q.try_run(id, json!({}));
            ripplet::testing::screen_reader(q.cx);
        }
        let doc = q.ws.doc().unwrap();
        let zoom = crate::viewer::layout(doc).unwrap().zoom;
        assert!(zoom.is_finite() && zoom > 0.01 && zoom < 200., "{seed}: zoom {zoom}");
        for doc in q.ws.docs.get_untracked() {
            q.ws.close(doc.id);
        }
        settle(q.cx);
        ripplet::persist::flush();
    }
}
