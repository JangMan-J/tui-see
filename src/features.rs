//! Per-cell features, from exact cells or from a screenshot of a terminal viewport.
//! Shape assembly (`shapes.rs`) reads only these, so both sources produce the same kinds of objects.

use image::RgbImage;

use crate::boxchars;
use crate::screen::{Rgb, Screen, DEFAULT_BG};

/// A cell counts as a fill when its background differs from the screen background by more than this.
pub const FILL_TOLERANCE: u8 = 20;

pub struct Features {
    pub cols: usize,
    pub rows: usize,
    /// Visible foreground: a glyph, an underline, or a line.
    pub ink: Vec<bool>,
    /// A line through the cell centre: two opposite arms, or a corner of one horizontal and one vertical arm.
    pub line: Vec<bool>,
    /// Arms [left, right, up, down], meaningful where `line` is true.
    pub arms: Vec<[bool; 4]>,
    /// Background colour when it differs from the screen background.
    pub fill: Vec<Option<Rgb>>,
}

fn is_line(a: [bool; 4]) -> bool {
    let [l, r, u, d] = a;
    (l && r) || (u && d) || ((l || r) && (u || d))
}

impl Features {
    pub fn idx(&self, r: usize, c: usize) -> usize {
        r * self.cols + c
    }

    /// Exact path. Mirrors what a terminal draws: a full block is background-coloured,
    /// an underlined blank is ink, a box-drawing character is a line.
    pub fn from_screen(s: &Screen) -> Features {
        let n = s.cols * s.rows;
        let mut f = Features { cols: s.cols, rows: s.rows, ink: vec![false; n], line: vec![false; n], arms: vec![[false; 4]; n], fill: vec![None; n] };
        for r in 0..s.rows {
            for c in 0..s.cols {
                let i = f.idx(r, c);
                let cell = s.at(r, c);
                if cell.width == 0 && c > 0 {
                    // right half of a wide character: same ink and background as its left half
                    f.ink[i] = f.ink[i - 1];
                    f.fill[i] = f.fill[i - 1];
                    continue;
                }
                let ch = cell.first_char();
                let mut bg = cell.bg;
                if ch == '█' {
                    bg = cell.fg;
                } else {
                    f.ink[i] = !ch.is_whitespace() || cell.underline;
                }
                if bg.max_diff(DEFAULT_BG) > FILL_TOLERANCE {
                    f.fill[i] = Some(bg);
                }
                if let Some(a) = boxchars::arms(ch) {
                    let a = a.map(|w| w > 0);
                    if is_line(a) {
                        f.line[i] = true;
                        f.arms[i] = a;
                    }
                }
            }
        }
        f
    }

