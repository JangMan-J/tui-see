//! Change groups (diffs and keyframe change notes), transients, and motion items.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::grid::{area, cols, contains, coords, escape_text, kind_label, ms, parse_rect, style_transition, Cell, Grid, Obj, Rect, Style};
use crate::keyframe::MAX_ITEM;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Out {
    pub text: String,
    pub rect: Option<Rect>,
    pub state: &'static str,
}

pub enum Group {
    Objects,
    Cells,
}

/// A one-row span of changed cells, widened to the one-row objects that contain them.
#[derive(Debug)]
pub struct Span {
    pub row: usize,
    pub c0: usize,
    pub c1: usize,
    pub changed: Vec<usize>,
    pub cur_kinds: BTreeSet<String>,
    pub base_kinds: BTreeSet<String>,
}

fn blank_cell(theme: &Style) -> Cell {
    Cell { ch: " ".into(), style: theme.clone() }
}

/// One-row objects per row, as indices into the object list.
fn leaves_by_row(objs: Option<&Vec<Obj>>, rows: usize) -> Vec<Vec<usize>> {
    let mut out = vec![Vec::new(); rows];
    for (i, o) in objs.into_iter().flatten().enumerate() {
        if o.is_leaf() && o.rect[0] < rows {
            out[o.rect[0]].push(i);
        }
    }
    out
}

fn smallest_leaf(objs: Option<&Vec<Obj>>, by_row: &[Vec<usize>], r: usize, c: usize) -> Option<usize> {
    let objs = objs?;
    by_row.get(r)?.iter().copied().filter(|&i| contains(&objs[i].rect, &[r, c, r, c])).min_by_key(|&i| area(&objs[i].rect))
}

fn find(p: &mut [usize], x: usize) -> usize {
    let mut x = x;
    while p[x] != x {
        p[x] = p[p[x]];
        x = p[x];
    }
    x
}

/// Group changed cells into one-row spans. `Objects`: cells sharing a one-row object of the
/// current or the baseline frame join, and the span widens to those objects; consecutive changed
/// cells always join. `Cells`: consecutive changed cells only.
pub fn spans(base: Option<&Grid>, cur: &Grid, changed: &BTreeSet<(usize, usize)>, how: &Group) -> Vec<Span> {
    let cells: Vec<(usize, usize)> = changed.iter().copied().collect();
    // Frames without objects use cell-derived text spans as one-row geometry (fallback).
    let cur_fallback = cur.objects.is_none().then(|| cur.cell_objects());
    let base_fallback = base.filter(|b| b.objects.is_none()).map(|b| b.cell_objects());
    let cur_objs = cur.objects.as_ref().or(cur_fallback.as_ref());
    let base_objs = base.and_then(|b| b.objects.as_ref()).or(base_fallback.as_ref());
    let cur_rows = leaves_by_row(cur_objs, cur.rows);
    let base_rows = base.map(|b| leaves_by_row(base_objs, b.rows)).unwrap_or_default();
    let n = cells.len();
    let mut parent: Vec<usize> = (0..n).collect();
    let mut by_obj: BTreeMap<(u8, usize), usize> = BTreeMap::new();
    let mut leaves: Vec<(Option<usize>, Option<usize>)> = vec![(None, None); n];
    for (i, &(r, c)) in cells.iter().enumerate() {
        if i > 0 && cells[i - 1] == (r, c.wrapping_sub(1)) {
            let (a, b) = (find(&mut parent, i - 1), find(&mut parent, i));
            parent[b] = a;
        }
        if let Group::Objects = how {
            let lc = smallest_leaf(cur_objs, &cur_rows, r, c);
            let lb = base.and_then(|b| if r < b.rows && c < b.cols { smallest_leaf(base_objs, &base_rows, r, c) } else { None });
            leaves[i] = (lc, lb);
            for key in [lc.map(|x| (0u8, x)), lb.map(|x| (1u8, x))].into_iter().flatten() {
                match by_obj.get(&key) {
                    Some(&j) => {
                        let (a, b) = (find(&mut parent, j), find(&mut parent, i));
                        parent[b] = a;
                    }
                    None => {
                        by_obj.insert(key, i);
                    }
                }
            }
        }
    }
    let mut groups: BTreeMap<usize, Span> = BTreeMap::new();
    for (i, &(r, c)) in cells.iter().enumerate() {
        let root = find(&mut parent, i);
        let s = groups.entry(root).or_insert(Span { row: r, c0: c, c1: c, changed: Vec::new(), cur_kinds: BTreeSet::new(), base_kinds: BTreeSet::new() });
        s.changed.push(c);
        s.c0 = s.c0.min(c);
        s.c1 = s.c1.max(c);
        if let (Some(x), _) = leaves[i] {
            let o = &cur_objs.unwrap()[x];
            s.c0 = s.c0.min(o.rect[1]);
            s.c1 = s.c1.max(o.rect[3]);
            s.cur_kinds.insert(o.kind.clone());
        }
        if let (_, Some(x)) = leaves[i] {
            let o = &base_objs.unwrap()[x];
            s.c0 = s.c0.min(o.rect[1]);
            s.c1 = s.c1.max(o.rect[3].min(cur.cols - 1));
            s.base_kinds.insert(o.kind.clone());
        }
    }
    let mut out: Vec<Span> = groups.into_values().collect();
    out.sort_by_key(|s| (s.row, s.c0));
    out
}

