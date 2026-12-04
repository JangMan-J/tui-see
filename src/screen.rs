//! Terminal cell grid. Parses styled viewport rows and persistent ANSI terminal state.

use serde::{Serialize, Deserialize};
use std::collections::BTreeSet;
use std::fmt::Write as _;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    pub fn max_diff(self, other: Rgb) -> u8 {
        let d = |a: u8, b: u8| a.abs_diff(b);
        d(self.0, other.0).max(d(self.1, other.1)).max(d(self.2, other.2))
    }

    pub fn luma(self) -> f32 {
        0.299 * self.0 as f32 + 0.587 * self.1 as f32 + 0.114 * self.2 as f32
    }

    pub fn mix(self, other: Rgb, t: f32) -> Rgb {
        let m = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
        Rgb(m(self.0, other.0), m(self.1, other.1), m(self.2, other.2))
    }
}

/// Theme used to render cells. Only the default colours matter for detection.
pub const DEFAULT_FG: Rgb = Rgb(204, 204, 204);
pub const DEFAULT_BG: Rgb = Rgb(28, 28, 30);

const BASE16: [Rgb; 16] = [
    Rgb(0, 0, 0),
    Rgb(205, 0, 0),
    Rgb(0, 205, 0),
    Rgb(205, 205, 0),
    Rgb(0, 0, 238),
    Rgb(205, 0, 205),
    Rgb(0, 205, 205),
    Rgb(229, 229, 229),
    Rgb(127, 127, 127),
    Rgb(255, 0, 0),
    Rgb(0, 255, 0),
    Rgb(255, 255, 0),
    Rgb(92, 92, 255),
    Rgb(255, 0, 255),
    Rgb(0, 255, 255),
    Rgb(255, 255, 255),
];

/// xterm 256-colour palette.
pub fn palette(i: u8) -> Rgb {
    match i {
        0..=15 => BASE16[i as usize],
        16..=231 => {
            let i = i - 16;
            let step = |v: u8| if v == 0 { 0 } else { 55 + 40 * v };
            Rgb(step(i / 36), step((i / 6) % 6), step(i % 6))
        }
        _ => {
            let v = 8 + (i - 232) * 10;
            Rgb(v, v, v)
        }
    }
}

