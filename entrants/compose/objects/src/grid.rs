//! Frame parsing (entrant spec section 4.1): cells, effective styles, and objects.

use serde_json::Value;

pub type Rect = [usize; 4];

/// Effective style of one cell. Compared by value, never by style-table index.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Style {
    pub fg: String,
    pub bg: String,
    pub bold: bool,
    pub dim: bool,
    pub underline: bool,
}

#[derive(Clone, Debug)]
pub struct Cell {
    /// The grapheme as supplied: `" "` blank, `""` right half of a wide character.
    pub ch: String,
    pub style: Style,
}

impl Cell {
    /// Blank for the keyframe rules: `" "` or `""` (section 6.5).
    pub fn blank(&self) -> bool {
        self.ch.is_empty() || self.ch == " "
    }
    pub fn continuation(&self) -> bool {
        self.ch.is_empty()
    }
    /// Box-drawing or block-element cell: ends a run and is exempt from the text check.
    pub fn exempt(&self) -> bool {
        self.ch.chars().next().is_some_and(|c| ('\u{2500}'..='\u{259F}').contains(&c))
    }
    /// Glyph identity for change detection: blank and continuation compare equal (harness `sig`).
    pub fn glyph(&self) -> &str {
        if self.ch == " " { "" } else { &self.ch }
    }
}

#[derive(Clone, Debug)]
pub struct Obj {
    pub kind: String,
    pub rect: Rect,
    pub text: Option<String>,
}

impl Obj {
    /// One-row content objects: changed cells are grouped through these.
    pub fn is_leaf(&self) -> bool {
        self.rect[0] == self.rect[2] && matches!(self.kind.as_str(), "text" | "glyph" | "chip" | "row" | "cell-text")
    }
    /// Objects that give context to what lies inside them.
    pub fn is_container(&self) -> bool {
        matches!(self.kind.as_str(), "box" | "bar" | "block" | "row" | "chip")
    }
    pub fn is_fill(&self) -> bool {
        matches!(self.kind.as_str(), "bar" | "block" | "row" | "chip")
    }
}

/// Geometric wording for an object kind: shapes, not application meaning.
pub fn kind_label(kind: &str) -> &'static str {
    match kind {
        "text" => "text",
        "glyph" => "glyph",
        "chip" => "small fill",
        "row" => "filled row",
        "bar" => "full-width bar",
        "block" => "filled block",
        "box" => "box",
        "rule" => "line",
        "cell-text" => "cells",
        _ => "object",
    }
}

pub struct Grid {
    pub rows: usize,
    pub cols: usize,
    pub cells: Vec<Cell>,
    /// `None` when the frame has no `objects` field.
    pub objects: Option<Vec<Obj>>,
    /// Objects ignored because their rect or kind was malformed.
    pub invalid_objects: usize,
}

pub fn area(r: &Rect) -> usize {
    (r[2] - r[0] + 1) * (r[3] - r[1] + 1)
}

pub fn contains(outer: &Rect, inner: &Rect) -> bool {
    outer[0] <= inner[0] && inner[2] <= outer[2] && outer[1] <= inner[1] && inner[3] <= outer[3]
}

pub fn parse_rect(v: &Value, rows: usize, cols: usize) -> Option<Rect> {
    let a = v.as_array()?;
    if a.len() != 4 {
        return None;
    }
    let mut r = [0usize; 4];
    for (i, x) in a.iter().enumerate() {
        r[i] = x.as_u64()? as usize;
    }
    (r[0] <= r[2] && r[2] < rows && r[1] <= r[3] && r[3] < cols).then_some(r)
}

/// `r1`/`r1-3` and `c9`/`c9-11`.
pub fn coords(r: &Rect) -> String {
    let rows = if r[0] == r[2] { format!("r{}", r[0]) } else { format!("r{}-{}", r[0], r[2]) };
    format!("{rows} {}", cols(r[1], r[3]))
}

pub fn cols(c0: usize, c1: usize) -> String {
    if c0 == c1 { format!("c{c0}") } else { format!("c{c0}-{c1}") }
}