/// A grid that answers for any cell, blank outside its extent (baseline of another size or none).
struct View<'a> {
    g: Option<&'a Grid>,
    blank: Cell,
}

impl View<'_> {
    fn at(&self, r: usize, c: usize) -> &Cell {
        self.g.and_then(|g| g.get(r, c)).unwrap_or(&self.blank)
    }
    /// Quoted trimmed content of a one-row span, with `at cX-Y` when it does not fill the span.
    fn content(&self, r: usize, c0: usize, c1: usize) -> String {
        let first = (c0..=c1).find(|&c| !self.at(r, c).blank());
        let last = (c0..=c1).rev().find(|&c| !self.at(r, c).blank());
        match (first, last) {
            (Some(a), Some(b)) => {
                let b_disp = if b < c1 && self.at(r, b + 1).continuation() { b + 1 } else { b };
                let text: String = (a..=b).map(|c| self.at(r, c).ch.as_str()).collect();
                let at = if a == c0 && b_disp == c1 { String::new() } else { format!(" at {}", cols(a, b_disp)) };
                format!("\"{}\"{at}", escape_text(&text))
            }
            _ => "blank".into(),
        }
    }
    fn all_blank(&self, r: usize, c0: usize, c1: usize) -> bool {
        (c0..=c1).all(|c| self.at(r, c).blank())
    }
    /// Span text the way the harness writes transient text: blank and continuation cells as one space.
    fn text(&self, r: usize, c0: usize, c1: usize) -> String {
        (c0..=c1).map(|c| if self.at(r, c).blank() { " " } else { self.at(r, c).ch.as_str() }).collect()
    }
}

/// Smallest container object (box, fill) strictly containing `rect`.
fn context(g: Option<&Grid>, rect: &Rect) -> String {
    let Some(objs) = g.and_then(|g| g.objects.as_ref()) else { return String::new() };
    objs.iter()
        .filter(|o| o.is_container() && o.rect != *rect && contains(&o.rect, rect))
        .min_by_key(|o| area(&o.rect))
        .map(|o| format!("; inside {} {}", kind_label(&o.kind), coords(&o.rect)))
        .unwrap_or_default()
}

fn label(kinds: &BTreeSet<String>) -> &'static str {
    match kinds.len() {
        0 => "cells",
        1 => kind_label(kinds.iter().next().unwrap()),
        _ => "objects",
    }
}

/// Style transitions of the changed cells, grouped into column ranges with equal transitions.
fn style_note(base: &View, cur: &View, r: usize, changed: &[usize]) -> String {
    let mut ranges: Vec<(usize, usize, String, bool)> = Vec::new();
    for &c in changed {
        let (o, n) = (base.at(r, c), cur.at(r, c));
        if o.style == n.style {
            continue;
        }
        let t = style_transition(&o.style, &n.style);
        let blank = n.blank() && o.blank();
        match ranges.last_mut() {
            Some(x) if x.1 + 1 == c && x.2 == t => {
                x.1 = c;
                x.3 &= blank;
            }
            _ => ranges.push((c, c, t, blank)),
        }
    }
    if ranges.is_empty() {
        return String::new();
    }
    let all_blank = ranges.iter().all(|x| x.3);
    let distinct: BTreeSet<&String> = ranges.iter().map(|x| &x.2).collect();
    let body = if distinct.len() == 1 {
        let (a, b) = (ranges[0].0, ranges.last().unwrap().1);
        let n: usize = ranges.iter().map(|x| x.1 - x.0 + 1).sum();
        let where_ = if n == b - a + 1 { cols(a, b) } else { format!("{n} cells in {}", cols(a, b)) };
        format!("{where_} {}", ranges[0].2)
    } else {
        ranges.iter().map(|x| format!("{} {}", cols(x.0, x.1), x.2)).collect::<Vec<_>>().join("; ")
    };
    format!("; style changed{}: {body}", if all_blank { " on blank cells" } else { "" })
}

