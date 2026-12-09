//! Rasterize cells with a monospace font, and draw the overlay: lettered zones, rulers, numbered objects.

use std::path::PathBuf;
use std::process::Command;

use ab_glyph::{Font, FontVec, PxScale, ScaleFont};
use image::{Rgb as Px, RgbImage};

use crate::boxchars;
use crate::screen::{Rgb, Screen, DEFAULT_BG};
use crate::shapes::{Kind, Obj, Zones};

pub struct Fonts {
    faces: Vec<FontVec>,
    pub cw: usize,
    pub ch: usize,
    px: f32,
    ascent: f32,
}

const EMBEDDED_MONO: &[u8] = include_bytes!(
    "../vendor/tui-test/crates/tui-test/assets/jetbrains-mono/JetBrainsMono-Regular.ttf"
);

const SYSTEM_MONO_PATHS: &[&str] = &[
    "/System/Library/Fonts/SFNSMono.ttf",
    "/System/Library/Fonts/Menlo.ttc",
    "/System/Library/Fonts/Monaco.ttf",
    "/System/Library/Fonts/Supplemental/Courier New.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
    "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
    "/usr/share/fonts/truetype/liberation/LiberationMono-Regular.ttf",
    "/usr/share/fonts/noto/NotoSansMono-Regular.ttf",
];

const SYSTEM_FALLBACK_PATHS: &[&str] = &[
    "/System/Library/Fonts/Apple Symbols.ttf",
    "/System/Library/Fonts/STHeiti Medium.ttc",
];

