//! Find the terminal cell grid inside a screenshot that may include window chrome and padding.
//! Inputs: the image and the terminal size in cells. Output: the viewport rectangle and cell size in pixels.

use std::collections::HashMap;

use image::RgbImage;
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Viewport {
    pub x: f64,
    pub y: f64,
    pub cell_w: f64,
    pub cell_h: f64,
    /// false when the caller supplied the rectangle.
    pub detected: bool,
}

impl Viewport {
    pub fn describe(&self, cols: usize, rows: usize) -> String {
        format!(
            "viewport x{} y{} {}x{} px, cell {}x{} px ({})",
            fmt(self.x),
            fmt(self.y),
            fmt(self.cell_w * cols as f64),
            fmt(self.cell_h * rows as f64),
            fmt(self.cell_w),
            fmt(self.cell_h),
            if self.detected { "detected" } else { "given" }
        )
    }
}

fn fmt(v: f64) -> String {
    let r = (v * 100.0).round() / 100.0;
    if r.fract() == 0.0 { format!("{}", r as i64) } else { format!("{r}") }
}

/// `x,y,w,h` in pixels: the terminal viewport inside the image.
pub fn parse(s: &str, cols: usize, rows: usize) -> Result<Viewport, String> {
    let bad = || format!("viewport must be x,y,w,h in pixels; got {s:?}");
    let v: Vec<f64> = s.split(',').map(|t| t.trim().parse::<f64>()).collect::<Result<_, _>>().map_err(|_| bad())?;
    let [x, y, w, h] = v[..] else { return Err(bad()) };
    if x < 0.0 || y < 0.0 || w <= 0.0 || h <= 0.0 {
        return Err(bad());
    }
    Ok(Viewport { x, y, cell_w: w / cols as f64, cell_h: h / rows as f64, detected: false })
}

fn diff(a: [u8; 3], b: [u8; 3]) -> u8 {
    a[0].abs_diff(b[0]).max(a[1].abs_diff(b[1])).max(a[2].abs_diff(b[2]))
}

/// Edge counts along one axis, split by run length. `short[i]`: glyph edges (runs up to `max_run` pixels).
/// `long[i]`: fill sides, band edges, box lines, and window chrome (longer runs).
struct Profile {
    short: Vec<f64>,
    long: Vec<f64>,
}

/// `vertical`: edges between horizontally adjacent pixels, run along y, indexed by x. Otherwise the transpose.
fn profile(img: &RgbImage, vertical: bool, max_run: f64) -> Profile {
    let (w, h) = (img.width() as usize, img.height() as usize);
    let (outer, inner) = if vertical { (w, h) } else { (h, w) };
    let raw = img.as_raw();
    let px = |o: usize, i: usize| {
        let at = 3 * if vertical { i * w + o } else { o * w + i };
        [raw[at], raw[at + 1], raw[at + 2]]
    };
    let mut prof = Profile { short: vec![0.0; outer], long: vec![0.0; outer] };
    for o in 1..outer {
        let mut run = 0usize;
        for i in 0..=inner {
            if i < inner && diff(px(o, i), px(o - 1, i)) > 40 {
                run += 1;
            } else if run > 0 {
                if run as f64 <= max_run { prof.short[o] += run as f64 } else { prof.long[o] += run as f64 }
                run = 0;
            }
        }
    }
    prof
}

/// Pitch and phase of the cell boundaries along one axis, and whether they fit the whole image exactly.
///
/// Glyphs rarely touch a cell boundary, so boundaries cross few short edges; fills and bands end exactly on
/// boundaries, so boundaries cross many long edges. Each candidate comb `phase + k * pitch` scores
/// (long-edge pixels on the comb / all long-edge pixels) - (short edges on the comb / short-edge density around
/// it). Pitch ranges over 55-100 % of `len / n`. Near-best candidates form a band; take its median.
fn comb(prof: &Profile, n: usize, len: usize) -> (f64, f64, bool) {
    let max_p = len as f64 / n as f64;
    let total_long: f64 = prof.long.iter().sum::<f64>() + 1e-9;
    let mut cs = vec![0f64; len + 1];
    for i in 0..len {
        cs[i + 1] = cs[i] + prof.short[i];
    }
    let score = |p: f64, phase: f64| {
        let (mut hits, mut density, mut anchors) = (0.0, 0.0, 0.0);
        let mut k = 0.0;
        loop {
            let x = (phase + k * p).round() as usize;
            if x >= len {
                break;
            }
            hits += prof.short[x];
            anchors += prof.long[x];
            let lo = ((x as f64 - p / 2.0).round().max(0.0) as usize).min(len);
            let hi = ((x as f64 + p / 2.0).round() as usize).min(len);
            density += (cs[hi] - cs[lo]) / (hi - lo).max(1) as f64;
            k += 1.0;
        }
        anchors / total_long - hits / (density + 1e-9)
    };
    let scan = |p0: f64, p1: f64, dp: f64, dphase: f64| {
        let mut out = Vec::new();
        let mut i = 0usize;
        loop {
            let p = p0 + i as f64 * dp;
            if p > p1 + 1e-9 {
                break;
            }
            i += 1;
            let mut phase = 0.0;
            while phase < p {
                out.push((score(p, phase), p, phase));
                phase += dphase;
            }
        }
        out
    };
    // Coarse: every 0.02 px of pitch, 0.5 px of phase. Fine: 0.005 and 0.25 within 0.15 px of the coarse best.
    let coarse = scan(0.55 * max_p, max_p, 0.02, 0.5);
    let c = coarse.iter().copied().fold((f64::MIN, max_p, 0.0), |a, b| if b.0 > a.0 { b } else { a });
    let cands = scan((c.1 - 0.15).max(0.55 * max_p), (c.1 + 0.15).min(max_p), 0.005, 0.25);
    let best = cands.iter().map(|c| c.0).fold(f64::MIN, f64::max);
    let top: Vec<&(f64, f64, f64)> = cands.iter().filter(|c| c.0 >= best - 0.005).collect();
    let median = |mut v: Vec<f64>| {
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    };
    let pitch = median(top.iter().map(|c| c.1).collect());
    let at: Vec<f64> = top.iter().filter(|c| (c.1 - pitch).abs() <= 0.0026).map(|c| c.2).collect();
    let phase = median(if at.is_empty() { top.iter().map(|c| c.2).collect() } else { at });
    let fit = (pitch - max_p).abs() <= 0.002 * max_p && phase.min(pitch - phase) <= 1.0;
    if fit { (max_p, 0.0, true) } else { (pitch, phase, false) }
}