/// One span as an item. `keyframe`: the current content is already in current items, so the
/// span becomes a `gone` note for baseline text no longer shown, or an `other` style note.
fn describe(base: &View, cur: &View, base_g: Option<&Grid>, cur_g: &Grid, s: &Span, keyframe: bool, with_context: bool) -> Option<Out> {
    let (r, c0, c1) = (s.row, s.c0, s.c1);
    let rect = [r, c0, r, c1];
    let glyph_changed = s.changed.iter().any(|&c| base.at(r, c).glyph() != cur.at(r, c).glyph());
    let styles = style_note(base, cur, r, &s.changed);
    if !glyph_changed && styles.is_empty() {
        return None;
    }
    let cur_blank = cur.all_blank(r, c0, c1);
    let base_blank = base.all_blank(r, c0, c1);
    let (now, was) = (cur.content(r, c0, c1), base.content(r, c0, c1));
    if (cur_blank && !base_blank) || (keyframe && glyph_changed && !base_blank) {
        let kinds = if s.base_kinds.is_empty() { &s.cur_kinds } else { &s.base_kinds };
        let ctx = if with_context { context(base_g, &rect) } else { String::new() };
        let now = if cur_blank { "now blank".to_string() } else { format!("now {now}") };
        let text = format!("gone {} {} {was} (baseline, no longer shown); {now}{styles}{ctx}", label(kinds), coords(&rect));
        return Some(Out { text, rect: Some(rect), state: "gone" });
    }
    let ctx = if with_context { context(Some(cur_g), &rect) } else { String::new() };
    if keyframe {
        // Style-only, or new text on a blank baseline: the current text is in the current items.
        let what = if glyph_changed { format!("{now}; baseline blank") } else { format!("{now} same characters") };
        let text = format!("other: changed since previous delivery {} {what}{styles}{ctx}", coords(&rect));
        return Some(Out { text, rect: Some(rect), state: "other" });
    }
    let kinds = if s.cur_kinds.is_empty() { &s.base_kinds } else { &s.cur_kinds };
    let mut text = format!("current {} {} {now}", label(kinds), coords(&rect));
    if glyph_changed {
        text.push_str(&format!("; baseline {was}"));
    } else {
        text.push_str("; same characters as baseline");
    }
    if c0 == c1 && !base_blank && !cur_blank && glyph_changed && cur_g.objects.as_ref().is_some_and(|os| os.iter().any(|o| o.is_leaf() && o.rect == rect)) {
        text.push_str(&format!("; occluded {}", base.content(r,c0,c1)));
    }
    text.push_str(&styles);
    text.push_str(&ctx);
    Some(Out { text, rect: Some(rect), state: "current" })
}

/// Items for a list of spans, splitting any span whose text exceeds the per-item limit by columns
/// (never inside a wide character), and chunking a single cell's text into labelled parts.
pub fn change_items(base_g: Option<&Grid>, cur_g: &Grid, spans_in: Vec<Span>, keyframe: bool, with_context: bool, theme: &Style) -> Vec<Out> {
    let base = View { g: base_g, blank: blank_cell(theme) };
    let cur = View { g: Some(cur_g), blank: blank_cell(theme) };
    let mut out = Vec::new();
    let mut stack: Vec<Span> = spans_in.into_iter().rev().collect();
    while let Some(s) = stack.pop() {
        let Some(item) = describe(&base, &cur, base_g, cur_g, &s, keyframe, with_context) else { continue };
        if item.text.len() <= MAX_ITEM {
            out.push(item);
            continue;
        }
        let mut mid = s.c0 + (s.c1 - s.c0).div_ceil(2);
        while mid > s.c0 && cur.at(s.row, mid).continuation() {
            mid -= 1;
        }
        if s.c1 == s.c0 || mid == s.c0 {
            out.extend(parts(&item));
            continue;
        }
        let split = |a: usize, b: usize| Span { row: s.row, c0: a, c1: b, changed: s.changed.iter().copied().filter(|&c| a <= c && c <= b).collect(), cur_kinds: s.cur_kinds.clone(), base_kinds: s.base_kinds.clone() };
        let (left, right) = (split(s.c0, mid - 1), split(mid, s.c1));
        stack.push(right);
        stack.push(left);
    }
    out
}

