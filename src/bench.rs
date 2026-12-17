//! A built-in scroll benchmark: `QUIRE_SCROLL_BENCH=<pixels per frame>`
//! scrolls the first document down by that much on every frame, records
//! the time between presented frames and how long painting took, prints a
//! summary to stderr and exits. It measures what a person scrolling feels,
//! without driving the desktop's input.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use ripplet::gpui::Window;

use crate::doc::Doc;

const WARMUP: Duration = Duration::from_secs(2);
const FRAMES: usize = 1500;

struct Bench {
    step: f32,
    first: Instant,
    last: Option<Instant>,
    intervals: Vec<f32>,
    paints: Vec<f32>,
    blanks: usize,
    /// CPU time from the root's render to the end of painting, per frame.
    cpu: Vec<f32>,
    root_at: Option<Instant>,
}

thread_local! {
    static BENCH: RefCell<Option<Bench>> = RefCell::new(
        std::env::var("QUIRE_SCROLL_BENCH").ok().and_then(|v| v.parse().ok()).map(|step| Bench {
            step,
            first: Instant::now(),
            last: None,
            intervals: Vec::new(),
            paints: Vec::new(),
            blanks: 0,
            cpu: Vec::new(),
            root_at: None,
        }),
    );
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
        if bench.intervals.len() >= FRAMES {
            report(bench);
            return true;
        }
        let step = bench.step;
        window.on_next_frame(move |_, _| doc.scroll.update(|s| s.1 += step));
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