    /// Pixel path: `img` must be exactly one terminal viewport of `cols` × `rows` cells.
    /// Returns the features and the image resized to a whole number of pixels per cell.
    pub fn from_image(img: &RgbImage, cols: usize, rows: usize) -> Result<(Features, RgbImage), String> {
        let (w, h) = (img.width() as usize, img.height() as usize);
        let cw = (w as f64 / cols as f64).round() as usize;
        let ch = (h as f64 / rows as f64).round() as usize;
        if cw < 4 || ch < 8 {
            return Err(format!("{w}x{h} px for {cols}x{rows} cells gives {cw}x{ch} px per cell; need at least 4x8. Check cols and rows."));
        }
        let img = if (cw * cols, ch * rows) == (w, h) {
            img.clone()
        } else {
            image::imageops::resize(img, (cw * cols) as u32, (ch * rows) as u32, image::imageops::FilterType::Triangle)
        };
        let n = cols * rows;
        let px = |r: usize, c: usize, y: usize, x: usize| -> [u8; 3] { img.get_pixel((c * cw + x) as u32, (r * ch + y) as u32).0 };

        // Per-cell background: median of a ring 1 px inside the cell border. Glyphs rarely reach it, and blur
        // or resampling at a neighbouring fill touches at most one side of it.
        let mut cell_bg = vec![[0f32; 3]; n];
        let mut whole = vec![[0f32; 3]; n];
        let mut ring = Vec::with_capacity(2 * (cw + ch));
        let mut all = Vec::with_capacity(cw * ch);
        for r in 0..rows {
            for c in 0..cols {
                ring.clear();
                all.clear();
                for x in 0..cw {
                    ring.push(px(r, c, 1, x));
                    ring.push(px(r, c, ch - 2, x));
                }
                for y in 0..ch {
                    ring.push(px(r, c, y, 1));
                    ring.push(px(r, c, y, cw - 2));
                    for x in 0..cw {
                        all.push(px(r, c, y, x));
                    }
                }
                cell_bg[r * cols + c] = median3(&mut ring);
                whole[r * cols + c] = median3(&mut all);
            }
        }

        // Ink: far from the cell's own background, so text on coloured bands is still ink.
        let mut ink_px = vec![false; cw * ch * n];
        let mut ink_luma = Vec::new();
        for r in 0..rows {
            for c in 0..cols {
                let bg = cell_bg[r * cols + c];
                for y in 0..ch {
                    for x in 0..cw {
                        let p = px(r, c, y, x);
                        let d = (0..3).map(|k| (p[k] as f32 - bg[k]).abs()).fold(0f32, f32::max);
                        if d > 48.0 {
                            ink_px[((r * cols + c) * ch + y) * cw + x] = true;
                            ink_luma.push(Rgb(p[0], p[1], p[2]).luma());
                        }
                    }
                }
            }
        }

        // Screen background: pixels cannot name the terminal's default background. Among colours covering at
        // least 5 % of cells, take the one whose brightness is farthest from the typical ink (text is drawn at
        // the opposite extreme). The most common colour fails when panels cover more of the screen.
        let ink_luma = if ink_luma.is_empty() { 255.0 } else {
            let mid = ink_luma.len() / 2;
            *ink_luma.select_nth_unstable_by(mid, f32::total_cmp).1
        };
        let mut counts: Vec<(Rgb, usize)> = Vec::new();
        for b in &cell_bg {
            let key = Rgb(b[0] as u8, b[1] as u8, b[2] as u8);
            match counts.iter_mut().find(|(k, _)| *k == key) {
                Some((_, n)) => *n += 1,
                None => counts.push((key, 1)),
            }
        }
        let min_count = ((0.05 * n as f64).ceil() as usize).max(1);
        let mut big: Vec<Rgb> = counts.iter().filter(|(_, k)| *k >= min_count).map(|(c, _)| *c).collect();
        if big.is_empty() {
            big.push(counts.iter().max_by_key(|(_, k)| *k).map(|(c, _)| *c).unwrap_or(DEFAULT_BG));
        }
        let bg = big.into_iter().max_by(|a, b| (a.luma() - ink_luma).abs().total_cmp(&(b.luma() - ink_luma).abs())).unwrap();
        let far = |v: [f32; 3]| (v[0] - bg.0 as f32).abs().max((v[1] - bg.1 as f32).abs()).max((v[2] - bg.2 as f32).abs());

        let mut f = Features { cols, rows, ink: vec![false; n], line: vec![false; n], arms: vec![[false; 4]; n], fill: vec![None; n] };
        let (my, mx) = (ch / 2, cw / 2);
        let by = ((0.17 * ch as f64).round() as usize).max(4);
        let bx = ((0.3 * cw as f64).round() as usize).max(3);
        let ys = my.saturating_sub(by)..(my + by + 1).min(ch);
        let xs = mx.saturating_sub(bx)..(mx + bx + 1).min(cw);
        for i in 0..n {
            // A fill must differ from the background by both estimators: the ring is fooled by glyphs touching
            // the edges of small cells, the whole-cell median by dense glyphs under blur.
            if far(cell_bg[i]) > FILL_TOLERANCE as f32 && far(whole[i]) > FILL_TOLERANCE as f32 {
                let b = cell_bg[i];
                f.fill[i] = Some(Rgb(b[0].round() as u8, b[1].round() as u8, b[2].round() as u8));
            }
            let ink = |y: usize, x: usize| ink_px[(i * ch + y) * cw + x];
            let total = (0..ch).flat_map(|y| (0..cw).map(move |x| (y, x))).filter(|&(y, x)| ink(y, x)).count();
            // Glyph ink counts only inside a 1 px margin: renderers let a line in the next cell overhang the
            // shared edge by a pixel, which must not make a blank cell look inked.
            let inner = (1..ch - 1).flat_map(|y| (1..cw - 1).map(move |x| (y, x))).filter(|&(y, x)| ink(y, x)).count();
            f.ink[i] = inner >= 3;
            if !f.ink[i] {
                continue;
            }
            let row_mean = |y: usize, x0: usize, x1: usize| (x0..x1).filter(|&x| ink(y, x)).count() as f32 / (x1 - x0).max(1) as f32;
            let col_mean = |x: usize, y0: usize, y1: usize| (y0..y1).filter(|&y| ink(y, x)).count() as f32 / (y1 - y0).max(1) as f32;
            // Arms: a stroke through the cell centre that reaches the cell edge. Letters stop short of it.
            let left = ys.clone().any(|y| row_mean(y, 0, mx) >= 0.95);
            let right = ys.clone().any(|y| row_mean(y, mx + 1, cw) >= 0.95);
            let up = xs.clone().any(|x| col_mean(x, 0, my) >= 0.85);
            let down = xs.clone().any(|x| col_mean(x, my + 1, ch) >= 0.85);
            let a = [left, right, up, down];
            if !is_line(a) {
                continue;
            }
            // Stroke core: band rows / columns at least half covered on one side (double and thick lines), ±1 px.
            let (horiz, vert) = (left || right, up || down);
            let mut row_core = vec![false; ch];
            let mut col_core = vec![false; cw];
            for y in ys.clone() {
                if row_mean(y, 0, mx).max(row_mean(y, mx + 1, cw)) >= 0.5 {
                    for yy in y.saturating_sub(1)..(y + 2).min(ch) {
                        row_core[yy] = true;
                    }
                }
            }
            for x in xs.clone() {
                if col_mean(x, 0, my).max(col_mean(x, my + 1, ch)) >= 0.5 {
                    for xx in x.saturating_sub(1)..(x + 2).min(cw) {
                        col_core[xx] = true;
                    }
                }
            }
            let outside = (0..ch)
                .flat_map(|y| (0..cw).map(move |x| (y, x)))
                .filter(|&(y, x)| ink(y, x) && !((row_core[y] && horiz) || (col_core[x] && vert)))
                .count();
            if outside as f32 / total as f32 <= 0.2 {
                f.line[i] = true;
                f.arms[i] = a;
            }
        }
        Ok((f, img))
    }
}

/// Per-channel median.
fn median3(px: &mut [[u8; 3]]) -> [f32; 3] {
    let mut out = [0f32; 3];
    let mut v: Vec<u8> = Vec::with_capacity(px.len());
    for (k, o) in out.iter_mut().enumerate() {
        v.clear();
        v.extend(px.iter().map(|p| p[k]));
        v.sort_unstable();
        let m = v.len() / 2;
        *o = if v.len() % 2 == 1 { v[m] as f32 } else { (v[m - 1] as f32 + v[m] as f32) / 2.0 };
    }
    out
}
