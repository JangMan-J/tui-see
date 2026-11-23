use serde_json::{json, Value};
use std::io::{self, BufRead, Write};
use unicode_segmentation::UnicodeSegmentation;

type Rect = [usize; 4];

#[derive(Clone)]
struct Frame {
    rows: usize,
    cols: usize,
    cells: Vec<Vec<String>>,
    styles: Vec<Vec<Value>>,
}

fn number(v: &Value, key: &str) -> Result<usize, String> {
    v.get(key)
        .and_then(Value::as_u64)
        .and_then(|x| usize::try_from(x).ok())
        .ok_or_else(|| format!("missing or invalid {key}"))
}

fn rect(v: &Value, frame: &Frame) -> Result<Rect, String> {
    let a = v.as_array().ok_or("invalid rectangle")?;
    if a.len() != 4 {
        return Err("invalid rectangle length".into());
    }
    let mut r = [0; 4];
    for (i, x) in a.iter().enumerate() {
        r[i] = x
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or("invalid rectangle coordinate")?;
    }
    if r[0] > r[2] || r[2] >= frame.rows || r[1] > r[3] || r[3] >= frame.cols {
        return Err("rectangle outside frame".into());
    }
    Ok(r)
}

fn frame(v: &Value) -> Result<Frame, String> {
    let rows = number(v, "rows")?;
    let cols = number(v, "cols")?;
    if rows == 0 || cols == 0 {
        return Err("empty grid".into());
    }
    let cells = v
        .get("cells")
        .and_then(Value::as_array)
        .ok_or("missing cells")?;
    let runs = v
        .get("styles")
        .and_then(Value::as_array)
        .ok_or("missing styles")?;
    let table = v
        .get("style_table")
        .and_then(Value::as_array)
        .ok_or("missing style_table")?;
    if cells.len() != rows || runs.len() != rows {
        return Err("row count mismatch".into());
    }
    let mut out_cells = Vec::with_capacity(rows);
    let mut out_styles = Vec::with_capacity(rows);
    for r in 0..rows {
        let row = cells[r].as_array().ok_or("bad cell row")?;
        if row.len() != cols {
            return Err("column count mismatch".into());
        }
        let mut line = Vec::with_capacity(cols);
        for ch in row {
            let s = ch.as_str().ok_or("non-string cell")?;
            if s.chars().any(char::is_control) {
                return Err("control character in cell".into());
            }
            line.push(s.to_owned());
        }
        let mut styles = Vec::with_capacity(cols);
        for run in runs[r].as_array().ok_or("bad style row")? {
            let a = run.as_array().ok_or("bad style run")?;
            if a.len() != 3 {
                return Err("bad style run length".into());
            }
            let start = a[0].as_u64().ok_or("bad style start")? as usize;
            let len = a[1].as_u64().ok_or("bad style length")? as usize;
            let index = a[2].as_u64().ok_or("bad style index")? as usize;
            if start != styles.len()
                || start > cols
                || len == 0
                || len > cols - start
                || index >= table.len()
            {
                return Err("invalid style coverage".into());
            }
            for _ in 0..len {
                styles.push(table[index].clone());
            }
        }
        if styles.len() != cols {
            return Err("incomplete style coverage".into());
        }
        out_cells.push(line);
        out_styles.push(styles);
    }
    Ok(Frame {
        rows,
        cols,
        cells: out_cells,
        styles: out_styles,
    })
}

fn location(row: usize, a: usize, b: usize) -> String {
    format!("r{row} c{a}-{b}")
}

fn label(state: &str, row: usize, a: usize, b: usize, content: &str) -> String {
    if content.trim().is_empty() {
        format!("{state} {} blank", location(row, a, b))
    } else {
        format!("{state} {} «{content}»", location(row, a, b))
    }
}

fn row_text(f: &Frame, row: usize, a: usize, b: usize) -> String {
    f.cells[row][a..=b].join("")
}

