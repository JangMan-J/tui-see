//! Keyframe current items (spec section 6.5): one item per detected object, cell-based repair of
//! coverage gaps, and item text derived from exactly the runs each item is the smallest container
//! of, using the harness's own tie rule (first item in order among equal areas).

use std::collections::BTreeSet;

use crate::grid::{area, cols, contains, coords, kind_label, style_vs, Grid, Rect, Style};

pub const MAX_ITEM: usize = 2000;
/// Owned runs on one row are shown as one quoted segment across at most this many blank cells.
pub const MERGE_GAP: usize = 4;

/// A run: maximal non-blank, non-exempt cells on one row (section 6.5).
#[derive(Clone, Debug)]
pub struct Run {
    pub row: usize,
    pub start: usize,
    pub end: usize,
}

pub fn runs(g: &Grid) -> (Vec<Run>, Vec<(usize, usize)>) {
    let (mut runs, mut exempt) = (Vec::new(), Vec::new());
    for r in 0..g.rows {
        let mut c = 0;
        while c < g.cols {
            let cell = g.at(r, c);
            if cell.blank() {
                c += 1;
                continue;
            }
            if cell.exempt() {
                exempt.push((r, c));
                c += 1;
                continue;
            }
            let start = c;
            while c < g.cols && !g.at(r, c).blank() && !g.at(r, c).exempt() {
                c += 1;
            }
            runs.push(Run { row: r, start, end: c - 1 });
        }
    }
    (runs, exempt)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// From a supplied object.
    Object,
    /// Coverage repair from cells.
    Repair,
    /// A piece of an item that exceeded the per-item limit.
    Chunk,
    /// Budget fallback: one item per row extent.
    Row,
}

#[derive(Clone, Debug)]
pub struct KItem {
    pub rect: Rect,
    pub label: Option<String>,
    pub fill_bg: Option<String>,
    pub styles: bool,
    /// Text without any header: only when header plus run cannot fit the per-item limit.
    pub bare: bool,
    pub origin: Origin,
}

impl KItem {
    fn new(rect: Rect, label: Option<&str>, origin: Origin) -> KItem {
        KItem { rect, label: label.map(str::to_string), fill_bg: None, styles: false, bare: false, origin }
    }
}

/// Contract infeasibility or an internal failure, reported as an explicit error, never truncated.
#[derive(Debug)]
pub struct Fail(pub String);

/// Owner of each run: the smallest current item containing it, first in order among equals (the
/// harness's `min_by_key`). Also returns exempt cells no item covers.
pub fn assign(g: &Grid, items: &[KItem], runs: &[Run], exempt: &[(usize, usize)]) -> (Vec<Option<usize>>, Vec<(usize, usize)>) {
    let mut by_row: Vec<Vec<usize>> = vec![Vec::new(); g.rows];
    for (i, it) in items.iter().enumerate() {
        for row in &mut by_row[it.rect[0]..=it.rect[2]] {
            row.push(i);
        }
    }
    let owners = runs
        .iter()
        .map(|run| {
            let span = [run.row, run.start, run.row, run.end];
            by_row[run.row].iter().copied().filter(|&i| contains(&items[i].rect, &span)).min_by_key(|&i| area(&items[i].rect))
        })
        .collect();
    let uncovered = exempt.iter().copied().filter(|&(r, c)| !by_row[r].iter().any(|&i| contains(&items[i].rect, &[r, c, r, c]))).collect();
    (owners, uncovered)
}

/// Segments of owned runs: (row, start, end), merging neighbouring runs across short blank gaps.
fn segments(owned: &[usize], runs: &[Run]) -> Vec<(usize, usize, usize)> {
    let mut out: Vec<(usize, usize, usize, usize)> = Vec::new(); // row, start, end, last run index
    for &i in owned {
        let run = &runs[i];
        match out.last_mut() {
            Some(s) if s.0 == run.row && s.3 + 1 == i && run.start - s.2 - 1 <= MERGE_GAP => {
                s.2 = run.end;
                s.3 = i;
            }
            _ => out.push((run.row, run.start, run.end, i)),
        }
    }
    out.into_iter().map(|(r, a, b, _)| (r, a, b)).collect()
}

