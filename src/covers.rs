//! Small pictures of the first pages of recent files, for the home screen.
//!
//! They are made in the background after a file opens and stay on this
//! computer, in Quire's own folder that only the user can read. A file that
//! asked for a password never gets one. Clearing or removing a recent file
//! deletes its picture.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ripplet::gpui::{Image, ImageFormat};
use ripplet::prelude::*;

use crate::doc::{self, Doc};

/// A picture's width in pixels: sharp at twice the size it is shown at.
const WIDTH: f32 = 360.;
/// A very tall page is cut here (height by width), as on the shelf.
const TALLEST: f32 = 1.5;
/// How far the outer pages of the fan lean, in degrees.
const LEAN: f32 = 9.;

/// A first page, straight and leaning to each side.
#[derive(Clone)]
pub struct Cover {
    pub straight: Arc<Image>,
    pub left: Arc<Image>,
    pub right: Arc<Image>,
}

/// The files of one cover: straight, left, right.
const PARTS: [&str; 3] = ["", "-l", "-r"];

thread_local! {
    static COVERS: Cell<Option<Signal<HashMap<String, Cover>>>> = const { Cell::new(None) };
}

fn folder() -> Option<PathBuf> {
    Some(crate::data_dir()?.join("covers"))
}

/// The file name of a path's picture. It must stay the same between versions,
/// which the standard hasher doesn't promise (this is FNV-1a).
fn file_stem(path: &str) -> String {
    let hash =
        path.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
    format!("{hash:016x}")
}

/// Loads the pictures of `recent` files in the background. Call once in the
/// app's setup.
pub fn init(recent: Vec<String>) {
    let covers = signal(HashMap::new());
    COVERS.set(Some(covers));
    let Some(dir) = folder() else { return };
    spawn_local(async move {
        let found = spawn_background(async move {
            recent.iter().for_each(|path| rename_old(&dir, path));
            sweep(&dir, &recent);
            recent.into_iter().filter_map(|p| Some((p.clone(), read(&dir, &p)?))).collect::<Vec<_>>()
        })
        .await;
        if covers.is_alive() {
            covers.update(|c| c.extend(found));
        }
    })
    .detach();
}

/// The picture of the file at `path`, if there is one (tracked).
pub fn of(path: &str) -> Option<Cover> {
    COVERS.get()?.with(|c| c.get(path).cloned())
}

fn of_untracked(path: &str) -> bool {
    COVERS.get().is_some_and(|c| c.with_untracked(|c| c.contains_key(path)))
}

/// Forgets every picture except those of `recent` files.
pub fn keep_only(recent: &[String]) {
    let Some(covers) = COVERS.get() else { return };
    covers.update(|c| c.retain(|path, _| recent.contains(path)));
    if let Some(dir) = folder() {
        sweep(&dir, recent);
    }
}

/// Finds the picture Quire 0.5 made for `path`, named after a longer form of
/// it on Windows.
fn rename_old(dir: &Path, path: &str) {
    let old = file_stem(&format!(r"\\?\{path}"));
    for part in PARTS {
        let _ = std::fs::rename(
            dir.join(format!("{old}{part}.png")),
            dir.join(format!("{}{part}.png", file_stem(path))),
        );
    }
}

/// Names the pictures of `paths` as Quire 0.5 did on Windows.
#[cfg(test)]
pub fn age_names(paths: &[String]) {
    let dir = folder().unwrap();
    for (path, part) in paths.iter().flat_map(|p| PARTS.map(|part| (p, part))) {
        let named = |path: &str| dir.join(format!("{}{part}.png", file_stem(path)));
        std::fs::rename(named(path), named(&format!(r"\\?\{path}"))).unwrap();
    }
}

fn sweep(dir: &Path, recent: &[String]) {
    let keep: HashSet<String> =
        recent.iter().flat_map(|p| PARTS.map(|part| format!("{}{part}.png", file_stem(p)))).collect();
    let Ok(files) = std::fs::read_dir(dir) else { return };
    for file in files.flatten() {
        if !keep.contains(&*file.file_name().to_string_lossy()) {
            let _ = std::fs::remove_file(file.path());
        }
    }
    // Only when it is empty.
    let _ = std::fs::remove_dir(dir);
}

fn read(dir: &Path, path: &str) -> Option<Cover> {
    let [straight, left, right] = PARTS.map(|part| {
        let bytes = std::fs::read(dir.join(format!("{}{part}.png", file_stem(path)))).ok()?;
        Some(Arc::new(Image::from_bytes(ImageFormat::Png, bytes)))
    });
    Some(Cover { straight: straight?, left: left?, right: right? })
}