// Prefer the readable label; use the structured item's state and rect when
// those words would make otherwise representable content exceed the limit.
fn bounded_label(
    state: &str,
    row: usize,
    a: usize,
    b: usize,
    content: &str,
) -> Result<String, String> {
    let verbose = label(state, row, a, b, content);
    if verbose.len() <= 2000 {
        return Ok(verbose);
    }
    let compact = format!("{state} [{row},{a},{row},{b}] {content}");
    if compact.len() <= 2000 {
        return Ok(compact);
    }
    if content.len() <= 2000 {
        return Ok(content.to_owned());
    }
    Err(format!(
        "formatter limit: {state} content needs partitioning"
    ))
}

fn is_exempt(s: &str) -> bool {
    s.chars()
        .next()
        .is_some_and(|c| ('\u{2500}'..='\u{259f}').contains(&c))
}

// A diff or gone item has no whole-run constraint. Partition by cells, keeping
// continuation cells with their leading wide glyph and preserving exact text.
fn partition_row(
    f: &Frame,
    row: usize,
    a: usize,
    b: usize,
    state: &str,
) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    let mut start = a;
    while start <= b {
        let mut best = None;
        for stop in start..=b {
            let text = row_text(f, row, start, stop);
            if text.len() > 2000 {
                break;
            }
            if stop < b && f.cells[row][stop + 1].is_empty() {
                continue;
            }
            if let Ok(text) = bounded_label(state, row, start, stop, &text) {
                best = Some((stop, text));
            }
        }
        let (stop, text) = best.ok_or_else(|| {
            format!("boundary: indivisible {state} cell at r{row} c{start} exceeds 2000 bytes")
        })?;
        out.push(item(text, Some([row, start, row, stop]), state)?);
        start = stop + 1;
    }
    Ok(out)
}

fn item(text: String, rect: Option<Rect>, state: &str) -> Result<Value, String> {
    if text.len() > 2000 {
        return Err(format!("{state} item exceeds 2000 UTF-8 bytes"));
    }
    if text.chars().any(|c| c.is_control() && c != '\n') {
        return Err("item contains control character".into());
    }
    Ok(json!({"text": text, "rect": rect, "state": state}))
}

// Never split a nonblank, non-exempt run: the harness checks its whole text
// against the smallest containing current item.
fn keyframe_row(f: &Frame, row: usize) -> Result<Vec<Value>, String> {
    let Some(end) = f.cells[row].iter().rposition(|s| s != " " && !s.is_empty()) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    let mut start = 0;
    while start <= end {
        let mut best = None;
        for stop in start..=end {
            let right = if stop == end { f.cols - 1 } else { stop };
            let content = row_text(f, row, start, stop);
            if content.len() > 2000 {
                break;
            }
            let boundary = stop == end
                || f.cells[row][stop + 1] == " "
                || is_exempt(&f.cells[row][stop])
                || is_exempt(&f.cells[row][stop + 1]);
            if boundary {
                if let Ok(text) = bounded_label("current", row, start, right, &content) {
                    best = Some((stop, text));
                }
            }
        }
        let (stop, text) = match best {
            Some(best) => best,
            None if f.cells[row][start] == " " => {
                start += 1;
                continue;
            }
            None => return Err(format!("contract infeasibility: indivisible keyframe run at r{row} c{start} exceeds 2000 bytes")),
        };
        let right = if stop == end { f.cols - 1 } else { stop };
        out.push(item(text, Some([row, start, row, right]), "current")?);
        start = stop + 1;
    }
    Ok(out)
}

// Changed spans expand to whole contiguous words and one context cell on either side.
fn spans(f: &Frame, row: usize, touched: &[bool], scope: &str) -> Vec<(usize, usize)> {
    if !touched.iter().any(|x| *x) {
        return Vec::new();
    }
    if scope == "row" {
        return vec![(0, f.cols - 1)];
    }
    let mut selected = touched.to_vec();
    for (c, changed) in touched.iter().enumerate() {
        if !changed {
            continue;
        }
        let mut left = c;
        while left > 0 && f.cells[row][left - 1] != " " {
            left -= 1;
        }
        let mut right = c;
        while right + 1 < f.cols && f.cells[row][right + 1] != " " {
            right += 1;
        }
        for flag in selected
            .iter_mut()
            .take((right + 2).min(f.cols))
            .skip(left.saturating_sub(1))
        {
            *flag = true;
        }
    }
    let mut out = Vec::new();
    let mut c = 0;
    while c < f.cols {
        if !selected[c] {
            c += 1;
            continue;
        }
        let a = c;
        while c + 1 < f.cols && selected[c + 1] {
            c += 1;
        }
        out.push((a, c));
        c += 1;
    }
    out
}

