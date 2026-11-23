//! Shapes from per-cell features: fills, boxes, rules, text runs. Then numbering, zones, and containment.

use serde::Serialize;

use crate::boxchars::is_box_char;
use crate::features::{Features, FILL_TOLERANCE};
use crate::screen::{Rgb, Screen};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// Closed frame of line characters.
    Box,
    /// Fill spanning at least 90 % of the width.
    Bar,
    /// Multi-row fill.
    Block,
    /// One-row fill wider than 12 cells (a highlighted row).
    Row,
    /// One-row fill of at most 12 cells (a coloured button or tag).
    Chip,
    /// Line cells outside every box border.
    Rule,
    /// Inked cells joined across single blank cells.
    Text,
    /// One inked cell.
    Glyph,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Box => "box",
            Kind::Bar => "bar",
            Kind::Block => "block",
            Kind::Row => "row",
            Kind::Chip => "chip",
            Kind::Rule => "rule",
            Kind::Text => "text",
            Kind::Glyph => "glyph",
        }
    }

    fn is_container(self) -> bool {
        matches!(self, Kind::Box | Kind::Bar | Kind::Block | Kind::Row | Kind::Chip)
    }

    fn is_fill(self) -> bool {
        matches!(self, Kind::Bar | Kind::Block | Kind::Row | Kind::Chip)
    }

    fn order(self) -> u8 {
        match self {
            Kind::Box => 0,
            Kind::Bar | Kind::Block | Kind::Row | Kind::Chip => 1,
            Kind::Rule => 2,
            Kind::Text | Kind::Glyph => 3,
        }
    }
}

/// Inclusive cell rectangle: [row0, col0, row1, col1].
pub type Rect = [usize; 4];

fn area(q: Rect) -> usize {
    (q[2] - q[0] + 1) * (q[3] - q[1] + 1)
}

fn contains(outer: Rect, inner: Rect) -> bool {
    outer[0] <= inner[0] && outer[1] <= inner[1] && outer[2] >= inner[2] && outer[3] >= inner[3]
}