fn fc_match(pattern: &str) -> Option<PathBuf> {
    let out = Command::new("fc-match").args(["-f", "%{file}", pattern]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let path = PathBuf::from(String::from_utf8(out.stdout).ok()?.trim());
    path.is_file().then_some(path)
}

impl Fonts {
    /// `TUISEE_FONT` names the primary font file.
    /// Otherwise prefers `Adwaita Mono` or fontconfig's `monospace`, then common
    /// macOS/Linux system monospace fonts, and finally the bundled JetBrains Mono.
    /// A few common fonts back it up for missing glyphs.
    pub fn load(px: f32) -> Result<Fonts, String> {
        let mut paths: Vec<PathBuf> = Vec::new();
        let mut faces: Vec<FontVec> = Vec::new();
        if let Some(p) = std::env::var_os("TUISEE_FONT") {
            let path = PathBuf::from(p);
            let data = std::fs::read(&path)
                .map_err(|e| format!("cannot read TUISEE_FONT {}: {e}", path.display()))?;
            let face = FontVec::try_from_vec_and_index(data, 0)
                .map_err(|_| format!("cannot load font {}", path.display()))?;
            paths.push(path);
            faces.push(face);
        } else {
            let discovered = fc_match("Adwaita Mono")
                .filter(|p| p.to_string_lossy().contains("AdwaitaMono"))
                .or_else(|| fc_match("monospace"))
                .or_else(|| SYSTEM_MONO_PATHS.iter().map(PathBuf::from).find(|p| p.is_file()));
            if let Some(p) = discovered {
                if let Some(face) = std::fs::read(&p)
                    .ok()
                    .and_then(|data| FontVec::try_from_vec_and_index(data, 0).ok())
                {
                    paths.push(p);
                    faces.push(face);
                }
            }
            if faces.is_empty() {
                let face = FontVec::try_from_vec_and_index(EMBEDDED_MONO.to_vec(), 0)
                    .map_err(|_| "cannot load bundled JetBrains Mono font".to_string())?;
                faces.push(face);
            }
        }
        for fallback in ["DejaVu Sans Mono", "Noto Sans Mono", "Noto Sans Symbols 2", "Noto Sans CJK SC"] {
            if let Some(p) = fc_match(fallback) {
                if !paths.contains(&p) {
                    if let Some(face) = std::fs::read(&p)
                        .ok()
                        .and_then(|data| FontVec::try_from_vec_and_index(data, 0).ok())
                    {
                        paths.push(p);
                        faces.push(face);
                    }
                }
            }
        }
        for p in SYSTEM_FALLBACK_PATHS.iter().map(PathBuf::from) {
            if p.is_file() && !paths.contains(&p) {
                if let Some(face) = std::fs::read(&p)
                    .ok()
                    .and_then(|data| FontVec::try_from_vec_and_index(data, 0).ok())
                {
                    paths.push(p);
                    faces.push(face);
                }
            }
        }
        let scaled = faces[0].as_scaled(PxScale::from(px));
        let cw = scaled.h_advance(faces[0].glyph_id('M')).round().max(1.0) as usize;
        let ch = (scaled.ascent() - scaled.descent()).round().max(1.0) as usize;
        let ascent = scaled.ascent();
        Ok(Fonts { faces, cw, ch, px, ascent })
    }

    fn face_for(&self, c: char) -> Option<&FontVec> {
        self.faces.iter().find(|f| f.glyph_id(c).0 != 0)
    }

    /// Draw `c` with its top-left at (x, y), at `px` size; returns whether a glyph existed.
    fn glyph(&self, img: &mut RgbImage, c: char, x: f32, y: f32, px: f32, color: Rgb) -> bool {
        let Some(face) = self.face_for(c) else { return false };
        let ascent = self.ascent * px / self.px;
        let g = face.glyph_id(c).with_scale_and_position(PxScale::from(px), ab_glyph::point(x, y + ascent));
        if let Some(o) = face.outline_glyph(g) {
            let b = o.px_bounds();
            o.draw(|gx, gy, cov| {
                let (px_x, px_y) = (b.min.x as i32 + gx as i32, b.min.y as i32 + gy as i32);
                blend(img, px_x, px_y, color, cov);
            });
        }
        true
    }

    /// Draw a string; returns its advance width.
    pub fn text(&self, img: &mut RgbImage, s: &str, x: f32, y: f32, px: f32, color: Rgb) -> f32 {
        let mut pen = x;
        for c in s.chars() {
            self.glyph(img, c, pen, y, px, color);
            pen += self.advance(c, px);
        }
        pen - x
    }

    pub fn advance(&self, c: char, px: f32) -> f32 {
        self.face_for(c).map(|f| f.as_scaled(PxScale::from(px)).h_advance(f.glyph_id(c))).unwrap_or(px * 0.6)
    }
}

fn blend(img: &mut RgbImage, x: i32, y: i32, c: Rgb, a: f32) {
    if x < 0 || y < 0 || x >= img.width() as i32 || y >= img.height() as i32 || a <= 0.0 {
        return;
    }
    let p = img.get_pixel_mut(x as u32, y as u32);
    let a = a.min(1.0);
    let m = |b: u8, f: u8| (b as f32 + (f as f32 - b as f32) * a).round() as u8;
    *p = Px([m(p[0], c.0), m(p[1], c.1), m(p[2], c.2)]);
}

fn fill_rect(img: &mut RgbImage, x: i32, y: i32, w: i32, h: i32, c: Rgb, a: f32) {
    for yy in y.max(0)..(y + h).min(img.height() as i32) {
        for xx in x.max(0)..(x + w).min(img.width() as i32) {
            blend(img, xx, yy, c, a);
        }
    }
}

fn stroke_rect(img: &mut RgbImage, x: i32, y: i32, w: i32, h: i32, t: i32, c: Rgb) {
    fill_rect(img, x, y, w, t, c, 1.0);
    fill_rect(img, x, y + h - t, w, t, c, 1.0);
    fill_rect(img, x, y, t, h, c, 1.0);
    fill_rect(img, x + w - t, y, t, h, c, 1.0);
}

/// Box-drawing character as lines from the cell centre, the way terminals draw them, so borders join.
fn draw_arms(img: &mut RgbImage, x0: i32, y0: i32, cw: i32, ch: i32, arms: [u8; 4], c: Rgb) {
    let t = ((cw as f32) / 10.0).round().max(1.0) as i32;
    let (mx, my) = (x0 + cw / 2, y0 + ch / 2);
    let gap = t + 1;
    for (dir, w) in arms.into_iter().enumerate() {
        let offsets: Vec<(i32, i32)> = match w {
            0 => continue,
            1 => vec![(0, t)],
            2 => vec![(0, 2 * t + 1)],
            _ => vec![(-gap, t), (gap, t)],
        };
        for (off, th) in offsets {
            let reach = if w == 3 { gap + t } else { th / 2 + 1 };
            match dir {
                0 => fill_rect(img, x0, my + off - th / 2, mx - x0 + reach, th, c, 1.0),
                1 => fill_rect(img, mx - reach + 1, my + off - th / 2, x0 + cw - mx + reach - 1, th, c, 1.0),
                2 => fill_rect(img, mx + off - th / 2, y0, th, my - y0 + reach, c, 1.0),
                _ => fill_rect(img, mx + off - th / 2, my - reach + 1, th, y0 + ch - my + reach - 1, c, 1.0),
            }
        }
    }
}

/// Rasterize cells: background, then box lines and block elements as shapes, other characters with the font.
pub fn render_screen(s: &Screen, fonts: &Fonts) -> RgbImage {
    let (cw, ch) = (fonts.cw as i32, fonts.ch as i32);
    let mut img = RgbImage::from_pixel(s.cols as u32 * cw as u32, s.rows as u32 * ch as u32, Px([DEFAULT_BG.0, DEFAULT_BG.1, DEFAULT_BG.2]));
    for r in 0..s.rows {
        for c in 0..s.cols {
            let cell = s.at(r, c);
            if cell.width == 0 {
                continue;
            }
            let (x, y, w) = (c as i32 * cw, r as i32 * ch, cell.width.max(1) as i32 * cw);
            let fg = if cell.dim { cell.fg.mix(cell.bg, 0.5) } else { cell.fg };
            fill_rect(&mut img, x, y, w, ch, cell.bg, 1.0);
            let glyph = cell.first_char();
            match glyph {
                ' ' => {}
                '█' => fill_rect(&mut img, x, y, w, ch, fg, 1.0),
                '▀' => fill_rect(&mut img, x, y, w, ch / 2, fg, 1.0),
                '▄' => fill_rect(&mut img, x, y + ch / 2, w, ch - ch / 2, fg, 1.0),
                '▌' => fill_rect(&mut img, x, y, w / 2, ch, fg, 1.0),
                '▐' => fill_rect(&mut img, x + w / 2, y, w - w / 2, ch, fg, 1.0),
                '░' | '▒' | '▓' => fill_rect(&mut img, x, y, w, ch, fg, match glyph { '░' => 0.25, '▒' => 0.5, _ => 0.75 }),
                _ => match boxchars::arms(glyph).filter(|_| boxchars::is_box_char(glyph)) {
                    Some(a) => draw_arms(&mut img, x, y, cw, ch, a, fg),
                    None => {
                        let drawn = cell.ch.is_empty() || fonts.glyph(&mut img, glyph, x as f32, y as f32, fonts.px, fg);
                        if !drawn {
                            stroke_rect(&mut img, x + 2, y + ch / 4, w - 4, ch / 2, 1, fg); // missing glyph
                        }
                    }
                },
            }
            if cell.underline {
                fill_rect(&mut img, x, y + ch - 2, w, 1, fg, 1.0);
            }
        }
    }
    img
}

fn kind_color(k: Kind) -> Rgb {
    match k {
        Kind::Box => Rgb(0, 160, 255),
        Kind::Bar | Kind::Block | Kind::Row | Kind::Chip => Rgb(255, 200, 0),
        Kind::Rule => Rgb(255, 120, 0),
        Kind::Text => Rgb(90, 220, 90),
        Kind::Glyph => Rgb(255, 90, 255),
    }
}

pub const TOP: i32 = 22;
pub const LEFT: i32 = 56;

/// Screen image framed by rulers (columns every 5, every row), with zone lines and letters, and
/// numbered object outlines. Tags sit left of each object, or at a box's top-right corner.
pub fn overlay(screen: &RgbImage, cols: usize, rows: usize, objs: &[Obj], zones: &Zones, fonts: &Fonts) -> RgbImage {
    overlay_region(screen, cols, rows, objs, zones, fonts, [0, 0, rows - 1, cols - 1])
}

/// Draw the selected cells using absolute screen coordinates for the rulers and zone labels.
pub fn overlay_region(screen: &RgbImage, cols: usize, rows: usize, objs: &[Obj], zones: &Zones, fonts: &Fonts, region: [usize; 4]) -> RgbImage {
    let [top, left, bottom, right] = region;
    let (cw, ch) = (screen.width() as f32 / cols as f32, screen.height() as f32 / rows as f32);
    let (px, py) = (|c: f32| (c * cw).round() as i32, |r: f32| (r * ch).round() as i32);
    let (x0, y0) = (px(left as f32), py(top as f32));
    let (sw, sh) = (px((right + 1) as f32) - x0, py((bottom + 1) as f32) - y0);
    let mut img = RgbImage::from_pixel((sw + LEFT + 4) as u32, (sh + TOP + 4) as u32, Px([12, 12, 12]));
    let crop = image::imageops::crop_imm(screen, x0 as u32, y0 as u32, sw as u32, sh as u32);
    image::imageops::replace(&mut img, &*crop, LEFT as i64, TOP as i64);
    let (cx, cy) = (|c: f32| LEFT + px(c) - x0, |r: f32| TOP + py(r) - y0);
    let ruler = Rgb(200, 200, 200);
    let small = 11.0;
    for c in left..=right {
        let x = cx(c as f32 + 0.5);
        fill_rect(&mut img, x, TOP - 4, 1, 3, Rgb(140, 140, 140), 1.0);
        if c % 5 == 0 || c == left {
            let label = c.to_string();
            let w = fonts.text(&mut RgbImage::new(1, 1), &label, 0.0, 0.0, small, ruler);
            fonts.text(&mut img, &label, x as f32 - w / 2.0, 2.0, small, ruler);
        }
    }
    for r in top..=bottom {
        let label = r.to_string();
        fonts.text(&mut img, &label, 2.0, cy(r as f32 + 0.5) as f32 - small * 0.6, small, ruler);
    }
    let zone = Rgb(255, 0, 255);
    for &e in &zones.col_edges[1..zones.col_edges.len() - 1] {
        if e < left || e > right { continue; }
        fill_rect(&mut img, cx(e as f32) - 1, TOP, 2, sh, zone, 0.45);
    }
    for &e in &zones.row_edges[1..zones.row_edges.len() - 1] {
        if e < top || e > bottom { continue; }
        fill_rect(&mut img, LEFT, cy(e as f32) - 1, sw, 2, zone, 0.45);
    }
    for zi in 0..zones.rows {
        for zj in 0..zones.cols {
            if zones.col_edges[zj] > right || zones.col_edges[zj+1] <= left ||
               zones.row_edges[zi] > bottom || zones.row_edges[zi+1] <= top { continue; }
            let (x, y) = (cx(zones.col_edges[zj].max(left) as f32), cy(zones.row_edges[zi].max(top) as f32));
            let letter = zones.letter(zi, zj).to_string();
            fill_rect(&mut img, x, y, 17, 19, Rgb(120, 0, 120), 0.6);
            fonts.text(&mut img, &letter, x as f32 + 3.0, y as f32 + 1.0, 15.0, Rgb(255, 220, 255));
        }
    }
    for o in objs {
        let [r0, c0, r1, c1] = o.cells;
        let (x, y) = (cx(c0 as f32), cy(r0 as f32));
        let (w, h) = (cx(c1 as f32 + 1.0) - x, cy(r1 as f32 + 1.0) - y);
        stroke_rect(&mut img, x, y, w, h, if o.kind == Kind::Box { 2 } else { 1 }, kind_color(o.kind));
    }
    for o in objs {
        let [r0, c0, r1, c1] = o.cells;
        let (x, y) = (cx(c0 as f32), cy(r0 as f32));
        let (w, h) = (cx(c1 as f32 + 1.0) - x, cy(r1 as f32 + 1.0) - y);
        let tag = o.id.to_string();
        let tw = fonts.text(&mut RgbImage::new(1, 1), &tag, 0.0, 0.0, small, Rgb(0, 0, 0)).ceil() as i32 + 3;
        let th = 13;
        let (mut tx, ty) = if o.kind == Kind::Box { (x + w - tw - 3, y + 2) } else { (x - tw - 1, y + (h - th) / 2) };
        if tx < 20 {
            tx = x + w + 1;
        }
        fill_rect(&mut img, tx, ty, tw, th, kind_color(o.kind), 1.0);
        fonts.text(&mut img, &tag, tx as f32 + 1.5, ty as f32, small, Rgb(0, 0, 0));
    }
    img
}

pub const DELTA_TOP: i32 = 38;

/// Compute the padded crop rectangle `[r0, c0, r1, c1]` (inclusive) around `changed_rects`.
pub fn delta_crop_rect(changed_rects: &[[usize; 4]], rows: usize, cols: usize, pad: usize) -> Option<[usize; 4]> {
    if changed_rects.is_empty() || rows == 0 || cols == 0 {
        return None;
    }
    let min_r = changed_rects.iter().map(|r| r[0]).min()?;
    let min_c = changed_rects.iter().map(|r| r[1]).min()?;
    let max_r = changed_rects.iter().map(|r| r[2]).max()?.min(rows - 1);
    let max_c = changed_rects.iter().map(|r| r[3]).max()?.min(cols - 1);
    Some([
        min_r.saturating_sub(pad),
        min_c.saturating_sub(pad),
        (max_r + pad).min(rows - 1),
        (max_c + pad).min(cols - 1),
    ])
}

/// Rasterize only the cropped bounding box of changed regions, with exact cell coordinates stamped
/// in the header, absolute row/column rulers, changed-cell highlights, and numbered object overlays.
pub fn render_delta_overlay(
    s: &Screen,
    changed_rects: &[[usize; 4]],
    objs: &[Obj],
    pad: usize,
    fonts: &Fonts,
) -> Option<(RgbImage, [usize; 4], [usize; 4])> {
    let crop = delta_crop_rect(changed_rects, s.rows, s.cols, pad)?;
    let [cr0, cc0, cr1, cc1] = crop;
    let min_r = changed_rects.iter().map(|r| r[0]).min()?;
    let min_c = changed_rects.iter().map(|r| r[1]).min()?;
    let max_r = changed_rects.iter().map(|r| r[2]).max()?.min(s.rows - 1);
    let max_c = changed_rects.iter().map(|r| r[3]).max()?.min(s.cols - 1);
    let changed_bbox = [min_r, min_c, max_r, max_c];

    let (cw, ch) = (fonts.cw as i32, fonts.ch as i32);
    let crop_cols = cc1 - cc0 + 1;
    let crop_rows = cr1 - cr0 + 1;
    let (sw, sh) = (crop_cols as i32 * cw, crop_rows as i32 * ch);

    // Ensure minimum width so the stamped coordinate header is never clipped.
    let header_str = format!("DELTA r{cr0}-{cr1} c{cc0}-{cc1} (changed r{min_r}-{max_r} c{min_c}-{max_c})");
    let small = 11.0;
    let header_w = fonts.text(&mut RgbImage::new(1, 1), &header_str, 0.0, 0.0, small, Rgb(255, 255, 255)).ceil() as i32 + 16;
    let canvas_w = (sw + LEFT + 8).max(header_w + 8) as u32;
    let canvas_h = (sh + DELTA_TOP + 6) as u32;

    let mut sub_img = RgbImage::from_pixel(sw as u32, sh as u32, Px([DEFAULT_BG.0, DEFAULT_BG.1, DEFAULT_BG.2]));
    for r in cr0..=cr1 {
        for c in cc0..=cc1 {
            let cell = s.at(r, c);
            if cell.width == 0 {
                continue;
            }
            let (x, y, w) = ((c - cc0) as i32 * cw, (r - cr0) as i32 * ch, cell.width.max(1) as i32 * cw);
            let fg = if cell.dim { cell.fg.mix(cell.bg, 0.5) } else { cell.fg };
            fill_rect(&mut sub_img, x, y, w, ch, cell.bg, 1.0);
            let glyph = cell.first_char();
            match glyph {
                ' ' => {}
                '█' => fill_rect(&mut sub_img, x, y, w, ch, fg, 1.0),
                '▀' => fill_rect(&mut sub_img, x, y, w, ch / 2, fg, 1.0),
                '▄' => fill_rect(&mut sub_img, x, y + ch / 2, w, ch - ch / 2, fg, 1.0),
                '▌' => fill_rect(&mut sub_img, x, y, w / 2, ch, fg, 1.0),
                '▐' => fill_rect(&mut sub_img, x + w / 2, y, w - w / 2, ch, fg, 1.0),
                '░' | '▒' | '▓' => fill_rect(&mut sub_img, x, y, w, ch, fg, match glyph { '░' => 0.25, '▒' => 0.5, _ => 0.75 }),
                _ => match boxchars::arms(glyph).filter(|_| boxchars::is_box_char(glyph)) {
                    Some(a) => draw_arms(&mut sub_img, x, y, cw, ch, a, fg),
                    None => {
                        let drawn = cell.ch.is_empty() || fonts.glyph(&mut sub_img, glyph, x as f32, y as f32, fonts.px, fg);
                        if !drawn {
                            stroke_rect(&mut sub_img, x + 2, y + ch / 4, w - 4, ch / 2, 1, fg);
                        }
                    }
                },
            }
            if cell.underline {
                fill_rect(&mut sub_img, x, y + ch - 2, w, 1, fg, 1.0);
            }
        }
    }

    let mut img = RgbImage::from_pixel(canvas_w, canvas_h, Px([12, 12, 12]));
    // Stamp coordinate banner in the top header strip.
    fill_rect(&mut img, 0, 0, canvas_w as i32, 17, Rgb(24, 34, 48), 1.0);
    fonts.text(&mut img, &header_str, 6.0, 2.0, small, Rgb(110, 220, 255));

    image::imageops::replace(&mut img, &sub_img, LEFT as i64, DELTA_TOP as i64);
    let cx = |c_abs: f32| LEFT + ((c_abs - cc0 as f32) * cw as f32).round() as i32;
    let cy = |r_abs: f32| DELTA_TOP + ((r_abs - cr0 as f32) * ch as f32).round() as i32;

    let ruler = Rgb(200, 200, 200);
    for c in cc0..=cc1 {
        let x = cx(c as f32 + 0.5);
        fill_rect(&mut img, x, DELTA_TOP - 4, 1, 3, Rgb(140, 140, 140), 1.0);
        if c == cc0 || c == cc1 || c % 5 == 0 {
            let label = c.to_string();
            let w = fonts.text(&mut RgbImage::new(1, 1), &label, 0.0, 0.0, small, ruler);
            fonts.text(&mut img, &label, x as f32 - w / 2.0, 19.0, small, ruler);
        }
    }
    for r in cr0..=cr1 {
        let label = r.to_string();
        fonts.text(&mut img, &label, 2.0, cy(r as f32 + 0.5) as f32 - small * 0.6, small, ruler);
    }

    // Highlight changed rects inside the crop.
    for &[r0, c0, r1, c1] in changed_rects {
        let (rr0, cc_0, rr1, cc_1) = (r0.max(cr0), c0.max(cc0), r1.min(cr1), c1.min(cc1));
        if rr0 <= rr1 && cc_0 <= cc_1 {
            let (x, y) = (cx(cc_0 as f32), cy(rr0 as f32));
            let (w, h) = (cx(cc_1 as f32 + 1.0) - x, cy(rr1 as f32 + 1.0) - y);
            fill_rect(&mut img, x, y, w, h, Rgb(255, 200, 0), 0.10);
            stroke_rect(&mut img, x, y, w, h, 1, Rgb(255, 180, 0));
        }
    }

    // Draw intersecting numbered objects with their exact full-screen IDs.
    let intersecting: Vec<&Obj> = objs
        .iter()
        .filter(|o| {
            let [r0, c0, r1, c1] = o.cells;
            r0 <= cr1 && r1 >= cr0 && c0 <= cc1 && c1 >= cc0
        })
        .collect();
    for o in &intersecting {
        let [r0, c0, r1, c1] = o.cells;
        let (rr0, cc_0, rr1, cc_1) = (r0.max(cr0), c0.max(cc0), r1.min(cr1), c1.min(cc1));
        let (x, y) = (cx(cc_0 as f32), cy(rr0 as f32));
        let (w, h) = (cx(cc_1 as f32 + 1.0) - x, cy(rr1 as f32 + 1.0) - y);
        stroke_rect(&mut img, x, y, w, h, if o.kind == Kind::Box { 2 } else { 1 }, kind_color(o.kind));
    }
    for o in &intersecting {
        let [r0, c0, r1, c1] = o.cells;
        let (rr0, cc_0, rr1, cc_1) = (r0.max(cr0), c0.max(cc0), r1.min(cr1), c1.min(cc1));
        let (x, y) = (cx(cc_0 as f32), cy(rr0 as f32));
        let (w, h) = (cx(cc_1 as f32 + 1.0) - x, cy(rr1 as f32 + 1.0) - y);
        let tag = o.id.to_string();
        let tw = fonts.text(&mut RgbImage::new(1, 1), &tag, 0.0, 0.0, small, Rgb(0, 0, 0)).ceil() as i32 + 3;
        let th = 13;
        let (mut tx, ty) = if o.kind == Kind::Box { (x + w - tw - 3, y + 2) } else { (x - tw - 1, y + (h - th) / 2) };
        if tx < 20 {
            tx = x + w + 1;
        }
        fill_rect(&mut img, tx, ty, tw, th, kind_color(o.kind), 1.0);
        fonts.text(&mut img, &tag, tx as f32 + 1.5, ty as f32, small, Rgb(0, 0, 0));
    }
    Some((img, crop, changed_bbox))
}

/// Crop an unannotated clean terminal region `[top, left, bottom, right]` (inclusive cells).
/// When `min_px` is set and the raw crop is smaller on either axis, integer nearest-neighbor
/// upscaling keeps crisp glyph and border edges while satisfying vision-model patch floors.
pub fn crop_clean_region(
    screen: &RgbImage,
    cols: usize,
    rows: usize,
    region: [usize; 4],
    min_px: Option<(u32, u32)>,
) -> RgbImage {
    let [top, left, bottom, right] = region;
    let cw = screen.width() as f32 / cols.max(1) as f32;
    let ch = screen.height() as f32 / rows.max(1) as f32;
    let x0 = ((left as f32) * cw).round().max(0.0) as u32;
    let y0 = ((top as f32) * ch).round().max(0.0) as u32;
    let x1 = (((right + 1) as f32) * cw).round().min(screen.width() as f32) as u32;
    let y1 = (((bottom + 1) as f32) * ch).round().min(screen.height() as f32) as u32;
    let sw = x1.saturating_sub(x0).max(1);
    let sh = y1.saturating_sub(y0).max(1);
    let cropped = image::imageops::crop_imm(screen, x0, y0, sw, sh).to_image();
    if let Some((min_w, min_h)) = min_px {
        if sw < min_w || sh < min_h {
            let sx = min_w.div_ceil(sw);
            let sy = min_h.div_ceil(sh);
            let scale = sx.max(sy).clamp(2, 8);
            return image::imageops::resize(
                &cropped,
                sw * scale,
                sh * scale,
                image::imageops::FilterType::Nearest,
            );
        }
    }
    cropped
}