fn seg_style(g: &Grid, r: usize, a: usize, b: usize, base: &Style) -> String {
    let styles: BTreeSet<&Style> = (a..=b).map(|c| g.at(r, c)).filter(|c| !c.blank()).map(|c| &c.style).collect();
    if styles.len() > 1 {
        return " [mixed styles]".into();
    }
    match styles.into_iter().next().map(|s| style_vs(s, base)) {
        Some(s) if !s.is_empty() => format!(" [{s}]"),
        _ => String::new(),
    }
}

pub fn render(g: &Grid, it: &KItem, owned: &[usize], runs: &[Run], theme: &Style) -> Result<String, Fail> {
    let segs = segments(owned, runs);
    let mut texts = Vec::with_capacity(segs.len());
    for &(r, a, b) in &segs {
        texts.push(g.span_text(r, a, b).map_err(|c| Fail(format!("contract infeasible: keyframe cell r{r} c{c} holds a non-whitespace control character, which item text cannot carry (spec 4.4); not dropped or replaced")))?);
    }
    let one_row = it.rect[0] == it.rect[2];
    if it.bare {
        return Ok(texts.join(if one_row { " " } else { "\n" }));
    }
    let mut s = String::from("current");
    if let Some(l) = &it.label {
        s.push(' ');
        s.push_str(l);
    }
    s.push(' ');
    s.push_str(&coords(&it.rect));
    let mut base = theme.clone();
    if let Some(bg) = &it.fill_bg {
        s.push_str(" bg ");
        s.push_str(bg);
        base.bg = bg.clone();
    }
    for (k, (&(r, a, b), t)) in segs.iter().zip(&texts).enumerate() {
        let end = g.display_end(r, b);
        if one_row {
            s.push_str(if k == 0 { " \"" } else { "; \"" });
            s.push_str(t);
            s.push('"');
            if !(segs.len() == 1 && a == it.rect[1] && (b == it.rect[3] || end == it.rect[3])) {
                s.push_str(" at ");
                s.push_str(&cols(a, end));
            }
        } else {
            s.push_str(&format!("\nr{r} {} \"{t}\"", cols(a, end)));
        }
        if it.styles {
            s.push_str(&seg_style(g, r, a, b, &base));
        }
    }
    Ok(s)
}

/// Split the owned runs of an item over the limit into one-row chunk items that fit. Chunks hold
/// consecutive runs only (no other item's run in between), so a chunk takes no foreign run.
fn chunks(g: &Grid, owned: &[usize], runs: &[Run], theme: &Style) -> Result<Vec<KItem>, Fail> {
    let mut out = Vec::new();
    let mut cur: Vec<usize> = Vec::new();
    let make = |set: &[usize]| KItem::new([runs[set[0]].row, runs[set[0]].start, runs[set[0]].row, runs[*set.last().unwrap()].end], Some("cells"), Origin::Chunk);
    let fits = |set: &[usize]| render(g, &make(set), set, runs, theme).map(|t| t.len() <= MAX_ITEM);
    for &i in owned {
        let joinable = cur.last().is_some_and(|&p| p + 1 == i && runs[p].row == runs[i].row);
        if joinable {
            let mut trial = cur.clone();
            trial.push(i);
            if fits(&trial)? {
                cur = trial;
                continue;
            }
        }
        if !cur.is_empty() {
            out.push(single(g, &cur, runs, theme, &make)?);
        }
        cur = vec![i];
    }
    if !cur.is_empty() {
        out.push(single(g, &cur, runs, theme, &make)?);
    }
    Ok(out)
}