fn color(c: vt100::Color) -> Option<Rgb> {
    match c {
        vt100::Color::Default => None,
        vt100::Color::Idx(i) => Some(palette(i)),
        vt100::Color::Rgb(r, g, b) => Some(Rgb(r, g, b)),
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Cell {
    /// Grapheme in this cell; empty for a blank cell or the right half of a wide character.
    pub ch: String,
    /// 0 = right half of a wide character, 1 = normal, 2 = wide.
    pub width: u8,
    /// Effective colours after reverse video.
    pub fg: Rgb,
    pub bg: Rgb,
    pub bold: bool,
    pub dim: bool,
    pub underline: bool,
}

impl Cell {
    pub fn first_char(&self) -> char {
        self.ch.chars().next().unwrap_or(' ')
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Screen {
    pub cols: usize,
    pub rows: usize,
    pub cells: Vec<Cell>,
    /// (row, col), when the source reports it.
    pub cursor: Option<(usize, usize)>,
}

impl Screen {
    pub fn at(&self, r: usize, c: usize) -> &Cell {
        &self.cells[r * self.cols + c]
    }

    /// Characters of row `r` from column `c0` to `c1` inclusive.
    pub fn text(&self, r: usize, c0: usize, c1: usize) -> String {
        (c0..=c1.min(self.cols - 1)).map(|c| {
            let cell = self.at(r, c);
            if cell.width == 0 { "" } else if cell.ch.is_empty() { " " } else { cell.ch.as_str() }
        })
        .collect()
    }

    /// Dump a validated inclusive rectangle as printable rows with SGR styling.
    pub(crate) fn ansi_rows(&self, [top, left, bottom, right]: crate::region::Rect) -> String {
        let mut out = String::from("\x1b[0m");
        let mut style = (DEFAULT_FG, DEFAULT_BG, false, false, false);
        for row in top..=bottom {
            if row > top {
                out.push_str("\r\n");
            }
            for col in left..=right {
                let cell = self.at(row, col);
                if cell.width == 0 && col > left {
                    continue;
                }
                let next = (cell.fg, cell.bg, cell.bold, cell.dim, cell.underline);
                if next != style {
                    out.push_str("\x1b[0");
                    if cell.bold { out.push_str(";1"); }
                    if cell.dim { out.push_str(";2"); }
                    if cell.underline { out.push_str(";4"); }
                    for (code, rgb, default) in [(38, cell.fg, DEFAULT_FG), (48, cell.bg, DEFAULT_BG)] {
                        if rgb != default {
                            write!(out, ";{code};2;{};{};{}", rgb.0, rgb.1, rgb.2).unwrap();
                        }
                    }
                    out.push('m');
                    style = next;
                }
                // A wide glyph that straddles a crop edge occupies one visible cell here.
                if cell.width == 0 || (cell.width == 2 && col == right) || cell.ch.is_empty() {
                    out.push(' ');
                } else {
                    out.push_str(&cell.ch);
                }
            }
        }
        out.push_str("\x1b[0m");
        out
    }

    /// Styled viewport rows: one line per row, with SGR styling.
    pub(crate) fn read_ansi_viewport(path: &std::path::Path, cols: usize, rows: usize) -> Result<Screen, String> {
        use std::io::Read;
        use std::os::unix::fs::OpenOptionsExt;
        const MAX_BYTES: u64 = 8 * 1024 * 1024;
        Self::validate_capture_size(cols, rows)?;
        let file = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK)
            .open(path).map_err(|e| format!("open ANSI viewport {}: {e}", path.display()))?;
        if !file.metadata().map_err(|e| e.to_string())?.is_file() {
            return Err("ansi_path must be a regular file containing UTF-8 viewport rows".into());
        }
        let mut bytes = Vec::new();
        file.take(MAX_BYTES + 1).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        if bytes.len() as u64 > MAX_BYTES { return Err("ANSI viewport exceeds 8 MiB".into()); }
        Self::from_viewport_bytes(&bytes, cols, rows)
    }

    pub(crate) fn validate_capture_size(cols: usize, rows: usize) -> Result<(), String> {
        if cols == 0 || rows == 0 || cols.checked_mul(rows).is_none_or(|cells| cells > 40_000) {
            return Err("terminal dimensions must be positive and fit within 40000 cells".into());
        }
        Ok(())
    }

    pub(crate) fn from_viewport_bytes(bytes: &[u8], cols: usize, rows: usize) -> Result<Screen, String> {
        Self::validate_capture_size(cols, rows)?;
        let text = std::str::from_utf8(bytes).map_err(|e| format!("invalid UTF-8 viewport: {e}"))?;
        // Row-exporting terminals use both LF and CRLF. Address each row at column zero
        // while allowing an SGR style or DEC character set to continue across rows.
        let mut parser = vt100::Parser::new(rows as u16, cols as u16, 0);
        parser.process(b"\x1b[?7l");
        let mut graphics = crate::tui_test::DecGraphics::default();
        for (row, line) in text.lines().take(rows).enumerate() {
            parser.process(format!("\x1b[{};1H", row + 1).as_bytes());
            parser.process(&graphics.translate(line.as_bytes()));
        }
        let mut screen = Screen::from_vt(parser.screen());
        screen.cursor = None;
        Ok(screen)
    }

    /// Styled viewport rows: one line per row, with SGR styling.
    /// Each line is placed at its own row with attributes reset, so a row cannot bleed into the next.
    pub fn from_ansi_rows(text: &str, cols: usize, rows: usize) -> Screen {
        let mut parser = vt100::Parser::new(rows as u16, cols as u16, 0);
        let mut bytes = b"\x1b[?7l".to_vec(); // no autowrap: an overlong row must not scroll the screen
        let body = text.strip_suffix('\n').unwrap_or(text);
        for (y, line) in body.split('\n').take(rows).enumerate() {
            bytes.extend_from_slice(format!("\x1b[{};1H\x1b[0m", y + 1).as_bytes());
            bytes.extend_from_slice(line.trim_end_matches('\r').as_bytes());
        }
        parser.process(&bytes);
        let mut screen = Self::from_vt(parser.screen());
        screen.cursor = None;
        screen
    }

    /// Snapshot the active viewport of a persistent ANSI parser.
    pub fn from_vt(screen: &vt100::Screen) -> Screen {
        let (rows, cols) = screen.size();
        let (cols, rows) = (usize::from(cols), usize::from(rows));
        let mut cells = Vec::with_capacity(cols * rows);
        for r in 0..rows {
            for c in 0..cols {
                cells.push(match screen.cell(r as u16, c as u16) {
                    None => Cell { width: 1, fg: DEFAULT_FG, bg: DEFAULT_BG, ..Cell::default() },
                    Some(x) => {
                        let (fg, bg) = (color(x.fgcolor()), color(x.bgcolor()));
                        let (fg, bg) = if x.inverse() {
                            (bg.unwrap_or(DEFAULT_BG), fg.unwrap_or(DEFAULT_FG))
                        } else {
                            (fg.unwrap_or(DEFAULT_FG), bg.unwrap_or(DEFAULT_BG))
                        };
                        Cell {
                            ch: x.contents().to_string(),
                            width: if x.is_wide_continuation() { 0 } else if x.is_wide() { 2 } else { 1 },
                            fg,
                            bg,
                            bold: x.bold(),
                            dim: x.dim(),
                            underline: x.underline(),
                        }
                    }
                });
            }
        }
        let (r, c) = screen.cursor_position();
        let cursor = (!screen.hide_cursor()).then_some((usize::from(r), usize::from(c)));
        Screen { cols, rows, cells, cursor }
    }

    /// Rebuild a screen from an entrant-spec frame (`cells`, `styles`, `style_table`; section 4.1).
    pub fn from_frame_json(frame: &serde_json::Value) -> Result<Screen, String> {
        use serde_json::Value;
        let cols = frame.get("cols").and_then(Value::as_u64).ok_or("frame without cols")? as usize;
        let rows = frame.get("rows").and_then(Value::as_u64).ok_or("frame without rows")? as usize;
        let hex = |v: Option<&Value>| -> Rgb {
            let s = v.and_then(Value::as_str).unwrap_or("");
            let n = u32::from_str_radix(s.trim_start_matches('#'), 16).unwrap_or(0);
            Rgb((n >> 16) as u8, (n >> 8) as u8, n as u8)
        };
        let table: Vec<Cell> = frame
            .get("style_table")
            .and_then(Value::as_array)
            .ok_or("frame without style_table")?
            .iter()
            .map(|st| Cell {
                fg: hex(st.get("fg")),
                bg: hex(st.get("bg")),
                bold: st.get("bold").and_then(Value::as_bool).unwrap_or(false),
                dim: st.get("dim").and_then(Value::as_bool).unwrap_or(false),
                underline: st.get("underline").and_then(Value::as_bool).unwrap_or(false),
                ..Cell::default()
            })
            .collect();
        let cells_in = frame.get("cells").and_then(Value::as_array).ok_or("frame without cells")?;
        let styles_in = frame.get("styles").and_then(Value::as_array).ok_or("frame without styles")?;
        let mut cells = vec![Cell { width: 1, fg: DEFAULT_FG, bg: DEFAULT_BG, ..Cell::default() }; cols * rows];
        for r in 0..rows {
            let row = cells_in.get(r).and_then(Value::as_array);
            for c in 0..cols {
                let ch = row.and_then(|x| x.get(c)).and_then(Value::as_str).unwrap_or(" ");
                let cell = &mut cells[r * cols + c];
                cell.width = if ch.is_empty() { 0 } else { 1 };
                cell.ch = if ch == " " { String::new() } else { ch.to_string() };
            }
            if let Some(runs) = styles_in.get(r).and_then(Value::as_array) {
                for run in runs {
                    let (Some(start), Some(len), Some(idx)) = (
                        run.get(0).and_then(Value::as_u64),
                        run.get(1).and_then(Value::as_u64),
                        run.get(2).and_then(Value::as_u64),
                    ) else { continue };
                    let Some(st) = table.get(idx as usize) else { continue };
                    for c in start as usize..((start + len) as usize).min(cols) {
                        let cell = &mut cells[r * cols + c];
                        cell.fg = st.fg;
                        cell.bg = st.bg;
                        cell.bold = st.bold;
                        cell.dim = st.dim;
                        cell.underline = st.underline;
                    }
                }
            }
        }
        // Wide characters: the cell before an empty cell is the wide half.
        for i in 0..cells.len() {
            if cells[i].width == 0 && i > 0 && i % cols != 0 {
                cells[i - 1].width = 2;
            }
        }
        let cursor = frame.get("cursor").and_then(Value::as_array).and_then(|a| Some((a.first()?.as_u64()? as usize, a.get(1)?.as_u64()? as usize)));
        Ok(Screen { cols, rows, cells, cursor })
    }
}

/// Cell state for comparisons: the grapheme (blank normalised to empty) and effective style.
pub fn sig(c: &Cell) -> Cell {
    Cell {
        ch: if c.ch == " " { String::new() } else { c.ch.clone() },
        width: 1,
        fg: c.fg,
        bg: c.bg,
        bold: c.bold,
        dim: c.dim,
        underline: c.underline,
    }
}

pub type Rect = [usize; 4];

/// Merge a set of cells into row-wise rectangles of consecutive columns.
pub fn cells_to_rects(cells: &BTreeSet<(usize, usize)>) -> Vec<Rect> {
    let mut out: Vec<Rect> = Vec::new();
    for &(r, c) in cells {
        match out.last_mut() {
            Some(last) if last[0] == r && last[3] + 1 == c => last[3] = c,
            _ => out.push([r, c, r, c]),
        }
    }
    out
}

#[cfg(test)]
mod ansi_dump_tests {
    use super::*;

    #[test]
    fn replay_preserves_layout_and_supported_styles() {
        let original = Screen::from_ansi_rows(
            "A\x1b[2;4;38;2;8;12;63;48;2;37;16;4m界e\u{301} \x1b[0m\n\x1b[1;7mB\x1b[0m",
            8, 2,
        );
        let dump = original.ansi_rows([0, 0, 1, 7]);
        let mut parser = vt100::Parser::new(2, 8, 0);
        parser.process(dump.as_bytes());
        let replay = Screen::from_vt(parser.screen());
        for (source, output) in original.cells.iter().zip(&replay.cells) {
            assert_eq!(source.first_char(), output.first_char());
            if !source.ch.is_empty() { assert_eq!(source.ch, output.ch); }
            assert_eq!(source.width, output.width);
            assert_eq!((source.fg, source.bg), (output.fg, output.bg));
            assert_eq!((source.bold, source.dim, source.underline),
                       (output.bold, output.dim, output.underline));
        }
        assert!(dump.ends_with("\x1b[0m"));
    }

    #[test]
    fn cuts_half_glyphs_to_spaces_without_exposing_adjacent_text() {
        let original = Screen::from_ansi_rows("左X右", 5, 1);
        assert_eq!(original.ansi_rows([0, 1, 0, 3]), "\x1b[0m X \x1b[0m");
        assert_eq!(original.ansi_rows([0, 0, 0, 1]), "\x1b[0m左\x1b[0m");
    }
}