#[derive(Clone, Debug, Serialize)]
pub struct Obj {
    pub id: usize,
    pub kind: Kind,
    pub cells: Rect,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub clipped: bool,
    /// Zone letter of the centre cell.
    pub zone: char,
    /// (row, col) of the centre cell.
    pub center: (usize, usize),
    /// Smallest box or fill that contains this object.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<usize>,
    /// Centre position inside the parent, (row, col) from 0.0 to 1.0.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rel: Option<(f32, f32)>,
    /// For a fill holding exactly one text run: that run, folded into this object.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label_cells: Option<Rect>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<Rgb>,
    /// Text under the object. Box: its title. Only from cells; a screenshot carries no text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

impl Obj {
    fn new(kind: Kind, cells: Rect) -> Obj {
        Obj { id: 0, kind, cells, clipped: false, zone: 'A', center: (0, 0), parent: None, rel: None, label_cells: None, color: None, text: None }
    }
}

/// Row runs of one fill colour; identical runs on consecutive rows stack into one rectangle.
fn fill_rects(key: &[usize], cols: usize, rows: usize) -> Vec<(usize, Rect)> {
    let mut rects = Vec::new();
    let mut open: Vec<(usize, usize, usize, usize)> = Vec::new(); // (key, c0, c1, r0)
    for r in 0..rows {
        let mut runs = Vec::new();
        let mut c = 0;
        while c < cols {
            let k = key[r * cols + c];
            if k > 0 {
                let s = c;
                while c + 1 < cols && key[r * cols + c + 1] == k {
                    c += 1;
                }
                runs.push((k, s, c));
            }
            c += 1;
        }
        let mut next = Vec::new();
        for (k, c0, c1) in runs {
            match open.iter().position(|o| (o.0, o.1, o.2) == (k, c0, c1)) {
                Some(p) => next.push(open.swap_remove(p)),
                None => next.push((k, c0, c1, r)),
            }
        }
        rects.extend(open.drain(..).map(|(k, c0, c1, r0)| (k, [r0, c0, r - 1, c1])));
        open = next;
    }
    rects.extend(open.into_iter().map(|(k, c0, c1, r0)| (k, [r0, c0, rows - 1, c1])));
    rects
}

pub fn assemble(f: &Features) -> Vec<Obj> {
    let (cols, rows) = (f.cols, f.rows);
    let mut objs = Vec::new();

    // Fills: greedy colour clusters in reading order, then rectangles per cluster.
    let mut centers: Vec<Rgb> = Vec::new();
    let mut key = vec![0usize; cols * rows];
    for (i, fill) in f.fill.iter().enumerate() {
        if let Some(col) = *fill {
            let k = centers.iter().position(|c| c.max_diff(col) <= FILL_TOLERANCE).unwrap_or_else(|| {
                centers.push(col);
                centers.len() - 1
            });
            key[i] = k + 1;
        }
    }
    for (k, q) in fill_rects(&key, cols, rows) {
        let (w, h) = (q[3] - q[1] + 1, q[2] - q[0] + 1);
        let kind = if w as f64 >= 0.9 * cols as f64 { Kind::Bar } else if h > 1 { Kind::Block } else if w <= 12 { Kind::Chip } else { Kind::Row };
        let mut o = Obj::new(kind, q);
        o.color = Some(centers[k - 1]);
        objs.push(o);
    }

    // Boxes: arms drawn into a frame image of 3x3 pixels per cell. Title gaps of up to 20 cells in a
    // horizontal border are bridged. Rectangular holes in the frame are box interiors.
    let (fw, fh) = (cols * 3, rows * 3);
    let mut frame = vec![false; fw * fh];
    let mut line = f.line.clone();
    for r in 0..rows {
        for c in 0..cols {
            let i = f.idx(r, c);
            if !line[i] {
                continue;
            }
            let [l, rt, u, d] = f.arms[i];
            let (y, x) = (3 * r + 1, 3 * c + 1);
            frame[y * fw + x] = true;
            if l { frame[y * fw + x - 1] = true; }
            if rt { frame[y * fw + x + 1] = true; }
            if u { frame[(y - 1) * fw + x] = true; }
            if d { frame[(y + 1) * fw + x] = true; }
        }
        let line_cols: Vec<usize> = (0..cols).filter(|&c| line[f.idx(r, c)]).collect();
        for w in line_cols.windows(2) {
            let (a, b) = (w[0], w[1]);
            if b - a > 1 && b - a <= 21 && f.arms[f.idx(r, a)][1] && f.arms[f.idx(r, b)][0] {
                for x in 3 * a + 2..=3 * b {
                    frame[(3 * r + 1) * fw + x] = true;
                }
            }
        }
    }
    let mut border = vec![false; cols * rows];
    for hole in holes(&frame, fw, fh) {
        let [y0, x0, y1, x1] = hole;
        let q = [y0 / 3, x0 / 3, y1 / 3, x1 / 3];
        objs.push(Obj::new(Kind::Box, q));
        for c in q[1]..=q[3] {
            border[q[0] * cols + c] = true;
            border[q[2] * cols + c] = true;
        }
        for r in q[0]..=q[2] {
            border[r * cols + q[1]] = true;
            border[r * cols + q[3]] = true;
        }
    }

    // Rules: line cells off every box border, 8-connected. An isolated line cell (an em dash) is text.
    let mut seen = vec![false; cols * rows];
    for start in 0..cols * rows {
        if seen[start] || !line[start] || border[start] {
            continue;
        }
        let mut stack = vec![start];
        let mut comp = Vec::new();
        seen[start] = true;
        while let Some(i) = stack.pop() {
            comp.push(i);
            let (r, c) = (i / cols, i % cols);
            for dr in -1i32..=1 {
                for dc in -1i32..=1 {
                    let (nr, nc) = (r as i32 + dr, c as i32 + dc);
                    if nr < 0 || nc < 0 || nr >= rows as i32 || nc >= cols as i32 {
                        continue;
                    }
                    let j = nr as usize * cols + nc as usize;
                    if !seen[j] && line[j] && !border[j] {
                        seen[j] = true;
                        stack.push(j);
                    }
                }
            }
        }
        if comp.len() >= 2 {
            let rs = comp.iter().map(|i| i / cols);
            let cs = comp.iter().map(|i| i % cols);
            objs.push(Obj::new(Kind::Rule, [rs.clone().min().unwrap(), cs.clone().min().unwrap(), rs.max().unwrap(), cs.max().unwrap()]));
        } else {
            line[start] = false;
        }
    }

    // Text: inked non-line cells per row, joined across one blank cell, split at line cells and wherever the
    // background colour changes (a powerline prompt is several segments, not one sentence).
    for r in 0..rows {
        let mut run: Option<(usize, usize)> = None;
        let (mut run_key, mut gap) = (0, false);
        for c in 0..=cols {
            let i = r * cols + c.min(cols - 1);
            let k = if c < cols { key[i] } else { usize::MAX };
            let same = run.is_some() && k == run_key;
            let textish = c < cols && f.ink[i] && !line[i];
            if textish && (run.is_none() || same) {
                run = Some(run.map_or((c, c), |(s, _)| (s, c)));
                (run_key, gap) = (k, false);
            } else if same && c < cols && !line[i] && !gap {
                gap = true;
            } else {
                if let Some((s, e)) = run.take() {
                    objs.push(Obj::new(if s == e { Kind::Glyph } else { Kind::Text }, [r, s, r, e]));
                }
                gap = false;
                if textish {
                    (run, run_key) = (Some((c, c)), k);
                }
            }
        }
    }
    objs
}

/// Bounding rectangles [y0, x0, y1, x1] of rectangular holes: 4-connected background regions of the frame
/// that do not touch the image edge, at least 5x2 px, whose bounding-box edges are at least 90 % theirs.
fn holes(frame: &[bool], w: usize, h: usize) -> Vec<Rect> {
    let mut label = vec![0u32; w * h];
    let mut out = Vec::new();
    let mut next = 0u32;
    for start in 0..w * h {
        if frame[start] || label[start] != 0 {
            continue;
        }
        next += 1;
        label[start] = next;
        let mut stack = vec![start];
        let (mut y0, mut x0, mut y1, mut x1) = (usize::MAX, usize::MAX, 0, 0);
        let mut edge = false;
        while let Some(i) = stack.pop() {
            let (y, x) = (i / w, i % w);
            (y0, x0, y1, x1) = (y0.min(y), x0.min(x), y1.max(y), x1.max(x));
            edge |= y == 0 || x == 0 || y == h - 1 || x == w - 1;
            let mut push = |j: usize| {
                if !frame[j] && label[j] == 0 {
                    label[j] = next;
                    stack.push(j);
                }
            };
            if x > 0 { push(i - 1); }
            if x + 1 < w { push(i + 1); }
            if y > 0 { push(i - w); }
            if y + 1 < h { push(i + w); }
        }
        if edge || x1 - x0 + 1 < 5 || y1 - y0 + 1 < 2 {
            continue;
        }
        let perimeter: Vec<usize> = (x0..=x1)
            .flat_map(|x| [y0 * w + x, y1 * w + x])
            .chain((y0..=y1).flat_map(|y| [y * w + x0, y * w + x1]))
            .collect();
        let own = perimeter.iter().filter(|&&i| label[i] == next).count();
        if own as f64 >= 0.9 * perimeter.len() as f64 {
            out.push([y0, x0, y1, x1]);
        }
    }
    out
}

pub struct Zones {
    pub rows: usize,
    pub cols: usize,
    pub row_edges: Vec<usize>,
    pub col_edges: Vec<usize>,
}

impl Zones {
    pub fn new(zr: usize, zc: usize, rows: usize, cols: usize) -> Zones {
        let edges = |n: usize, k: usize| (0..=k).map(|i| ((n * i) as f64 / k as f64).round() as usize).collect();
        Zones { rows: zr, cols: zc, row_edges: edges(rows, zr), col_edges: edges(cols, zc) }
    }