/// A chunk item; header dropped only when header plus a single run exceeds the limit, and an
/// explicit infeasibility error when the run alone does.
fn single(g: &Grid, set: &[usize], runs: &[Run], theme: &Style, make: &dyn Fn(&[usize]) -> KItem) -> Result<KItem, Fail> {
    let mut it = make(set);
    if render(g, &it, set, runs, theme)?.len() <= MAX_ITEM {
        return Ok(it);
    }
    it.bare = true;
    let t = render(g, &it, set, runs, theme)?;
    if t.len() <= MAX_ITEM {
        return Ok(it);
    }
    let run = &runs[set[0]];
    Err(Fail(format!(
        "contract infeasible: keyframe run r{} c{}-{} is {} bytes; the per-item text limit is {MAX_ITEM} bytes and a run must be a substring of one item (spec 6.5); not truncated",
        run.row,
        run.start,
        run.end,
        t.len()
    )))
}

fn sort(items: &mut [KItem]) {
    items.sort_by_key(|it| (it.rect[0], it.rect[1], std::cmp::Reverse(area(&it.rect))));
}

pub struct Fitted {
    pub items: Vec<KItem>,
    pub texts: Vec<String>,
    pub uncovered_runs: usize,
    pub uncovered_exempt: usize,
}

/// Assign, render, and split items over the per-item limit until every item fits.
pub fn fit(g: &Grid, mut items: Vec<KItem>, runs: &[Run], exempt: &[(usize, usize)], theme: &Style) -> Result<Fitted, Fail> {
    sort(&mut items);
    for _ in 0..(runs.len() * 4 + 64) {
        let (owners, uncovered) = assign(g, &items, runs, exempt);
        let mut owned: Vec<Vec<usize>> = vec![Vec::new(); items.len()];
        for (ri, o) in owners.iter().enumerate() {
            if let Some(i) = o {
                owned[*i].push(ri);
            }
        }
        let mut texts = Vec::with_capacity(items.len());
        for (i, it) in items.iter().enumerate() {
            texts.push(render(g, it, &owned[i], runs, theme)?);
        }
        let over: Vec<usize> = (0..items.len()).filter(|&i| texts[i].len() > MAX_ITEM).collect();
        if over.is_empty() {
            let uncovered_runs = owners.iter().filter(|o| o.is_none()).count();
            return Ok(Fitted { items, texts, uncovered_runs, uncovered_exempt: uncovered.len() });
        }
        let mut added = Vec::new();
        for &i in &over {
            if items[i].styles || items[i].fill_bg.is_some() {
                items[i].styles = false;
                items[i].fill_bg = None;
                continue;
            }
            let parts = chunks(g, &owned[i], runs, theme)?;
            if parts.len() == 1 && parts[0].rect == items[i].rect {
                items[i] = parts.into_iter().next().unwrap();
            } else {
                added.extend(parts);
            }
        }
        items.extend(added);
        sort(&mut items);
    }
    Err(Fail("internal: keyframe item splitting did not converge".into()))
}

pub enum Repair {
    RowGap,
    Cluster,
    None,
}