fn style_text(s: &Value) -> String {
    format!(
        "fg={} bg={} bold={} dim={} underline={}",
        s["fg"].as_str().unwrap_or("?"),
        s["bg"].as_str().unwrap_or("?"),
        s["bold"].as_bool().unwrap_or(false),
        s["dim"].as_bool().unwrap_or(false),
        s["underline"].as_bool().unwrap_or(false)
    )
}

// Group only adjacent cells with the same effective before/after style pair.
fn style_items(
    base: &Frame,
    cur: &Frame,
    row: usize,
    touched: &[bool],
    scope: &str,
) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    let mut c = 0;
    while c < cur.cols {
        if !touched[c] || base.styles[row][c] == cur.styles[row][c] {
            c += 1;
            continue;
        }
        let a = c;
        if scope == "group" {
            while c + 1 < cur.cols
                && touched[c + 1]
                && base.styles[row][c + 1] == base.styles[row][a]
                && cur.styles[row][c + 1] == cur.styles[row][a]
            {
                c += 1;
            }
        }
        let content = row_text(cur, row, a, c);
        let transition = format!(
            "effective style {} → {}",
            style_text(&base.styles[row][a]),
            style_text(&cur.styles[row][a])
        );
        let verbose = format!("{}; {transition}", label("current", row, a, c, &content));
        let text = if verbose.len() <= 2000 {
            verbose
        } else {
            // The rect identifies the styled cells; do not replicate a long
            // run just to annotate its already-emitted current content.
            format!("current {} {transition}", location(row, a, c))
        };
        out.push(item(text, Some([row, a, row, c]), "current")?);
        c += 1;
    }
    Ok(out)
}

// Keep every supplied state even when a multi-row transient exceeds one item's text limit.
// Each part identifies the same original rectangle and exact temporal bounds.
fn transient_items(
    where_: &str,
    r: Rect,
    from: usize,
    to: usize,
    content: &str,
) -> Result<Vec<Value>, String> {
    let prefix = format!("transient {where_} from {from} ns to {to} ns");
    if prefix.len() + content.len() + " «»".len() <= 2000 {
        return Ok(vec![item(
            format!("{prefix} «{content}»"),
            Some(r),
            "transient",
        )?]);
    }
    // The suffix depends on the actual part count. Repack if the number of
    // digits grows, rather than reserving six digits for every occurrence.
    let mut digits = 1;
    let parts = loop {
        let suffix_len = format!(" part {}/{} «»", "9".repeat(digits), "9".repeat(digits)).len();
        let capacity = 2000usize
            .checked_sub(prefix.len() + suffix_len)
            .ok_or("formatter limit: transient coordinates and times exceed item limit")?;
        let mut parts: Vec<String> = Vec::new();
        let mut part = String::new();
        for grapheme in content.graphemes(true) {
            if grapheme.len() > capacity {
                if grapheme.len() > 2000 {
                    return Err(
                        "contract infeasibility: transient grapheme exceeds 2000 bytes".into(),
                    );
                }
                // A large grapheme and long occurrence bounds may not fit in
                // one item. Offer bounds first, then adjacent literal parts.
                let mut chunks = Vec::new();
                let mut chunk = String::new();
                for g in content.graphemes(true) {
                    if g.len() > 2000 {
                        return Err(
                            "contract infeasibility: transient grapheme exceeds 2000 bytes".into(),
                        );
                    }
                    if chunk.len() + g.len() > 2000 - "«»".len() && !chunk.is_empty() {
                        chunks.push(std::mem::take(&mut chunk));
                    }
                    chunk.push_str(g);
                }
                if !chunk.is_empty() {
                    chunks.push(chunk);
                }
                let mut result = vec![item(
                    format!("{prefix}; following {} literal part(s)", chunks.len()),
                    Some(r),
                    "transient",
                )?];
                for chunk in chunks {
                    let text = if chunk.len() + "«»".len() <= 2000 {
                        format!("«{chunk}»")
                    } else {
                        chunk
                    };
                    result.push(item(text, Some(r), "transient")?);
                }
                return Ok(result);
            }
            if part.len() + grapheme.len() > capacity {
                parts.push(std::mem::take(&mut part));
            }
            part.push_str(grapheme);
        }
        if !part.is_empty() {
            parts.push(part);
        }
        if parts.len().to_string().len() <= digits {
            break parts;
        }
        digits = parts.len().to_string().len();
    };
    let count = parts.len();
    parts
        .into_iter()
        .enumerate()
        .map(|(i, part)| {
            item(
                format!("{prefix} part {}/{} «{part}»", i + 1, count),
                Some(r),
                "transient",
            )
        })
        .collect()
}

