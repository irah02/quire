//! Built-in benchmarks. Each drives the first document from inside the app,
//! records the time between presented frames and how long painting took,
//! prints a summary to stderr and exits. They measure what a person feels,
//! without driving the desktop's input.
//!
//! - `QUIRE_SCROLL_BENCH=<pixels per frame>`: scroll down steadily.
//! - `QUIRE_ZOOM_BENCH=<percent per frame>`: zoom in to 400% and back out to
//!   50%, again and again, about the view's centre.
//! - `QUIRE_JUMP_BENCH=<jumps>`: jump to far pages (spread over the whole
//!   document) and time each until no visible page is blank.
//! - `QUIRE_STARTUP_BENCH=1`: time from launch until the first frame where
//!   every visible page is drawn.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use ripplet::gpui::Window;

use crate::doc::Doc;

const WARMUP: Duration = Duration::from_secs(2);
const FRAMES: usize = 1500;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Scroll,
    Zoom { zoom_in: bool },
    Jump { left: usize, total: usize, at: Option<Instant> },
    Startup,
}

struct Bench {
    mode: Mode,
    step: f32,
    first: Instant,
    last: Option<Instant>,
    intervals: Vec<f32>,
    paints: Vec<f32>,
    blanks: usize,
    /// CPU time from the root's render to the end of painting, per frame.
    cpu: Vec<f32>,
    root_at: Option<Instant>,
    /// Jump mode: milliseconds from each jump to its first frame without a
    /// blank page.
    jumps: Vec<f32>,
}

fn from_env() -> Option<Bench> {
    let var = |name: &str| std::env::var(name).ok().and_then(|v| v.parse::<f32>().ok());
    let (mode, step) = if let Some(step) = var("QUIRE_SCROLL_BENCH") {
        (Mode::Scroll, step)
    } else if let Some(step) = var("QUIRE_ZOOM_BENCH") {
        (Mode::Zoom { zoom_in: true }, step)
    } else if let Some(n) = var("QUIRE_JUMP_BENCH") {
        let n = n.max(1.) as usize;
        (Mode::Jump { left: n, total: n, at: None }, 0.)
    } else if var("QUIRE_STARTUP_BENCH").is_some() {
        (Mode::Startup, 0.)
    } else {
        return None;
    };
    Some(Bench {
        mode,
        step,
        first: Instant::now(),
        last: None,
        intervals: Vec::new(),
        paints: Vec::new(),
        blanks: 0,
        cpu: Vec::new(),
        root_at: None,
        jumps: Vec::new(),
    })
}

thread_local! {
    static BENCH: RefCell<Option<Bench>> = RefCell::new(from_env());
}

static LAUNCHED: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

/// Records the process start, for the startup benchmark. Call first in `main`.
pub fn launched() {
    LAUNCHED.get_or_init(Instant::now);
}

/// Prints when launching got to `stage`, for the startup benchmark.
pub fn stage(stage: &str) {
    let startup = BENCH.with(|b| b.borrow().as_ref().is_some_and(|b| b.mode == Mode::Startup));
    if startup && let Some(at) = LAUNCHED.get() {
        eprintln!("BENCH startup: {:>5.0} ms {stage}", at.elapsed().as_secs_f32() * 1000.);
    }
}

/// Whether the benchmark is running (painting reports to it).
pub fn active() -> bool {
    BENCH.with(|b| b.borrow().is_some())
}

/// Marks the start of a frame (the root component rendering).
pub fn root_render() {
    BENCH.with(|b| {
        if let Some(bench) = b.borrow_mut().as_mut() {
            bench.root_at = Some(Instant::now());
        }
    });
}

/// Marks the end of a frame's painting.
pub fn frame_end() {
    BENCH.with(|b| {
        if let Some(bench) = b.borrow_mut().as_mut()
            && bench.last.is_some()
            && let Some(at) = bench.root_at.take()
        {
            bench.cpu.push(at.elapsed().as_secs_f32() * 1000.);
        }
    });
}