/// Last resort for one indivisible description: consecutive labelled parts at char boundaries.
pub fn parts(item: &Out) -> Vec<Out> {
    let head = format!("{} (part ", item.state);
    let budget = MAX_ITEM - head.len() - 24;
    let mut pieces: Vec<String> = Vec::new();
    let mut cur = String::new();
    for ch in item.text.chars() {
        if cur.len() + ch.len_utf8() > budget {
            pieces.push(std::mem::take(&mut cur));
        }
        cur.push(ch);
    }
    pieces.push(cur);
    let n = pieces.len();
    pieces.into_iter().enumerate().map(|(k, p)| Out { text: format!("{head}{} of {n}) {p}", k + 1), rect: item.rect, state: item.state }).collect()
}

/// One `transient` item per supplied transient, oldest first as supplied.
struct Tr {
    rect: Rect,
    text: Option<String>,
    from: u64,
    to: u64,
}

/// The containing one-row object's text while transient `i` was shown, when every other cell of
/// the object is known for that interval: covered by a transient spanning it (one char per cell),
/// or never significant, never in another overlapping transient, and outside every animation.
/// `None` when any cell is uncertain; nothing is guessed.
fn reconstruct(trs: &[Tr], i: usize, obj: &Rect, cur: &View, significant: &BTreeSet<(usize, usize)>, anims: &[Rect]) -> Option<String> {
    let t = &trs[i];
    let (r, q) = (t.rect[0], t.rect);
    let mut s = String::new();
    for c in obj[1]..=obj[3] {
        if c == q[1] {
            s.push_str(t.text.as_deref()?);
        }
        if q[1] <= c && c <= q[3] {
            continue;
        }
        let cell = [r, c, r, c];
        let spanning = trs.iter().enumerate().find(|(j, o)| *j != i && contains(&o.rect, &cell) && o.from <= t.from && t.to <= o.to);
        if let Some((_, o)) = spanning {
            let chars: Vec<char> = o.text.as_deref()?.chars().collect();
            if chars.len() != o.rect[3] - o.rect[1] + 1 {
                return None;
            }
            s.push(chars[c - o.rect[1]]);
            continue;
        }
        let overlapping = trs.iter().enumerate().any(|(j, o)| j != i && contains(&o.rect, &cell) && o.from < t.to && t.from < o.to);
        if overlapping || significant.contains(&(r, c)) || anims.iter().any(|a| contains(a, &cell)) {
            return None;
        }
        let x = cur.at(r, c);
        s.push_str(if x.continuation() { "" } else if x.blank() { " " } else { &x.ch });
    }
    Some(s)
}

