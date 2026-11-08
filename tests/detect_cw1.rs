//! C-W1: `detect=exact` fast path. Output identity against the previous per-cell `sig` implementation,
//! zero heap allocation on an unchanged frame, and (ignored by default, run with --release) timing.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use jing_sight::screen::{Cell, Rgb, Screen};
use jing_sight::watch::engine::{exact_detect, sig, Rect};

struct Counting;
static ALLOCS: AtomicUsize = AtomicUsize::new(0);
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.realloc(p, l, n) }
    }
}
#[global_allocator]
static A: Counting = Counting;
/// Tests share the global allocation counter.
static LOCK: Mutex<()> = Mutex::new(());

/// The implementation before C-W1 (per-cell `sig` clones), verbatim.
fn reference(prev: Option<&Screen>, cur: &Screen) -> Vec<(Rect, String)> {
    let mut out: Vec<(Rect, String)> = Vec::new();
    for r in 0..cur.rows {
        for c in 0..cur.cols {
            let now = sig(cur.at(r, c));
            let before = prev.filter(|p| r < p.rows && c < p.cols).map(|p| sig(p.at(r, c)));
            let kind = match before {
                None => "unknown",
                Some(b) if b == now => continue,
                Some(b) => {
                    let glyph = b.ch != now.ch;
                    let style = (b.fg, b.bg, b.bold, b.dim, b.underline) != (now.fg, now.bg, now.bold, now.dim, now.underline);
                    if glyph && style { "both" } else if glyph { "glyph" } else { "style" }
                }
            };
            match out.last_mut() {
                Some((rect, k)) if rect[0] == r && rect[2] == r && rect[3] + 1 == c && k == kind => rect[3] = c,
                _ => out.push(([r, c, r, c], kind.to_string())),
            }
        }
    }
    out
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn pick(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn cell(rng: &mut Rng) -> Cell {
    let ch = ["", " ", "a", "b", "é", "界", "\u{2588}"][rng.pick(7) as usize];
    let col = |rng: &mut Rng| Rgb(rng.pick(3) as u8 * 100, rng.pick(2) as u8 * 50, 0);
    Cell { ch: ch.to_string(), width: [1, 1, 2, 0][rng.pick(4) as usize], fg: col(rng), bg: col(rng), bold: rng.pick(4) == 0, dim: rng.pick(5) == 0, underline: rng.pick(6) == 0 }
}

fn screen(rng: &mut Rng, cols: usize, rows: usize) -> Screen {
    Screen { cols, rows, cells: (0..cols * rows).map(|_| cell(rng)).collect(), cursor: None }
}

/// A copy with a few cells replaced by random ones, some by cosmetic variants that normalise equal.
fn mutate(rng: &mut Rng, s: &Screen) -> Screen {
    let mut t = s.clone();
    for _ in 0..rng.pick(8) {
        let i = rng.pick(t.cells.len() as u64) as usize;
        match rng.pick(3) {
            0 => t.cells[i] = cell(rng),
            1 => {
                // " " vs "" and width are not differences
                if t.cells[i].ch.is_empty() { t.cells[i].ch = " ".into() } else if t.cells[i].ch == " " { t.cells[i].ch.clear() }
                t.cells[i].width = rng.pick(3) as u8;
            }
            _ => t.cells[i].bold = !t.cells[i].bold,
        }
    }
    t
}

#[test]
fn output_identical_to_reference_on_seeded_pairs() {
    let _g = LOCK.lock().unwrap();
    let mut rng = Rng(0x9E3779B97F4A7C15);
    let mut pairs = 0;
    for _ in 0..4000 {
        let (cols, rows) = (1 + rng.pick(12) as usize, 1 + rng.pick(6) as usize);
        let a = screen(&mut rng, cols, rows);
        let b = match rng.pick(5) {
            0 => screen(&mut rng, cols, rows),
            1 => {
                let (c2, r2) = (1 + rng.pick(12) as usize, 1 + rng.pick(6) as usize);
                screen(&mut rng, c2, r2) // size change
            }
            _ => mutate(&mut rng, &a),
        };
        assert_eq!(exact_detect(Some(&a), &b), reference(Some(&a), &b), "pair {pairs}");
        assert_eq!(exact_detect(None, &b), reference(None, &b));
        assert!(exact_detect(Some(&a), &a).is_empty());
        pairs += 1;
    }
    assert_eq!(pairs, 4000);
}

fn big(rng: &mut Rng) -> Screen {
    let mut s = screen(rng, 240, 80);
    for c in &mut s.cells {
        c.width = 1;
    }
    s
}

#[test]
fn unchanged_240x80_frame_allocates_nothing() {
    let _g = LOCK.lock().unwrap();
    let mut rng = Rng(7);
    let a = big(&mut rng);
    let b = a.clone();
    let before = ALLOCS.load(Ordering::SeqCst);
    let out = exact_detect(Some(&a), &b);
    let allocs = ALLOCS.load(Ordering::SeqCst) - before;
    assert!(out.is_empty());
    assert_eq!(allocs, 0, "unchanged frame must not allocate");
    let before = ALLOCS.load(Ordering::SeqCst);
    let _ = reference(Some(&a), &b);
    println!("reference allocations on the same frame: {}", ALLOCS.load(Ordering::SeqCst) - before);
}

#[test]
#[ignore = "timing; run: cargo test --release --test detect_cw1 -- --ignored --nocapture"]
fn timing_unchanged_240x80() {
    let _g = LOCK.lock().unwrap();
    let mut rng = Rng(7);
    let a = big(&mut rng);
    let b = a.clone();
    let n = 200;
    let t = Instant::now();
    for _ in 0..n {
        std::hint::black_box(exact_detect(Some(std::hint::black_box(&a)), std::hint::black_box(&b)));
    }
    let new = t.elapsed().as_secs_f64() * 1e6 / n as f64;
    let t = Instant::now();
    for _ in 0..n {
        std::hint::black_box(reference(Some(std::hint::black_box(&a)), std::hint::black_box(&b)));
    }
    let old = t.elapsed().as_secs_f64() * 1e6 / n as f64;
    println!("unchanged 240x80: new {new:.1} us, previous {old:.1} us, speedup {:.1}x", old / new);
    assert!(new * 3.0 < old, "expected >3x faster: new {new} us vs {old} us");
}