fn compose(req: &Value, diff_scope: &str, style_scope: &str) -> Result<Value, String> {
    let cur = frame(req.get("current").ok_or("missing current frame")?)?;
    let base = req
        .get("baseline")
        .filter(|v| !v.is_null())
        .map(frame)
        .transpose()?;
    if base
        .as_ref()
        .is_some_and(|b| b.rows != cur.rows || b.cols != cur.cols)
    {
        return Err("baseline grid does not match current grid".into());
    }
    let keyframe = req
        .get("keyframe")
        .and_then(Value::as_bool)
        .ok_or("missing keyframe")?;
    let budget = number(req, "budget_bytes")?;
    let mut touched = vec![vec![false; cur.cols]; cur.rows];
    for s in req
        .get("significant")
        .and_then(Value::as_array)
        .ok_or("missing significant")?
    {
        let r = rect(s, &cur)?;
        for line in touched.iter_mut().take(r[2] + 1).skip(r[0]) {
            for flag in line.iter_mut().take(r[3] + 1).skip(r[1]) {
                *flag = true;
            }
        }
    }
    let mut current = Vec::new();
    if keyframe {
        for row in 0..cur.rows {
            current.extend(keyframe_row(&cur, row)?);
        }
    } else {
        for (row, flags) in touched.iter().enumerate() {
            for (a, b) in spans(&cur, row, flags, diff_scope) {
                current.extend(partition_row(&cur, row, a, b, "current")?);
            }
        }
    }
    let mut history = Vec::new();
    if let Some(base) = &base {
        for (row, flags) in touched.iter().enumerate() {
            // Baseline words affected by glyph edits were present, but their former content is gone.
            let mut seen = vec![false; cur.cols];
            for c in 0..cur.cols {
                if !flags[c]
                    || base.cells[row][c] == cur.cells[row][c]
                    || base.cells[row][c] == " "
                    || base.cells[row][c].is_empty()
                    || seen[c]
                {
                    continue;
                }
                let mut a = c;
                while a > 0 && base.cells[row][a - 1] != " " && !base.cells[row][a - 1].is_empty() {
                    a -= 1;
                }
                let mut b = c;
                while b + 1 < cur.cols
                    && base.cells[row][b + 1] != " "
                    && !base.cells[row][b + 1].is_empty()
                {
                    b += 1;
                }
                for flag in seen.iter_mut().take(b + 1).skip(a) {
                    *flag = true;
                }
                let previous = row_text(base, row, a, b);
                let verbose = format!("gone {} baseline «{previous}»", location(row, a, b));
                if verbose.len() <= 2000 {
                    history.push(item(verbose, Some([row, a, row, b]), "gone")?);
                } else {
                    history.extend(partition_row(base, row, a, b, "gone")?);
                }
            }
            // On a keyframe, don't introduce smaller current rectangles: they would break
            // the harness' smallest-containing-item text check for a nonblank run.
            if keyframe {
                for note in style_items(base, &cur, row, flags, style_scope)? {
                    let r = note["rect"].as_array().ok_or("style rectangle missing")?;
                    let a = r[1].as_u64().ok_or("bad style start")? as usize;
                    let b = r[3].as_u64().ok_or("bad style end")? as usize;
                    let target = current.iter_mut().find(|it| {
                        let x = &it["rect"];
                        x[0] == row
                            && x[1].as_u64().is_some_and(|n| n as usize <= a)
                            && x[3].as_u64().is_some_and(|n| n as usize >= b)
                    });
                    if let Some(it) = target {
                        let addition = format!("; {}", note["text"].as_str().unwrap_or(""));
                        let s = it["text"].as_str().unwrap_or("").to_string() + &addition;
                        if s.len() <= 2000 {
                            it["text"] = json!(s);
                        } else {
                            current.push(note);
                        }
                    } else {
                        current.push(note);
                    }
                }
            } else {
                current.extend(style_items(base, &cur, row, flags, style_scope)?);
            }
        }
    }
    if keyframe {
        let bytes: usize = current
            .iter()
            .map(|x| x["text"].as_str().unwrap_or("").len())
            .sum::<usize>()
            + current.len().saturating_sub(1);
        if bytes > budget {
            return Err(format!("formatter limit: required keyframe current items total {bytes} bytes exceeds budget {budget}"));
        }
    }
    let mut items = current;
    items.extend(history);
    for tr in req
        .get("transients")
        .and_then(Value::as_array)
        .ok_or("missing transients")?
    {
        let r = rect(tr.get("rect").ok_or("transient missing rect")?, &cur)?;
        let from = number(tr, "from_t")?;
        let to = number(tr, "to_t")?;
        let content = tr
            .get("text")
            .and_then(Value::as_str)
            .ok_or("transient without cell text")?;
        let where_ = if r[0] == r[2] {
            location(r[0], r[1], r[3])
        } else {
            format!("r{}-{} c{}-{}", r[0], r[2], r[1], r[3])
        };
        items.extend(transient_items(&where_, r, from, to, content)?);
    }
    let now = number(req, "t")?;
    for anim in req
        .get("animations")
        .and_then(Value::as_array)
        .ok_or("missing animations")?
    {
        let r = rect(anim.get("rect").ok_or("animation missing rect")?, &cur)?;
        let since = anim
            .get("since_t")
            .and_then(Value::as_u64)
            .map_or("unknown".into(), |t| format!("{t} ns"));
        let rate = anim
            .get("rate_hz")
            .and_then(Value::as_f64)
            .map_or("unknown".into(), |n| format!("{n} Hz"));
        items.push(item(
            format!(
                "motion r{}-{} c{}-{} at {now} ns, since {since}; rate {rate}",
                r[0], r[2], r[1], r[3]
            ),
            Some(r),
            "motion",
        )?);
    }
    let dropped = number(req, "transients_dropped")?;
    if dropped > 0 {
        items.push(item(format!("other: harness transients_dropped={dropped}; these states were not supplied to compose"), None, "other")?);
    }
    Ok(json!({"type": "composed", "items": items, "image": null}))
}