    pub fn letter(&self, zi: usize, zj: usize) -> char {
        (b'A' + (zi * self.cols + zj) as u8) as char
    }

    pub fn at(&self, r: usize, c: usize) -> char {
        let zi = (0..self.rows).find(|&i| r < self.row_edges[i + 1]).unwrap_or(self.rows - 1);
        let zj = (0..self.cols).find(|&j| c < self.col_edges[j + 1]).unwrap_or(self.cols - 1);
        self.letter(zi, zj)
    }
}

pub(crate) fn relative_center((row, col): (usize, usize), parent: Rect) -> (f32, f32) {
    let [top, left, bottom, right] = parent;
    let fraction = |v: usize, a: usize, b: usize| (((v - a) as f32 / (b - a).max(1) as f32) * 100.0).round() / 100.0;
    (fraction(row, top, bottom), fraction(col, left, right))
}

/// Fold single labels into their fill, number in reading order, assign zones, containment and relative position.
pub fn annotate(mut objs: Vec<Obj>, zones: &Zones) -> Vec<Obj> {
    let parent_of = |objs: &[Obj], o: usize| -> Option<usize> {
        objs.iter()
            .enumerate()
            .filter(|(p, q)| *p != o && q.kind.is_container() && q.cells != objs[o].cells && contains(q.cells, objs[o].cells))
            .min_by_key(|(_, q)| area(q.cells))
            .map(|(p, _)| p)
    };
    // A one-row fill holding exactly one text run is one object (a button, a highlighted row).
    let mut fold = Vec::new();
    for i in 0..objs.len() {
        if !matches!(objs[i].kind, Kind::Chip | Kind::Row) {
            continue;
        }
        let kids: Vec<usize> = (0..objs.len())
            .filter(|&k| matches!(objs[k].kind, Kind::Text | Kind::Glyph) && parent_of(&objs, k) == Some(i))
            .collect();
        if kids.len() == 1 {
            fold.push((i, kids[0]));
        }
    }
    for &(i, k) in &fold {
        objs[i].label_cells = Some(objs[k].cells);
    }
    let removed: Vec<usize> = fold.iter().map(|&(_, k)| k).collect();
    let mut objs: Vec<Obj> = objs.into_iter().enumerate().filter(|(i, _)| !removed.contains(i)).map(|(_, o)| o).collect();

    objs.sort_by_key(|o| (o.cells[0], o.cells[1], o.kind.order()));
    for (n, o) in objs.iter_mut().enumerate() {
        let [r0, c0, r1, c1] = o.cells;
        o.id = n + 1;
        o.center = ((r0 + r1) / 2, (c0 + c1) / 2);
        o.zone = zones.at(o.center.0, o.center.1);
    }
    for i in 0..objs.len() {
        if let Some(p) = parent_of(&objs, i) {
            objs[i].parent = Some(objs[p].id);
            objs[i].rel = Some(relative_center(objs[i].center, objs[p].cells));
        }
    }
    objs
}

/// Attach the text under each object (exact path only).
pub fn attach_text(objs: &mut [Obj], s: &Screen) {
    for o in objs.iter_mut() {
        let [r0, c0, r1, c1] = o.label_cells.unwrap_or(o.cells);
        o.text = match o.kind {
            Kind::Rule => None,
            Kind::Box => Some(s.text(r0, c0, c1).chars().filter(|&ch| !is_box_char(ch)).collect::<String>().trim().to_string()),
            _ if o.kind.is_fill() && o.label_cells.is_none() && r1 > r0 => None,
            _ => Some((r0..=r1).map(|r| s.text(r, c0, c1).trim().to_string()).collect::<Vec<_>>().join("\n")),
        };
        if o.text.as_deref() == Some("") {
            o.text = None;
        }
    }
}