/// One `transient` item per supplied transient, oldest first as supplied. With `object_context`,
/// a transient inside a larger one-row object is described as that object's reconstructed text
/// when `reconstruct` can establish it (the item rect is then the object); otherwise the object is
/// named as context only.
pub fn transient_items(list: &[Value], base_g: Option<&Grid>, cur_g: &Grid, theme: &Style, significant: &BTreeSet<(usize, usize)>, animations: &[Value], object_context: bool) -> Vec<Out> {
    let base = View { g: base_g, blank: blank_cell(theme) };
    let cur = View { g: Some(cur_g), blank: blank_cell(theme) };
    let trs: Vec<Tr> = list
        .iter()
        .filter_map(|t| {
            Some(Tr {
                rect: t.get("rect").and_then(|r| parse_rect(r, cur_g.rows, cur_g.cols))?,
                text: t.get("text").and_then(Value::as_str).map(str::to_string),
                from: t.get("from_t").and_then(Value::as_u64)?,
                to: t.get("to_t").and_then(Value::as_u64)?,
            })
        })
        .collect();
    let anims: Vec<Rect> = animations.iter().filter_map(|a| a.get("rect").and_then(|r| parse_rect(r, cur_g.rows, cur_g.cols))).collect();
    let fallback = cur_g.objects.is_none().then(|| cur_g.cell_objects());
    let objs = cur_g.objects.as_ref().or(fallback.as_ref());
    let mut out = Vec::new();
    for t in list {
        let text = t.get("text").and_then(Value::as_str);
        let (from, to) = (t.get("from_t").and_then(Value::as_u64), t.get("to_t").and_then(Value::as_u64));
        let rect = t.get("rect").and_then(|r| parse_rect(r, cur_g.rows, cur_g.cols));
        let shown = match text {
            Some(s) if s.chars().all(|c| c == ' ') => "blank".to_string(),
            Some(s) => format!("\"{}\"", escape_text(s)),
            None => "(text not supplied)".to_string(),
        };
        let time = match (from, to) {
            (Some(a), Some(b)) => format!("shown from {} to {} ({})", ms(a), ms(b), ms(b.saturating_sub(a))),
            _ => "times not supplied".to_string(),
        };
        let Some(q) = rect else {
            let raw = t.get("rect").map(Value::to_string).unwrap_or_default();
            out.push(Out { text: format!("transient rect {raw} outside the current grid {shown} {time}; no longer shown"), rect: None, state: "transient" });
            continue;
        };
        let now_rows: Vec<String> = (q[0]..=q[2]).map(|r| cur.text(r, q[1], q[3])).collect();
        let base_rows: Vec<String> = (q[0]..=q[2]).map(|r| base.text(r, q[1], q[3])).collect();
        let now = if q[0] == q[2] { cur.content(q[0], q[1], q[3]) } else { format!("\"{}\"", escape_text(&now_rows.join("\n"))) };
        let mut relation = String::new();
        if text.is_some_and(|s| s == now_rows.join("")) {
            relation.push_str("; the same characters are shown now (transient styles are not supplied)");
        } else if base_g.is_some() && now_rows == base_rows {
            relation.push_str("; now back to the baseline");
        } else {
            relation.push_str("; replaced");
        }
        // Geometric context: the smallest current one-row object strictly containing the rect.
        let obj = objs.into_iter().flatten().filter(|o| o.is_leaf() && o.rect != q && contains(&o.rect, &q)).min_by_key(|o| area(&o.rect));
        let me = trs.iter().position(|x| x.rect == q && x.from == from.unwrap_or(u64::MAX) && x.to == to.unwrap_or(u64::MAX) && x.text.as_deref() == text);
        let recon = match (obj, me) {
            (Some(o), Some(i)) if object_context => reconstruct(&trs, i, &o.rect, &cur, significant, &anims).map(|s| (o, s)),
            _ => None,
        };
        let item = match (recon, obj) {
            (Some((o, then)), _) => {
                let r = o.rect;
                let text = format!(
                    "transient {} {} \"{}\" {time}; no longer shown; now {}; reconstructed from the supplied intermediate state {} {shown} ({}) and the object's other cells, which had no significant change then",
                    kind_label(&o.kind),
                    coords(&r),
                    escape_text(&then),
                    cur.content(r[0], r[1], r[3]),
                    coords(&q),
                    relation.trim_start_matches("; ")
                );
                Out { text, rect: Some(r), state: "transient" }
            }
            (None, Some(o)) => {
                let ctx = format!("; part of {} {} now {}", kind_label(&o.kind), coords(&o.rect), cur.content(o.rect[0], o.rect[1], o.rect[3]));
                Out { text: format!("transient {} {shown} {time}; no longer shown; now {now}{relation}{ctx}", coords(&q)), rect: Some(q), state: "transient" }
            }
            (None, None) => Out { text: format!("transient {} {shown} {time}; no longer shown; now {now}{relation}", coords(&q)), rect: Some(q), state: "transient" },
        };
        if item.text.len() <= MAX_ITEM {
            out.push(item);
        } else {
            out.extend(parts(&item));
        }
    }
    out
}

pub fn motion_items(list: &[Value], cur_g: &Grid, theme: &Style) -> Vec<Out> {
    let cur = View { g: Some(cur_g), blank: blank_cell(theme) };
    let mut out = Vec::new();
    for a in list {
        let rate = match a.get("rate_hz").and_then(Value::as_f64) {
            Some(h) => format!(" at {h:.1} changes/s"),
            None => String::new(),
        };
        let since = a.get("since_t").and_then(Value::as_u64).map(|t| format!(" since {}", ms(t))).unwrap_or_default();
        let Some(q) = a.get("rect").and_then(|r| parse_rect(r, cur_g.rows, cur_g.cols)) else {
            let raw = a.get("rect").map(Value::to_string).unwrap_or_default();
            out.push(Out { text: format!("motion rect {raw} outside the current grid: ongoing animation{rate}{since}"), rect: None, state: "motion" });
            continue;
        };
        let mut text = format!("motion {} ongoing animation{rate}{since}", coords(&q));
        if q[0] == q[2] {
            let now = cur.content(q[0], q[1], q[3]);
            if now.len() <= 400 {
                text.push_str(&format!("; now {now}"));
            }
        }
        let item = Out { text, rect: Some(q), state: "motion" };
        if item.text.len() <= MAX_ITEM {
            out.push(item);
        } else {
            out.extend(parts(&item));
        }
    }
    out
}