/// Makes the picture of a file that was just opened, unless opening it took
/// a password. Waits first, so the page itself is on the screen before this.
pub fn remember(doc: Doc, path: &Path) {
    let (Some(covers), Some(dir)) = (COVERS.get(), folder()) else { return };
    let path = crate::files::real_path(path).display().to_string();
    let asked = doc::working_source(doc.id).is_none_or(|(_, password)| password.is_some());
    let forget = {
        let (dir, path) = (dir.clone(), path.clone());
        move || {
            if covers.is_alive() {
                covers.update(|c| {
                    c.remove(&path);
                });
            }
            for part in PARTS {
                let _ = std::fs::remove_file(dir.join(format!("{}{part}.png", file_stem(&path))));
            }
        }
    };
    if asked {
        return forget();
    }
    // One newer than the file still shows it.
    let modified = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let made = modified(&dir.join(format!("{}.png", file_stem(&path))));
    if of_untracked(&path) && made > modified(Path::new(&path)) {
        return;
    }
    // At once: it may show what was just redacted, and Quire may be closed
    // before there is a new one.
    forget();
    spawn_local(async move {
        sleep(Duration::from_millis(if cfg!(test) { 0 } else { 1200 })).await;
        // Quire was closed meanwhile, and its lists are gone.
        if !covers.is_alive() {
            return;
        }
        // A copy saved elsewhere isn't on the home screen.
        if !crate::home::is_recent(&path) {
            return;
        }
        // Read now, not before: it may have been closed again.
        let Some((bytes, config)) = doc::render_source(doc.id) else { return };
        // Usually the page is on the screen. Drawing it again takes reading
        // the whole file once more.
        let shown = crate::pages::first_page_shown(doc.id, doc.look.get_untracked(), WIDTH as u32);
        let Some(width) = doc.pages.with_untracked(|p| p.first().map(|p| p.width)) else { return };
        let to = path.clone();
        let file = doc::FileStamp::of(Path::new(&path));
        let made = spawn_background(async move {
            let page = match shown {
                Some(image) => shrink(&image)?,
                None => draw(bytes, config, width)?,
            };
            write(&dir, &to, &page).ok()?;
            read(&dir, &to)
        })
        .await;
        if !covers.is_alive() {
            // What no recent file needs goes at the next start.
            if file != doc::FileStamp::of(Path::new(&path)) {
                forget();
            }
            return;
        }
        // Cleared from the recent files in the meantime: leave nothing.
        if !crate::home::is_recent(&path) {
            keep_only(&crate::home::recent_paths());
        } else if file != doc::FileStamp::of(Path::new(&path)) {
            // Saved while it was made: it shows what was there before.
            forget();
        } else if let Some(cover) = made {
            covers.update(|c| {
                c.insert(path, cover);
            });
        }
    })
    .detach();
}

/// Height by width of a PNG, from its header.
pub fn png_ratio(png: &[u8]) -> f32 {
    let number = |at: usize| png.get(at..at + 4).map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
    let (width, height) = (number(16), number(20));
    if width == 0 || height == 0 { 1.4 } else { height as f32 / width as f32 }
}

/// Pixels, RGBA.
struct Picture {
    width: usize,
    height: usize,
    rgba: Vec<u8>,
}

/// A page image at a picture's width: each pixel averages those it covers.
fn shrink(image: &ripplet::gpui::RenderImage) -> Option<Picture> {
    let size = image.size(0);
    let (from_w, from_h) = (size.width.0 as usize, size.height.0 as usize);
    let bgra = image.as_bytes(0)?;
    if from_w == 0 || from_h == 0 || bgra.len() != from_w * from_h * 4 {
        return None;
    }
    let width = (WIDTH as usize).min(from_w);
    let step = from_w as f32 / width as f32;
    let height = ((from_h as f32 / step) as usize).min((width as f32 * TALLEST) as usize).max(1);
    let span = |i: usize, end: usize| {
        let from = ((i as f32 * step) as usize).min(end - 1);
        from..(((i + 1) as f32 * step) as usize).clamp(from + 1, end)
    };
    let mut rgba = Vec::with_capacity(width * height * 4);
    for y in 0..height {
        for x in 0..width {
            let (mut sum, mut count) = ([0u32; 3], 0);
            for row in span(y, from_h) {
                for column in span(x, from_w) {
                    let i = (row * from_w + column) * 4;
                    // Laid on white, as the page is shown.
                    let clear = 255 - u32::from(bgra[i + 3]);
                    for (s, c) in sum.iter_mut().zip([2, 1, 0]) {
                        *s += (u32::from(bgra[i + c]) + clear).min(255);
                    }
                    count += 1;
                }
            }
            rgba.extend(sum.map(|s| (s / count) as u8));
            rgba.push(255);
        }
    }
    Some(Picture { width, height, rgba })
}

fn draw(bytes: Arc<Vec<u8>>, config: pdfcraft_render::RenderConfig, width: f32) -> Option<Picture> {
    let page = pdfcraft_render::PageRenderer::new(bytes, config).render(pdfcraft_render::RenderRequest {
        page: 0,
        kind: pdfcraft_render::RequestKind::Pixels,
        scale: WIDTH / width.max(1.),
        ..Default::default()
    });
    let (width, height) = (page.width as usize, page.height as usize);
    if page.error.is_some() || width == 0 || height == 0 {
        return None;
    }
    let height = height.min((width as f32 * TALLEST) as usize).max(1);
    let mut rgba = page.rgba.to_vec();
    rgba.truncate(width * height * 4);
    (rgba.len() == width * height * 4).then_some(Picture { width, height, rgba })
}