/// Repair items for runs no item contains and exempt cells no item covers.
pub fn repair(g: &Grid, items: &[KItem], runs: &[Run], exempt: &[(usize, usize)], how: &Repair) -> Vec<KItem> {
    let (owners, uncovered) = assign(g, items, runs, exempt);
    let mut pieces: Vec<(usize, usize, usize)> = owners.iter().zip(runs).filter(|(o, _)| o.is_none()).map(|(_, r)| (r.row, r.start, r.end)).collect();
    pieces.extend(uncovered.iter().map(|&(r, c)| (r, c, c)));
    pieces.sort();
    match how {
        Repair::None => Vec::new(),
        Repair::RowGap => {
            let mut out: Vec<Rect> = Vec::new();
            for (r, a, b) in pieces {
                match out.last_mut() {
                    Some(q) if q[0] == r && a <= q[3] + 2 => q[3] = q[3].max(b),
                    _ => out.push([r, a, r, b]),
                }
            }
            out.into_iter().map(|q| KItem::new(q, Some("cells"), Origin::Repair)).collect()
        }
        Repair::Cluster => {
            let mut mark = vec![false; g.rows * g.cols];
            for &(r, a, b) in &pieces {
                for c in a..=b {
                    mark[r * g.cols + c] = true;
                }
            }
            let mut seen = vec![false; g.rows * g.cols];
            let mut out = Vec::new();
            for start in 0..mark.len() {
                if !mark[start] || seen[start] {
                    continue;
                }
                seen[start] = true;
                let mut stack = vec![start];
                let mut q = [usize::MAX, usize::MAX, 0, 0];
                while let Some(i) = stack.pop() {
                    let (r, c) = (i / g.cols, i % g.cols);
                    q = [q[0].min(r), q[1].min(c), q[2].max(r), q[3].max(c)];
                    for dr in -1i64..=1 {
                        for dc in -1i64..=1 {
                            let (nr, nc) = (r as i64 + dr, c as i64 + dc);
                            if nr < 0 || nc < 0 || nr >= g.rows as i64 || nc >= g.cols as i64 {
                                continue;
                            }
                            let j = nr as usize * g.cols + nc as usize;
                            if mark[j] && !seen[j] {
                                seen[j] = true;
                                stack.push(j);
                            }
                        }
                    }
                }
                out.push(KItem::new(q, Some("cells"), Origin::Repair));
            }
            out
        }
    }
}

/// Object items with geometric labels and fill colours.
pub fn object_items(g: &Grid) -> Vec<KItem> {
    g.objects
        .iter()
        .flatten()
        .map(|o| {
            let mut it = KItem::new(o.rect, Some(kind_label(&o.kind)), Origin::Object);
            if o.is_fill() {
                it.fill_bg = Some(g.at(o.rect[0], o.rect[1]).style.bg.clone());
            }
            it.styles = true;
            it
        })
        .collect()
}

/// Budget fallback: one item per row's non-blank extent.
pub fn row_items(g: &Grid, bare: bool) -> Vec<KItem> {
    (0..g.rows)
        .filter_map(|r| {
            let (a, b) = g.content_bounds(r, 0, g.cols - 1)?;
            let mut it = KItem::new([r, a, r, b], None, Origin::Row);
            it.bare = bare;
            Some(it)
        })
        .collect()
}

pub fn total(texts: &[String]) -> usize {
    texts.iter().map(String::len).sum::<usize>() + texts.len().saturating_sub(1)
}

/// Mirror of the harness keyframe rules (engine `check_keyframe`) plus the per-item limit, for
/// final self-verification. Items are (rect, text) of `current` items in delivery order.
pub fn verify(g: &Grid, items: &[(Rect, &str)]) -> Result<(), String> {
    let collapse = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    for (rect, text) in items {
        if text.len() > MAX_ITEM {
            return Err(format!("item {} is {} bytes", coords(rect), text.len()));
        }
        if text.chars().any(|c| c.is_control() && c != '\n') {
            return Err(format!("item {} has a control character", coords(rect)));
        }
    }
    let (runs, exempt) = runs(g);
    for &(r, c) in &exempt {
        if !items.iter().any(|(q, _)| contains(q, &[r, c, r, c])) {
            return Err(format!("cell r{r} c{c} outside every current item"));
        }
    }
    for run in &runs {
        let span = [run.row, run.start, run.row, run.end];
        let want: String = (run.start..=run.end).map(|c| g.at(run.row, c).ch.as_str()).collect();
        match items.iter().filter(|(q, _)| contains(q, &span)).min_by_key(|(q, _)| area(q)) {
            None => return Err(format!("run r{} c{}-{} {want:?} is not inside one current item", run.row, run.start, run.end)),
            Some((_, t)) if !collapse(t).contains(&collapse(&want)) => return Err(format!("run r{} c{}-{} {want:?} is not in the text of its smallest current item", run.row, run.start, run.end)),
            _ => {}
        }
    }
    Ok(())
}