impl Grid {
    pub fn at(&self, r: usize, c: usize) -> &Cell {
        &self.cells[r * self.cols + c]
    }

    /// Cell at (r, c), or a blank default-style cell outside this grid (a baseline of another size).
    pub fn get(&self, r: usize, c: usize) -> Option<&Cell> {
        (r < self.rows && c < self.cols).then(|| self.at(r, c))
    }

    pub fn parse(frame: &Value, theme: &Style) -> Result<Grid, String> {
        let rows = frame.get("rows").and_then(Value::as_u64).ok_or("frame without rows")? as usize;
        let cols = frame.get("cols").and_then(Value::as_u64).ok_or("frame without cols")? as usize;
        if rows == 0 || cols == 0 {
            return Err("frame with an empty grid".into());
        }
        let cells_in = frame.get("cells").and_then(Value::as_array).ok_or("frame without cells (the entrant needs a cells source)")?;
        let table: Vec<Style> = frame
            .get("style_table")
            .and_then(Value::as_array)
            .map(|t| {
                t.iter()
                    .map(|s| Style {
                        fg: s.get("fg").and_then(Value::as_str).unwrap_or(&theme.fg).to_string(),
                        bg: s.get("bg").and_then(Value::as_str).unwrap_or(&theme.bg).to_string(),
                        bold: s.get("bold").and_then(Value::as_bool).unwrap_or(false),
                        dim: s.get("dim").and_then(Value::as_bool).unwrap_or(false),
                        underline: s.get("underline").and_then(Value::as_bool).unwrap_or(false),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mut cells = Vec::with_capacity(rows * cols);
        for r in 0..rows {
            let row = cells_in.get(r).and_then(Value::as_array);
            for c in 0..cols {
                let ch = row.and_then(|x| x.get(c)).and_then(Value::as_str).unwrap_or(" ");
                cells.push(Cell { ch: ch.to_string(), style: theme.clone() });
            }
        }
        if let Some(styles) = frame.get("styles").and_then(Value::as_array) {
            for (r, runs) in styles.iter().enumerate().take(rows) {
                for run in runs.as_array().map(Vec::as_slice).unwrap_or(&[]) {
                    let (Some(start), Some(len), Some(idx)) = (run.get(0).and_then(Value::as_u64), run.get(1).and_then(Value::as_u64), run.get(2).and_then(Value::as_u64)) else { continue };
                    let Some(st) = table.get(idx as usize) else { continue };
                    for c in start as usize..((start + len) as usize).min(cols) {
                        cells[r * cols + c].style = st.clone();
                    }
                }
            }
        }
        let mut invalid = 0;
        let objects = frame.get("objects").and_then(Value::as_array).map(|list| {
            let mut out = Vec::new();
            for o in list {
                let kind = o.get("kind").and_then(Value::as_str);
                match (kind, o.get("rect").and_then(|r| parse_rect(r, rows, cols))) {
                    (Some(k), Some(rect)) => out.push(Obj { kind: k.to_string(), rect, text: o.get("text").and_then(Value::as_str).map(str::to_string) }),
                    _ => invalid += 1,
                }
            }
            out
        });
        Ok(Grid { rows, cols, cells, objects, invalid_objects: invalid })
    }

    /// Item text for cells c0..=c1 of row r: blank as one space, continuation as nothing, and
    /// whitespace control characters as a space. Other control characters cannot appear in item
    /// text; they are returned as `Err` with the offending column.
    pub fn span_text(&self, r: usize, c0: usize, c1: usize) -> Result<String, usize> {
        let mut s = String::new();
        for c in c0..=c1 {
            let ch = &self.at(r, c).ch;
            if ch.is_empty() {
                continue;
            }
            for x in ch.chars() {
                if x.is_control() {
                    if x.is_whitespace() {
                        s.push(' ');
                    } else {
                        return Err(c);
                    }
                } else {
                    s.push(x);
                }
            }
        }
        Ok(s)
    }

    /// Like `span_text`, but non-whitespace control characters are written as `\u{..}` escapes
    /// (diff and history descriptions, where no keyframe substring rule applies).
    pub fn span_text_escaped(&self, r: usize, c0: usize, c1: usize) -> String {
        let mut s = String::new();
        for c in c0..=c1 {
            for x in self.at(r, c).ch.chars() {
                s.push_str(&escape_char(x));
            }
        }
        s
    }

    /// Fallback geometry for a frame without objects: runs joined across one blank cell, split at
    /// box-drawing and block cells (kind `cell-text`). Used only to group diff changes.
    pub fn cell_objects(&self) -> Vec<Obj> {
        let mut out = Vec::new();
        for r in 0..self.rows {
            let mut c = 0;
            while c < self.cols {
                if self.at(r, c).blank() || self.at(r, c).exempt() {
                    c += 1;
                    continue;
                }
                let start = c;
                let mut end = c;
                while c < self.cols {
                    let cell = self.at(r, c);
                    if !cell.blank() && !cell.exempt() {
                        end = c;
                        c += 1;
                    } else if cell.blank() && c + 1 < self.cols && !self.at(r, c + 1).blank() && !self.at(r, c + 1).exempt() && c == end + 1 {
                        c += 1;
                    } else {
                        break;
                    }
                }
                out.push(Obj { kind: "cell-text".into(), rect: [r, start, r, end], text: None });
                c = end + 1;
            }
        }
        out
    }

    /// End column for display: a wide character's continuation cell is included.
    pub fn display_end(&self, r: usize, c: usize) -> usize {
        if c + 1 < self.cols && self.at(r, c + 1).continuation() && !self.at(r, c).continuation() { c + 1 } else { c }
    }

    /// Trimmed content of a span: first and last non-blank columns, or `None` when all blank.
    pub fn content_bounds(&self, r: usize, c0: usize, c1: usize) -> Option<(usize, usize)> {
        let first = (c0..=c1).find(|&c| !self.at(r, c).blank())?;
        let last = (c0..=c1).rev().find(|&c| !self.at(r, c).blank())?;
        Some((first, self.display_end(r, last).min(c1)))
    }
}

pub fn escape_char(x: char) -> String {
    if x.is_control() {
        if x.is_whitespace() { " ".into() } else { format!("\\u{{{:x}}}", x as u32) }
    } else {
        x.to_string()
    }
}

pub fn escape_text(s: &str) -> String {
    s.chars().map(escape_char).collect()
}

/// Style fields that differ from `base`, as `fg #.. bg #.. bold` (empty when equal).
pub fn style_vs(st: &Style, base: &Style) -> String {
    let mut parts = Vec::new();
    if st.fg != base.fg {
        parts.push(format!("fg {}", st.fg));
    }
    if st.bg != base.bg {
        parts.push(format!("bg {}", st.bg));
    }
    for (on, b, name) in [(st.bold, base.bold, "bold"), (st.dim, base.dim, "dim"), (st.underline, base.underline, "underline")] {
        if on != b {
            parts.push(if on { name.to_string() } else { format!("not {name}") });
        }
    }
    parts.join(" ")
}

/// A style transition, listing only fields that differ: `fg #a→#b, bold off→on`.
pub fn style_transition(old: &Style, new: &Style) -> String {
    let mut parts = Vec::new();
    if old.fg != new.fg {
        parts.push(format!("fg {}→{}", old.fg, new.fg));
    }
    if old.bg != new.bg {
        parts.push(format!("bg {}→{}", old.bg, new.bg));
    }
    let onoff = |b: bool| if b { "on" } else { "off" };
    for (a, b, name) in [(old.bold, new.bold, "bold"), (old.dim, new.dim, "dim"), (old.underline, new.underline, "underline")] {
        if a != b {
            parts.push(format!("{name} {}→{}", onoff(a), onoff(b)));
        }
    }
    parts.join(", ")
}

/// Nanoseconds since run start as milliseconds with three decimals, integer arithmetic only.
pub fn ms(ns: u64) -> String {
    format!("{}.{:03} ms", ns / 1_000_000, (ns / 1_000) % 1_000)
}