fn main() -> io::Result<()> {
    let mut diff_scope = "span".to_string();
    let mut style_scope = "group".to_string();
    let stdin = io::stdin();
    let mut stdout = io::BufWriter::new(io::stdout().lock());
    for line in stdin.lock().lines() {
        let line = line?;
        let reply = match serde_json::from_str::<Value>(&line) {
            Err(e) => json!({"type": "error", "message": format!("invalid JSON: {e}")}),
            Ok(v) => match v["type"].as_str() {
                Some("hello")
                    if v["protocol"] == 2 && v["slot"] == "compose" && v["source"] == "cells" =>
                {
                    diff_scope = v["params"]["diff_scope"]
                        .as_str()
                        .unwrap_or("span")
                        .to_owned();
                    style_scope = v["params"]["style_scope"]
                        .as_str()
                        .unwrap_or("group")
                        .to_owned();
                    if ["span", "row"].contains(&diff_scope.as_str())
                        && ["group", "cell"].contains(&style_scope.as_str())
                    {
                        json!({"type": "ready"})
                    } else {
                        json!({"type": "error", "message": "unsupported comparison parameter"})
                    }
                }
                Some("reset" | "prime") => json!({"type": "ok"}),
                Some("compose") => compose(&v, &diff_scope, &style_scope).unwrap_or_else(|err| {
                    eprintln!("rows compose: {err}");
                    json!({"type": "error", "message": err})
                }),
                _ => json!({"type": "error", "message": "unknown request or unsupported hello"}),
            },
        };
        writeln!(stdout, "{reply}")?;
        stdout.flush()?;
    }
    Ok(())
}