/// Called after each page-view paint with how long it took and how many
/// visible pages had no rendered image yet.
pub fn frame(doc: Doc, window: &mut Window, paint: Duration, blank_pages: usize) {
    let now = Instant::now();
    let done = BENCH.with(|b| {
        let mut b = b.borrow_mut();
        let Some(bench) = b.as_mut() else { return false };
        if bench.mode == Mode::Startup {
            let at = LAUNCHED.get().map_or(0., |t| t.elapsed().as_secs_f32() * 1000.);
            if blank_pages > 0 {
                eprintln!("BENCH startup: {at:>5.0} ms a frame with a blank page");
            }
            if blank_pages == 0 && !doc.pages.get_untracked().is_empty() {
                let since = LAUNCHED.get().map_or(Duration::ZERO, |t| t.elapsed());
                eprintln!(
                    "BENCH startup: first complete frame {:.0} ms after launch",
                    since.as_secs_f32() * 1000.
                );
                return true;
            }
            window.request_animation_frame();
            return false;
        }
        if now.duration_since(bench.first) < WARMUP {
            window.request_animation_frame();
            return false;
        }
        if let Some(last) = bench.last {
            bench.intervals.push(now.duration_since(last).as_secs_f32() * 1000.);
            bench.paints.push(paint.as_secs_f32() * 1000.);
            bench.blanks += usize::from(blank_pages > 0);
        }
        bench.last = Some(now);
        match bench.mode {
            Mode::Jump { left, total, at } => {
                if let Some(at) = at {
                    if blank_pages > 0 {
                        window.request_animation_frame();
                        return false;
                    }
                    bench.jumps.push(at.elapsed().as_secs_f32() * 1000.);
                }
                if left == 0 {
                    report(bench);
                    return true;
                }
                // Spread the jumps over the document, far from each other.
                let count = doc.pages.get_untracked().len().max(1);
                let i = total - left;
                let page = (i * 7919 + count / 2) % count;
                bench.mode = Mode::Jump { left: left - 1, total, at: Some(Instant::now()) };
                window.on_next_frame(move |_, _| crate::viewer::show_page(doc, page));
            }
            _ if bench.intervals.len() >= FRAMES => {
                report(bench);
                return true;
            }
            Mode::Scroll => {
                let step = bench.step;
                window.on_next_frame(move |_, _| doc.scroll.update(|s| s.1 += step));
            }
            Mode::Zoom { zoom_in } => {
                let zoom = doc.zoom.get_untracked();
                let factor = 1. + bench.step / 100.;
                let next = if zoom_in { zoom * factor } else { zoom / factor };
                if zoom_in && next >= 4. {
                    bench.mode = Mode::Zoom { zoom_in: false };
                } else if !zoom_in && next <= 0.5 {
                    bench.mode = Mode::Zoom { zoom_in: true };
                }
                window.on_next_frame(move |_, _| crate::viewer::zoom_to(doc, next, None));
            }
            Mode::Startup => {}
        }
        window.request_animation_frame();
        false
    });
    if done {
        std::process::exit(0);
    }
}

fn pct(sorted: &[f32], p: f32) -> f32 {
    sorted[((sorted.len() - 1) as f32 * p).round() as usize]
}

fn report(b: &Bench) {
    if !b.jumps.is_empty() {
        let mut j = b.jumps.clone();
        j.sort_by(f32::total_cmp);
        eprintln!(
            "BENCH jumps={} to drawn pages: p50={:.0} ms p95={:.0} ms max={:.0} ms",
            j.len(),
            pct(&j, 0.5),
            pct(&j, 0.95),
            j[j.len() - 1]
        );
    }
    if b.intervals.is_empty() {
        return;
    }
    let mut iv = b.intervals.clone();
    iv.sort_by(f32::total_cmp);
    let mut pt = b.paints.clone();
    pt.sort_by(f32::total_cmp);
    let n = iv.len() as f32;
    let total: f32 = b.intervals.iter().sum();
    let over = |ms: f32| b.intervals.iter().filter(|&&x| x > ms).count();
    eprintln!(
        "BENCH frames={} fps={:.1} interval p50={:.2} p95={:.2} p99={:.2} max={:.2} | >7ms={} >17ms={} >33ms={} | paint p50={:.2} p95={:.2} max={:.2} | frames with blank pages={}",
        iv.len(),
        n / total * 1000.,
        pct(&iv, 0.5),
        pct(&iv, 0.95),
        pct(&iv, 0.99),
        iv[iv.len() - 1],
        over(7.2),
        over(17.),
        over(33.),
        pct(&pt, 0.5),
        pct(&pt, 0.95),
        pt[pt.len() - 1],
        b.blanks,
    );
    let mut cpu = b.cpu.clone();
    cpu.sort_by(f32::total_cmp);
    if !cpu.is_empty() {
        eprintln!(
            "BENCH cpu frame (render+layout+paint) n={} p50={:.2} p95={:.2} p99={:.2} max={:.2}",
            cpu.len(),
            pct(&cpu, 0.5),
            pct(&cpu, 0.95),
            pct(&cpu, 0.99),
            cpu[cpu.len() - 1]
        );
    }
    let p = ripplet::devtools::perf_snapshot();
    eprintln!(
        "BENCH ripplet renders/frame={:.1} avg render={:?} worst={:?}",
        p.renders_per_frame, p.average_frame, p.worst_frame
    );
    for c in p.components.iter().take(12) {
        eprintln!(
            "BENCH   {}:{} renders={} wasted={} time={:?}",
            c.location.file(),
            c.location.line(),
            c.recent_renders,
            c.recent_wasted_renders,
            c.recent_render_time
        );
    }
}