fn write(dir: &Path, path: &str, page: &Picture) -> Result<(), String> {
    crate::files::create_private_dir(dir)?;
    for (part, lean) in PARTS.iter().zip([0., -LEAN, LEAN]) {
        let turned;
        let picture = if lean == 0. {
            page
        } else {
            turned = lean_picture(page, lean);
            &turned
        };
        let png =
            pdfcraft_engine::export::encode_png(picture.width as u32, picture.height as u32, &picture.rgba)?;
        doc::write_atomically(&dir.join(format!("{}{part}.png", file_stem(path))), &png)?;
    }
    Ok(())
}

/// How much larger than the page a leaning picture of it is: width, height.
pub fn lean_size(width: f32, height: f32) -> (f32, f32) {
    let (sin, cos) = LEAN.to_radians().sin_cos();
    (width * cos + height * sin, width * sin + height * cos)
}

/// The picture turned by `degrees` clockwise, on a clear ground.
fn lean_picture(from: &Picture, degrees: f32) -> Picture {
    let (w, h) = (from.width as f32, from.height as f32);
    let (sin, cos) = degrees.to_radians().sin_cos();
    let (width, height) = lean_size(w, h);
    let (width, height) = (width.ceil() as usize, height.ceil() as usize);
    let mut rgba = vec![0; width * height * 4];
    // A pixel outside the page is clear, which smooths the edges as well.
    let at = |x: i64, y: i64| -> [f32; 4] {
        if x < 0 || y < 0 || x >= from.width as i64 || y >= from.height as i64 {
            return [0.; 4];
        }
        let i = (y as usize * from.width + x as usize) * 4;
        let a = f32::from(from.rgba[i + 3]) / 255.;
        [0, 1, 2, 3].map(|c| f32::from(from.rgba[i + c]) * if c < 3 { a } else { 1. })
    };
    for (i, pixel) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let dx = (i % width) as f32 + 0.5 - width as f32 / 2.;
        let dy = (i / width) as f32 + 0.5 - height as f32 / 2.;
        let x = dx * cos + dy * sin + w / 2. - 0.5;
        let y = dy * cos - dx * sin + h / 2. - 0.5;
        if x < -1. || y < -1. || x > w || y > h {
            continue;
        }
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let (x0, y0) = (x0 as i64, y0 as i64);
        let near = [
            (at(x0, y0), (1. - fx) * (1. - fy)),
            (at(x0 + 1, y0), fx * (1. - fy)),
            (at(x0, y0 + 1), (1. - fx) * fy),
            (at(x0 + 1, y0 + 1), fx * fy),
        ];
        let sum = [0, 1, 2, 3].map(|c| near.iter().map(|(p, share)| p[c] * share).sum::<f32>());
        let a = sum[3] / 255.;
        if a > 0. {
            *pixel = [sum[0] / a, sum[1] / a, sum[2] / a, sum[3]].map(|v| v.round().clamp(0., 255.) as u8);
        }
    }
    Picture { width, height, rgba }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_leaning_page_keeps_its_colour_and_has_clear_corners() {
        let page = Picture { width: 60, height: 80, rgba: [200, 100, 50, 255].repeat(60 * 80) };
        let turned = lean_picture(&page, LEAN);
        assert!(turned.width > 60 && turned.height > 80);
        let pixel = |x: usize, y: usize| {
            let i = (y * turned.width + x) * 4;
            [turned.rgba[i], turned.rgba[i + 1], turned.rgba[i + 2], turned.rgba[i + 3]]
        };
        assert_eq!(pixel(turned.width / 2, turned.height / 2), [200, 100, 50, 255]);
        assert_eq!(pixel(0, 0)[3], 0);
        assert_eq!(pixel(turned.width - 1, turned.height - 1)[3], 0);
        // Edges fade without darkening.
        for p in turned.rgba.as_chunks::<4>().0.iter().filter(|p| p[3] > 40) {
            assert!(p[0].abs_diff(200) <= 4, "{p:?}");
        }
    }

    #[test]
    fn a_page_on_the_screen_shrinks_to_a_picture() {
        // Blue left half, red right half, twice a picture's width.
        let (w, h) = (WIDTH as u32 * 2, WIDTH as u32 * 2);
        let row: Vec<u8> =
            (0..w).flat_map(|x| if x < w / 2 { [255, 0, 0, 255] } else { [0, 0, 255, 255] }).collect();
        let image =
            ripplet::paint::PixelBuffer::from_bgra(w, h, row.repeat(h as usize)).unwrap().into_image();
        let page = shrink(&image).unwrap();
        assert_eq!((page.width, page.height), (WIDTH as usize, WIDTH as usize));
        assert_eq!(page.rgba[..4], [0, 0, 255, 255]);
        assert_eq!(page.rgba[page.rgba.len() - 4..], [255, 0, 0, 255]);
    }

    #[test]
    fn file_names_stay_the_same_between_versions() {
        assert_eq!(file_stem("a"), "af63dc4c8601ec8c");
    }
}
