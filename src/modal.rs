//! Modal and choice extraction: find an interactive trap on a settled screen (a permission prompt, a
//! selection picker or AskUserQuestion list, a trust-folder or login dialog, a `[y/N]` prompt) and
//! describe it as one structured object with its choices and the keys that pick each one.
//!
//! Pure: a [Screen] in, an optional [Modal] out. Detection is structural first (a selection marker
//! on exactly one row of an aligned list, a numbered list in order, a highlighted row or button chip
//! inside a box from [crate::shapes]); words only name the kind. Cells the caller knows to be
//! animation (separate=looping) can be masked out, so a spinner glyph is never read as a marker.

use serde::Serialize;

use crate::look::screen_objects;
use crate::screen::Screen;
use crate::shapes::{Kind, Obj, Zones};

/// A choice list has at most this many items.
const MAX_CHOICES: usize = 24;
/// Non-blank, non-rule rows allowed below the last choice (hint lines, a status row).
const MAX_ROWS_BELOW: usize = 6;
/// Rows scanned above the first choice for the title and prompt when no box or rule bounds them.
const MAX_ROWS_ABOVE: usize = 12;
const MAX_TEXT: usize = 200;

/// Selection markers. The weak ones (`>`, `›`) also open quotes and input prompts, so a list they
/// mark must be numbered.
const STRONG_MARKERS: &[char] = &['❯', '▶', '►', '→', '➜', '●', '◉', '▸'];
const WEAK_MARKERS: &[char] = &['>', '›'];

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Choice {
    /// Stable within one modal: the item's own number when it shows one, else its 1-based position.
    pub id: String,
    pub label: String,
    /// Zellij key names (`send-keys`), in order, that pick this choice from the current selection.
    pub key_sequence: Vec<String>,
    /// Screen row and column of the label's first cell.
    pub row: usize,
    pub col: usize,
    pub selected: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Modal {
    /// permission | trust | oauth | question | picker | confirm
    pub kind: &'static str,
    pub title: Option<String>,
    pub prompt: Option<String>,
    pub choices: Vec<Choice>,
    /// list (Up/Down + Enter) | buttons (Left/Right + Enter) | confirm (type the answer + Enter)
    pub layout: &'static str,
    /// Inclusive rows [first, last] the modal occupies.
    pub rows: [usize; 2],
}

impl Modal {
    pub fn selected(&self) -> Option<&Choice> {
        self.choices.iter().find(|c| c.selected)
    }

    pub fn choice(&self, id: &str) -> Option<&Choice> {
        self.choices.iter().find(|c| c.id == id)
    }

    /// What must hold still for the modal to count as settled: the layout, the choices and the
    /// selection. Title and prompt text may carry a live glyph and are not part of it.
    pub fn key(&self) -> (&'static str, Vec<(&str, &str, bool)>) {
        (self.layout, self.choices.iter().map(|c| (c.id.as_str(), c.label.as_str(), c.selected)).collect())
    }
}

/// Detect a modal on the screen.
pub fn detect(screen: &Screen) -> Option<Modal> {
    detect_masked(screen, &|_, _| false)
}

/// Detect a modal, reading every cell for which `masked(row, col)` holds as blank (known animation).
pub fn detect_masked(screen: &Screen, masked: &dyn Fn(usize, usize) -> bool) -> Option<Modal> {
    if screen.rows == 0 || screen.cols == 0 {
        return None;
    }
    let g = Grid::new(screen, masked);
    let last = (0..g.rows()).rev().find(|&r| !g.blank(r))?;
    if let Some(m) = marker_list(&g, last, screen) {
        return Some(m);
    }
    if let Some(m) = confirm_prompt(&g, last) {
        return Some(m);
    }
    // Shape-based layouts live inside a box; run the object pass only when a box corner is on screen.
    if !g.rows.iter().any(|row| row.iter().any(|c| matches!(c, '┌' | '╭' | '┏' | '╔'))) {
        return None;
    }
    let objs = screen_objects(screen, &Zones::new(3, 4, screen.rows, screen.cols));
    highlight_list(&g, &objs, last).or_else(|| buttons(&g, &objs, last))
}

// ---------------------------------------------------------------------------------------------
// Cell rows
// ---------------------------------------------------------------------------------------------

/// One char per cell; '\0' for the right half of a wide character. Vertical box borders and masked
/// cells read as blanks.
struct Grid {
    rows: Vec<Vec<char>>,
}

fn is_vertical_border(c: char) -> bool {
    matches!(c, '│' | '┃' | '║' | '▏' | '▕' | '┆' | '┊')
}

fn is_rule_char(c: char) -> bool {
    "─━═╌╍┄┅┈┉╭╮╰╯┌┐└┘┏┓┗┛╔╗╚╝├┤┬┴┼".contains(c)
}

fn is_blank(c: char) -> bool {
    c == ' ' || c == '\0'
}

impl Grid {
    fn new(screen: &Screen, masked: &dyn Fn(usize, usize) -> bool) -> Grid {
        let rows = (0..screen.rows)
            .map(|r| {
                (0..screen.cols)
                    .map(|c| {
                        let cell = screen.at(r, c);
                        if cell.width == 0 {
                            '\0'
                        } else if masked(r, c) {
                            ' '
                        } else {
                            let ch = cell.first_char();
                            if is_vertical_border(ch) || ch.is_control() { ' ' } else { ch }
                        }
                    })
                    .collect()
            })
            .collect();
        Grid { rows }
    }

    fn rows(&self) -> usize {
        self.rows.len()
    }

    fn row(&self, r: usize) -> &[char] {
        &self.rows[r]
    }

    fn first_ink(&self, r: usize) -> Option<usize> {
        self.row(r).iter().position(|&c| !is_blank(c))
    }

    fn blank(&self, r: usize) -> bool {
        self.first_ink(r).is_none()
    }

    /// A horizontal rule or box border row (with at most a short title in it).
    fn rule(&self, r: usize) -> bool {
        let (mut rule, mut other) = (0usize, 0usize);
        for &c in self.row(r).iter().filter(|&&c| !is_blank(c)) {
            if is_rule_char(c) { rule += 1 } else { other += 1 }
        }
        rule >= 3 && rule * 10 >= (rule + other) * 6
    }

    /// Text of the cells from `c0` to the end of the row, trimmed.
    fn text_from(&self, r: usize, c0: usize) -> String {
        self.text(r, c0, self.row(r).len())
    }

    /// Text of cells `c0..c1`, trimmed.
    fn text(&self, r: usize, c0: usize, c1: usize) -> String {
        let row = self.row(r);
        let s: String = row[c0.min(row.len())..c1.min(row.len())].iter().filter(|&&c| c != '\0').collect();
        clip(s.trim())
    }
}

fn clip(s: &str) -> String {
    if s.chars().count() <= MAX_TEXT { s.to_string() } else { s.chars().take(MAX_TEXT).collect() }
}

/// One parsed list row: optional selection marker, optional item number, the label.
#[derive(Debug)]
struct Item {
    marker: Option<char>,
    num: Option<u32>,
    /// Column the list aligns on: the number's first cell when numbered, else the label's.
    align: usize,
    label_col: usize,
    label: String,
}

fn skip_spaces(row: &[char], mut c: usize) -> usize {
    while c < row.len() && is_blank(row[c]) {
        c += 1;
    }
    c
}

fn parse_item(g: &Grid, r: usize) -> Option<Item> {
    let row = g.row(r);
    let i = g.first_ink(r)?;
    let is_marker = STRONG_MARKERS.contains(&row[i]) || WEAK_MARKERS.contains(&row[i]);
    let (marker, j) = if is_marker && row.get(i + 1).is_some_and(|&c| is_blank(c)) { (Some(row[i]), skip_spaces(row, i + 1)) } else { (None, i) };
    if j >= row.len() {
        return None;
    }
    let mut k = j;
    while k < row.len() && row[k].is_ascii_digit() && k - j < 3 {
        k += 1;
    }
    let num = if k > j && row.get(k).is_some_and(|&c| c == '.' || c == ')') && row.get(k + 1).is_some_and(|&c| c == ' ') {
        row[j..k].iter().collect::<String>().parse().ok()
    } else {
        None
    };
    let label_col = if num.is_some() { skip_spaces(row, k + 1) } else { j };
    let label = g.text_from(r, label_col);
    if label.is_empty() || (marker.is_none() && num.is_none()) {
        return None;
    }
    Some(Item { marker, num, align: j, label_col, label })
}

/// A prompt line ("Pick one:", "Continue?") is never a plain list item.
fn is_prompt_text(s: &str) -> bool {
    s.ends_with(':') || s.ends_with('?')
}

// ---------------------------------------------------------------------------------------------
// Layouts
// ---------------------------------------------------------------------------------------------

/// Rows below `r` up to `last` that are neither blank nor rules.
fn rows_below(g: &Grid, r: usize, last: usize) -> usize {
    (r + 1..=last).filter(|&x| !g.blank(x) && !g.rule(x)).count()
}

/// A list with a selection marker on exactly one row (the bottom-most such list on screen).
fn marker_list(g: &Grid, last: usize, screen: &Screen) -> Option<Modal> {
    let lo = last.saturating_sub(MAX_ROWS_BELOW + MAX_CHOICES * 3);
    for s in (lo..=last).rev() {
        let Some(sel) = parse_item(g, s).filter(|it| it.marker.is_some()) else { continue };
        let numbered = sel.num.is_some();
        if !numbered && !STRONG_MARKERS.contains(&sel.marker.unwrap()) {
            continue;
        }
        let align = sel.align;
        let mut items = vec![(s, sel)];
        for dir in [-1i64, 1] {
            let mut r = s as i64 + dir;
            let (mut blanks, mut gap) = (0, 0);
            while r >= 0 && (r as usize) < g.rows() && items.len() < MAX_CHOICES {
                let ru = r as usize;
                let sibling = parse_item(g, ru).filter(|it| it.marker.is_none() && it.num.is_some() == numbered && it.align == align);
                let sibling = sibling.or_else(|| {
                    // Unnumbered sibling: plain text starting exactly at the list's column.
                    let label = g.text_from(ru, align);
                    (!numbered && g.first_ink(ru) == Some(align) && !is_prompt_text(&label)).then_some(Item { marker: None, num: None, align, label_col: align, label })
                });
                if let Some(it) = sibling {
                    items.push((ru, it));
                    (blanks, gap) = (0, 0);
                } else if g.blank(ru) {
                    blanks += 1;
                    if blanks > 1 {
                        break;
                    }
                } else if g.first_ink(ru).is_some_and(|c| c > align) && !g.rule(ru) {
                    // A description line under an item, indented deeper than the list.
                    gap += 1;
                    if gap > 3 {
                        break;
                    }
                } else {
                    break;
                }
                r += dir;
            }
        }
        items.sort_by_key(|(r, _)| *r);
        if items.len() < 2 {
            continue;
        }
        if numbered && !items.iter().enumerate().all(|(i, (_, it))| it.num == Some(i as u32 + 1)) {
            continue;
        }
        let (first, end) = (items[0].0, items.last().unwrap().0);
        if rows_below(g, end, last) > MAX_ROWS_BELOW {
            return None; // a marked list with much output below it is stale scrollback
        }
        let si = items.iter().position(|(r, _)| *r == s).unwrap();
        let choices = items
            .iter()
            .enumerate()
            .map(|(i, (r, it))| Choice {
                id: it.num.map_or_else(|| (i + 1).to_string(), |n| n.to_string()),
                label: it.label.clone(),
                key_sequence: nav(i, si, "Up", "Down"),
                row: *r,
                col: it.label_col,
                selected: i == si,
            })
            .collect();
        let objs = if g.rows[..first].iter().any(|row| row.iter().any(|c| matches!(c, '┌' | '╭' | '┏' | '╔'))) {
            screen_objects(screen, &Zones::new(3, 4, screen.rows, screen.cols))
        } else {
            Vec::new()
        };
        let bx = enclosing_box(&objs, first, align);
        return Some(finish(g, choices, "list", first, end, bx));
    }
    None
}

/// Arrow keys from the selected position `from` to `to`, then Enter.
fn nav(to: usize, from: usize, back: &str, fwd: &str) -> Vec<String> {
    let key = if to < from { back } else { fwd };
    let mut keys = vec![key.to_string(); to.abs_diff(from)];
    keys.push("Enter".into());
    keys
}

/// Innermost box from the shapes pass that contains cell (r, c).
fn enclosing_box(objs: &[Obj], r: usize, c: usize) -> Option<&Obj> {
    objs.iter()
        .filter(|o| o.kind == Kind::Box && o.cells[0] < r && r < o.cells[2] && o.cells[1] < c && c < o.cells[3])
        .min_by_key(|o| (o.cells[2] - o.cells[0]) * (o.cells[3] - o.cells[1]))
}

/// A `Proceed? [y/N]` line at the bottom of the screen.
fn confirm_prompt(g: &Grid, last: usize) -> Option<Modal> {
    let line = g.text_from(last, 0);
    let lower = line.to_lowercase();
    let body = lower.trim_end_matches([' ', ':', '?', '>']);
    if !["[y/n]", "(y/n)", "[yes/no]", "(yes/no)"].iter().any(|w| body.ends_with(w)) {
        return None;
    }
    let full = body.ends_with("yes/no]") || body.ends_with("yes/no)");
    let answer = |w: &str| {
        let mut keys: Vec<String> = w.chars().map(|c| c.to_string()).collect();
        keys.push("Enter".into());
        keys
    };
    let col = g.first_ink(last).unwrap_or(0);
    let (yes, no) = if full { ("yes", "no") } else { ("y", "n") };
    let choices = vec![
        Choice { id: "yes".into(), label: yes.into(), key_sequence: answer(yes), row: last, col, selected: false },
        Choice { id: "no".into(), label: no.into(), key_sequence: answer(no), row: last, col, selected: false },
    ];
    let mut m = finish(g, choices, "confirm", last, last, None);
    m.prompt = Some(line);
    if m.kind == "picker" {
        m.kind = "confirm";
    }
    Some(m)
}

/// A highlighted row (a one-row colour band from shapes) inside a box, with plain items aligned on
/// the same column directly above and below.
fn highlight_list(g: &Grid, objs: &[Obj], last: usize) -> Option<Modal> {
    for band in objs.iter().filter(|o| o.kind == Kind::Row && o.cells[0] == o.cells[2]).rev() {
        let s = band.cells[0];
        let Some(bx) = enclosing_box(objs, s, band.cells[1]) else { continue };
        let Some(align) = (band.cells[1]..=band.cells[3]).find(|&c| !is_blank(g.row(s)[c])) else { continue };
        let plain = |r: usize| r > bx.cells[0] && r < bx.cells[2] && g.first_ink(r) == Some(align) && !is_prompt_text(&g.text_from(r, align));
        let (mut a, mut b) = (s, s);
        while a > 0 && plain(a - 1) && b - a < MAX_CHOICES {
            a -= 1;
        }
        while b + 1 < g.rows() && plain(b + 1) && b - a < MAX_CHOICES {
            b += 1;
        }
        if b == a || rows_below(g, b, last) > MAX_ROWS_BELOW {
            continue;
        }
        let choices = (a..=b)
            .enumerate()
            .map(|(i, r)| Choice { id: (i + 1).to_string(), label: g.text_from(r, align), key_sequence: nav(i, s - a, "Up", "Down"), row: r, col: align, selected: r == s })
            .collect();
        return Some(finish(g, choices, "list", a, b, Some(bx)));
    }
    None
}

/// A row of 2..=5 short buttons on the last interior rows of a box, exactly one of which a colour
/// chip of its own marks as selected.
fn buttons(g: &Grid, objs: &[Obj], last: usize) -> Option<Modal> {
    for chip in objs.iter().filter(|o| o.kind == Kind::Chip).rev() {
        let r = chip.cells[0];
        let Some(bx) = enclosing_box(objs, r, chip.cells[1]) else { continue };
        if r + 4 < bx.cells[2] || rows_below(g, r, last) > MAX_ROWS_BELOW {
            continue;
        }
        // Segments: runs of ink separated by two or more blanks, inside the box.
        let row = g.row(r);
        let mut segs: Vec<(usize, usize)> = Vec::new();
        let mut c = bx.cells[1] + 1;
        while c < bx.cells[3] {
            if is_blank(row[c]) {
                c += 1;
                continue;
            }
            let (s, mut e) = (c, c);
            while c < bx.cells[3] && !(is_blank(row[c]) && row.get(c + 1).is_none_or(|&x| is_blank(x))) {
                if !is_blank(row[c]) {
                    e = c;
                }
                c += 1;
            }
            segs.push((s, e));
        }
        if !(2..=5).contains(&segs.len()) || segs.iter().any(|(s, e)| e - s + 1 > 16) {
            continue;
        }
        let colour = |(s, e): (usize, usize)| objs.iter().find(|o| o.kind == Kind::Chip && o.cells[0] == r && o.cells[1] <= s && o.cells[3] >= e).and_then(|o| o.color);
        let cols: Vec<_> = segs.iter().map(|&q| colour(q)).collect();
        let unique: Vec<usize> = (0..cols.len()).filter(|&i| cols[i].is_some() && cols.iter().filter(|x| **x == cols[i]).count() == 1).collect();
        if unique.len() != 1 {
            continue;
        }
        let si = unique[0];
        let label = |(s, e): (usize, usize)| {
            let raw = g.text(r, s, e + 1);
            let t = raw.trim_matches(|c: char| matches!(c, '[' | ']' | '<' | '>' | '(' | ')')).trim().to_string();
            if t.is_empty() { raw } else { t }
        };
        let choices = segs
            .iter()
            .enumerate()
            .map(|(i, &q)| Choice { id: (i + 1).to_string(), label: label(q), key_sequence: nav(i, si, "Left", "Right"), row: r, col: q.0, selected: i == si })
            .collect();
        return Some(finish(g, choices, "buttons", r, r, Some(bx)));
    }
    None
}

// ---------------------------------------------------------------------------------------------
// Title, prompt, kind
// ---------------------------------------------------------------------------------------------

fn finish(g: &Grid, choices: Vec<Choice>, layout: &'static str, first: usize, end: usize, bx: Option<&Obj>) -> Modal {
    // The modal's region: its box, else up to the nearest rule above, else a bounded window.
    let top = match bx {
        Some(b) => b.cells[0] + 1,
        None => (first.saturating_sub(MAX_ROWS_ABOVE)..first).rev().find(|&r| g.rule(r)).map_or(first.saturating_sub(MAX_ROWS_ABOVE), |r| r + 1),
    };
    let above: Vec<String> = (top..first).filter(|&r| !g.blank(r) && !g.rule(r)).map(|r| g.text_from(r, 0)).collect();
    let prompt = above.iter().rev().find(|l| l.contains('?')).or_else(|| above.iter().rev().find(|l| l.ends_with(':'))).or(above.last()).cloned();
    let box_title = bx.and_then(|b| b.text.clone()).map(|t| t.trim_matches(|c: char| is_rule_char(c) || c == ' ').to_string()).filter(|t| !t.is_empty());
    let title = box_title.or_else(|| above.first().filter(|t| Some(*t) != prompt.as_ref()).cloned());
    let below: Vec<String> = (end + 1..g.rows().min(end + 1 + MAX_ROWS_BELOW)).filter(|&r| !g.blank(r)).map(|r| g.text_from(r, 0)).collect();
    let mut text = above.join("\n").to_lowercase();
    for c in &choices {
        text.push('\n');
        text.push_str(&c.label.to_lowercase());
    }
    let kind = classify(&text, &below.join("\n"), &choices);
    Modal { kind, title, prompt, choices, layout, rows: [top.min(first), end] }
}

fn classify(text: &str, hints: &str, choices: &[Choice]) -> &'static str {
    let has = |words: &[&str]| words.iter().any(|w| text.contains(w));
    if has(&["trust this folder", "trust the files", "do you trust", "one you trust", "trust the authors", "trust this workspace"]) {
        "trust"
    } else if has(&["oauth", "sign in", "log in", "login", "authenticat", "authoriz", "api key", "paste code", "paste the code", "browser to"]) {
        "oauth"
    } else if has(&[
        "do you want to proceed",
        "do you want to make this edit",
        "do you want to create",
        "do you want to allow",
        "would you like to run",
        "would you like to make",
        "would you like to allow",
        "don't ask again",
        "permission",
        "approve",
        "allow ",
        "proceed",
    ]) {
        "permission"
    } else if text.contains(['☐', '☑', '☒']) || hints.contains(['☐', '☑', '☒']) || choices.iter().any(|c| {
        let l = c.label.to_lowercase();
        l.starts_with("type something") || l.starts_with("chat about this")
    }) {
        "question"
    } else {
        "picker"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(text: &str, cols: usize) -> Screen {
        let rows = text.lines().count();
        Screen::from_ansi_rows(text, cols, rows)
    }

    fn labels(m: &Modal) -> Vec<&str> {
        m.choices.iter().map(|c| c.label.as_str()).collect()
    }

    #[test]
    fn claude_permission_dialog_yields_numbered_choices_and_keys() {
        let text = "\
 ⏺ Bash(rm -rf build)
╭──────────────────────────────────────────────────────────────────────╮
│ Bash command                                                         │
│                                                                      │
│   rm -rf build                                                       │
│   Remove the build directory                                         │
│                                                                      │
│ Do you want to proceed?                                              │
│ ❯ 1. Yes                                                             │
│   2. Yes, and don't ask again for rm commands in /tmp                │
│   3. No, and tell Claude what to do differently (esc)                │
╰──────────────────────────────────────────────────────────────────────╯
";
        let m = detect(&screen(text, 80)).expect("modal");
        assert_eq!(m.kind, "permission");
        assert_eq!(m.layout, "list");
        assert_eq!(m.title.as_deref(), Some("Bash command"));
        assert_eq!(m.prompt.as_deref(), Some("Do you want to proceed?"));
        assert_eq!(labels(&m), ["Yes", "Yes, and don't ask again for rm commands in /tmp", "No, and tell Claude what to do differently (esc)"]);
        let ids: Vec<&str> = m.choices.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["1", "2", "3"]);
        assert_eq!(m.selected().unwrap().id, "1");
        assert_eq!(m.choices[0].key_sequence, ["Enter"]);
        assert_eq!(m.choices[2].key_sequence, ["Down", "Down", "Enter"]);
        assert_eq!((m.choices[0].row, m.choices[0].col), (8, 7));
        assert_eq!((m.choices[1].row, m.choices[1].col), (9, 7));
    }

    #[test]
    fn codex_approval_with_weak_marker_and_hints_below() {
        let text = "\
• Running command

  Would you like to run the following command?

  $ cargo publish

  1. Yes, proceed (y)
› 2. Yes, and don't ask again for this command (a)
  3. No, and tell Codex what to do differently (esc)

  Press enter to confirm or esc to cancel
";
        let m = detect(&screen(text, 80)).expect("modal");
        assert_eq!(m.kind, "permission");
        assert_eq!(m.selected().unwrap().id, "2");
        assert_eq!(m.choices[0].key_sequence, ["Up", "Enter"]);
        assert_eq!(m.choices[2].key_sequence, ["Down", "Enter"]);
        assert_eq!(m.prompt.as_deref(), Some("Would you like to run the following command?"));
    }

    #[test]
    fn real_claude_trust_dialog_is_trust_with_exact_labels() {
        let m = detect(&screen(include_str!("../tests/data/observe/claude-idle.ansi"), 100)).expect("modal");
        assert_eq!(m.kind, "trust");
        assert_eq!(labels(&m), ["No, exit", "Yes, I trust this folder"]);
        assert_eq!(m.choices[1].key_sequence, ["Down", "Enter"]);
        assert_eq!(m.title.as_deref(), Some("Accessing workspace:"));
    }

    #[test]
    fn ask_user_question_picker_with_descriptions_is_a_question() {
        let text = "\
 ☐ Database

 Which database should the service use?

 ❯ 1. Postgres
      Relational, mature, runs everywhere
   2. SQLite
      Embedded, zero setup
   3. Type something.

 Enter to select · ↑/↓ to navigate · Esc to cancel
";
        let m = detect(&screen(text, 80)).expect("modal");
        assert_eq!(m.kind, "question");
        assert_eq!(labels(&m), ["Postgres", "SQLite", "Type something."]);
        assert_eq!(m.title.as_deref(), Some("☐ Database"));
        assert_eq!(m.prompt.as_deref(), Some("Which database should the service use?"));
        assert_eq!(m.choices[1].key_sequence, ["Down", "Enter"]);
    }

    #[test]
    fn unnumbered_arrow_picker_and_login_method_kind() {
        let text = "\
 Select login method:

 ❯ Claude account with subscription
   Anthropic Console account
   3rd-party platform
";
        let m = detect(&screen(text, 60)).expect("modal");
        assert_eq!(m.kind, "oauth");
        assert_eq!(labels(&m), ["Claude account with subscription", "Anthropic Console account", "3rd-party platform"]);
        assert_eq!(m.choices[2].id, "3");
        assert_eq!(m.choices[2].key_sequence, ["Down", "Down", "Enter"]);
    }

    #[test]
    fn shell_confirm_prompt() {
        let m = detect(&screen("Reading package lists... Done\nDo you want to continue? [Y/n] ", 60)).expect("modal");
        assert_eq!(m.layout, "confirm");
        assert_eq!(m.kind, "confirm");
        assert_eq!(m.choice("yes").unwrap().key_sequence, ["y", "Enter"]);
    }

    #[test]
    fn highlighted_row_in_a_box_is_a_list() {
        let rows = [
            "┌────────────────────────────────┐".to_string(),
            "│ Pick a branch:                 │".to_string(),
            "│ main                           │".to_string(),
            "│ \x1b[7mdevelop                       \x1b[0m │".to_string(),
            "│ release                        │".to_string(),
            "└────────────────────────────────┘".to_string(),
        ];
        let m = detect(&screen(&rows.join("\n"), 40)).expect("modal");
        assert_eq!(m.layout, "list");
        assert_eq!(labels(&m), ["main", "develop", "release"]);
        assert_eq!(m.selected().unwrap().label, "develop");
        assert_eq!(m.choices[0].key_sequence, ["Up", "Enter"]);
        assert_eq!(m.prompt.as_deref(), Some("Pick a branch:"));
    }

    #[test]
    fn button_chips_in_a_box() {
        let rows = [
            "┌──────────────────────────────┐".to_string(),
            "│ Allow network access?        │".to_string(),
            "│                              │".to_string(),
            "│   \x1b[42m  Allow  \x1b[0m     Deny         │".to_string(),
            "└──────────────────────────────┘".to_string(),
        ];
        let m = detect(&screen(&rows.join("\n"), 40)).expect("modal");
        assert_eq!(m.layout, "buttons");
        assert_eq!(m.kind, "permission");
        assert_eq!(labels(&m), ["Allow", "Deny"]);
        assert_eq!(m.choices[0].key_sequence, ["Enter"]);
        assert_eq!(m.choices[1].key_sequence, ["Right", "Enter"]);
    }

    #[test]
    fn spinners_prompts_and_plain_lists_are_never_modals() {
        let cases = [
            "⠋ Thinking… (esc to interrupt)\n\n⠙ Working 12s",
            "✻ Brewing… (3s · ↑ 1.2k tokens · esc to interrupt)\n\n> \n  ⏵⏵ accept edits on",
            // An agent's markdown answer: numbered, but no selection marker.
            "Steps:\n1. Build\n2. Test\n3. Ship\n",
            // A quote then a continuation: weak marker, unnumbered.
            "> quoted line\n  continues here\n  and here\n",
            // One marked row only (Claude's idle input box).
            "────────────\n❯ draft\n────────────\n  ⏵⏵ bypass permissions on",
            // A marked list with lots of later output below it is stale scrollback.
            "❯ 1. Yes\n  2. No\nl1\nl2\nl3\nl4\nl5\nl6\nl7\nl8",
        ];
        for c in cases {
            assert_eq!(detect(&screen(c, 60)), None, "{c}");
        }
        for f in [
            include_str!("../tests/data/observe/pi-idle.ansi"),
            include_str!("../tests/data/observe/codex-idle.ansi"),
            include_str!("../tests/data/observe/kimi-idle.ansi"),
            include_str!("../tests/data/observe/claude-bypass-idle.synthetic.ansi"),
            include_str!("../tests/data/observe/live-director.ansi"),
            include_str!("../tests/data/observe/live-72x127.ansi"),
        ] {
            let rows = f.lines().count();
            assert_eq!(detect(&Screen::from_ansi_rows(f, 127, rows)), None);
        }
    }

    #[test]
    fn a_masked_animation_cell_is_never_a_marker() {
        let s = screen("❯ 1. Compiling\n  2. Linking\n", 40);
        assert!(detect(&s).is_some());
        assert_eq!(detect_masked(&s, &|r, c| (r, c) == (0, 0)), None);
    }

    #[test]
    fn detection_is_fast_on_a_settled_frame() {
        let f = include_str!("../tests/data/observe/live-72x127.ansi");
        let s = Screen::from_ansi_rows(f, 127, 72);
        let t = std::time::Instant::now();
        for _ in 0..10 {
            detect(&s);
        }
        // Under 5 ms per frame in release; a debug build is many times slower.
        let budget = if cfg!(debug_assertions) { 1500 } else { 50 };
        assert!(t.elapsed() < std::time::Duration::from_millis(budget), "{:?}", t.elapsed());
    }
}