/// Bounding box (x, y, w, h) of the largest 4-connected region of the most common colour: the terminal body
/// in a framed screenshot, or the whole image when nothing frames it.
fn body(img: &RgbImage) -> (f64, f64, f64, f64) {
    let (w, h) = (img.width() as usize, img.height() as usize);
    let mut hist: HashMap<[u8; 3], usize> = HashMap::new();
    for y in (0..h).step_by(3) {
        for x in (0..w).step_by(3) {
            *hist.entry(img.get_pixel(x as u32, y as u32).0).or_default() += 1;
        }
    }
    let Some((&bg, _)) = hist.iter().max_by_key(|e| *e.1) else { return (0.0, 0.0, w as f64, h as f64) };
    let is_bg: Vec<bool> = img.pixels().map(|p| diff(p.0, bg) <= 12).collect();
    let mut seen = vec![false; w * h];
    let mut best = (0usize, (0, 0, w, h));
    for start in 0..w * h {
        if !is_bg[start] || seen[start] {
            continue;
        }
        seen[start] = true;
        let mut stack = vec![start];
        let (mut n, mut x0, mut y0, mut x1, mut y1) = (0usize, usize::MAX, usize::MAX, 0, 0);
        while let Some(i) = stack.pop() {
            n += 1;
            let (x, y) = (i % w, i / w);
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
            let mut push = |j: usize| {
                if is_bg[j] && !seen[j] {
                    seen[j] = true;
                    stack.push(j);
                }
            };
            if x > 0 { push(i - 1); }
            if x + 1 < w { push(i + 1); }
            if y > 0 { push(i - w); }
            if y + 1 < h { push(i + w); }
        }
        if n > best.0 {
            best = (n, (x0, y0, x1 - x0 + 1, y1 - y0 + 1));
        }
    }
    let (x, y, bw, bh) = best.1;
    (x as f64, y as f64, bw as f64, bh as f64)
}

/// Of the offsets `phase + k * pitch` that keep `n` cells inside `[0, len]`, the one that centres the grid on
/// the body `[b0, b0 + blen]`.
fn place(phase: f64, pitch: f64, n: usize, len: f64, b0: f64, blen: f64) -> f64 {
    let span = pitch * n as f64;
    let centre = b0 + (blen - span) / 2.0;
    let mut best = phase;
    let mut o = phase;
    while o + span <= len + 0.5 {
        if (o - centre).abs() < (best - centre).abs() {
            best = o;
        }
        o += pitch;
    }
    best
}

pub fn detect(img: &RgbImage, cols: usize, rows: usize) -> Viewport {
    let (w, h) = (img.width() as usize, img.height() as usize);
    let vertical = profile(img, true, 0.6 * h as f64 / rows as f64);
    let horizontal = profile(img, false, 0.9 * w as f64 / cols as f64);
    let (cw, phx, fit_x) = comb(&vertical, cols, w);
    let (ch, phy, fit_y) = comb(&horizontal, rows, h);
    if fit_x && fit_y {
        return Viewport { x: 0.0, y: 0.0, cell_w: cw, cell_h: ch, detected: true };
    }
    let (bx, by, bw, bh) = body(img);
    let x = if fit_x { 0.0 } else { place(phx, cw, cols, w as f64, bx, bw) };
    let y = if fit_y { 0.0 } else { place(phy, ch, rows, h as f64, by, bh) };
    Viewport { x, y, cell_w: cw, cell_h: ch, detected: true }
}

/// The viewport cropped and resized to whole pixels per cell.
pub fn crop(img: &RgbImage, v: &Viewport, cols: usize, rows: usize) -> Result<RgbImage, String> {
    let (cw, ch) = (v.cell_w.round() as u32, v.cell_h.round() as u32);
    if cw < 4 || ch < 8 {
        return Err(format!(
            "cells of {}x{} px are too small; need at least 4x8. Check cols and rows, or pass viewport.",
            fmt(v.cell_w),
            fmt(v.cell_h)
        ));
    }
    let (x, y) = (v.x.round().max(0.0) as u32, v.y.round().max(0.0) as u32);
    let (vw, vh) = ((v.cell_w * cols as f64).round() as u32, (v.cell_h * rows as f64).round() as u32);
    if x + vw > img.width() + 1 || y + vh > img.height() + 1 {
        return Err(format!("viewport {} lies outside the {}x{} image", v.describe(cols, rows), img.width(), img.height()));
    }
    let (vw, vh) = (vw.min(img.width() - x), vh.min(img.height() - y));
    let sub = image::imageops::crop_imm(img, x, y, vw, vh).to_image();
    let (tw, th) = (cw * cols as u32, ch * rows as u32);
    Ok(if (vw, vh) == (tw, th) { sub } else { image::imageops::resize(&sub, tw, th, image::imageops::FilterType::Triangle) })
}
