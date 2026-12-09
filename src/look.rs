//! Numbered objects, lettered zones, and optional overlays from terminal cells or a screenshot.

use std::fmt::Write as _;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Cursor;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::features::Features;
use crate::grid;
use crate::render::{self, Fonts};
use crate::screen::Screen;
use crate::shapes::{self, Kind, Obj, Rect, Zones};
use crate::region::Region;

pub enum Source {
    ActiveWindow { cols: usize, rows: usize, viewport: Option<String> },
    CaptureCommand { argv: Vec<String>, cols: usize, rows: usize },
    /// `viewport`: `x,y,w,h` in pixels; detected when absent.
    Image { path: PathBuf, cols: usize, rows: usize, viewport: Option<String> },
}

pub struct Options {
    pub source: Source,
    /// Zone grid as (rows, cols).
    pub zones: (usize, usize),
    pub max_objects: usize,
    /// Render the overlay PNG and write it under the runtime dir. Off by default: a machine reader of
    /// `--json` has no use for the file.
    pub overlay: bool,
}

pub struct Look {
    pub text: String,
    pub json: Value,
    pub png: Vec<u8>,
    pub path: Option<PathBuf>,
}

pub const DEFAULT_ZONES: (usize, usize) = (3, 4);
pub const DEFAULT_MAX_OBJECTS: usize = 150;
const FONT_PX: f32 = 18.0;
const MAX_TEXT: usize = 60;

pub fn parse_zones(s: &str) -> Result<(usize, usize), String> {
    let bad = || format!("zones must look like 3x4 (rows x cols, at most 26 zones); got {s:?}");
    let (r, c) = s.split_once(['x', 'X']).ok_or_else(bad)?;
    let (r, c): (usize, usize) = (r.trim().parse().map_err(|_| bad())?, c.trim().parse().map_err(|_| bad())?);
    if r == 0 || c == 0 || r.checked_mul(c).is_none_or(|n| n > 26) {
        return Err(bad());
    }
    Ok((r, c))
}

fn out_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("TUISEE_DIR") {
        return PathBuf::from(d);
    }
    if let Some(d) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(d).join("tui-see");
    }
    let uid = unsafe { libc::geteuid() };
    let run_user = PathBuf::from(format!("/run/user/{uid}"));
    if run_user.is_dir() {
        return run_user.join("tui-see");
    }
    std::env::temp_dir().join(format!("tui-see-{uid}"))
}

/// Fonts load once per process: fontconfig lookups cost more than a whole look.
pub(crate) fn fonts() -> Result<&'static Fonts, String> {
    static FONTS: std::sync::OnceLock<Result<Fonts, String>> = std::sync::OnceLock::new();
    FONTS.get_or_init(|| Fonts::load(FONT_PX)).as_ref().map_err(Clone::clone)
}

/// Overlays live in a RAM-backed directory; keep only the newest ones.
fn prune(dir: &Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut pngs: Vec<(std::time::SystemTime, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().is_some_and(|x| x == "png"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    pngs.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, p) in pngs.into_iter().skip(keep) {
        let _ = std::fs::remove_file(p);
    }
}

pub fn look(opts: &Options) -> Result<Look, String> {
    look_region(opts, None)
}

pub fn look_region(opts: &Options, region: Option<&Region>) -> Result<Look, String> {
    let (img, label, cols, rows, given) = match &opts.source {
        Source::ActiveWindow { cols, rows, viewport } => {
            Screen::validate_capture_size(*cols, *rows)?;
            (crate::desktop_capture::active_window()?, "active desktop window".to_owned(), *cols, *rows, viewport)
        }
        Source::CaptureCommand { argv, cols, rows } => {
            Screen::validate_capture_size(*cols, *rows)?;
            let screen = crate::ansi_capture::capture_rows(argv, *cols, *rows)?;
            return inspect_screen_region(&screen, "live terminal capture", opts.zones, opts.max_objects, opts.overlay, region);
        }
        Source::Image { path, cols, rows, viewport } => {
            let image = image::open(path).map_err(|e| format!("cannot read image {}: {e}", path.display()))?.to_rgb8();
            (image, format!("image {}", path.display()), *cols, *rows, viewport)
        }
    };
    let region = region.map(|r| r.resolve(rows, cols, opts.zones)).transpose()?;
    let viewport = match given {
        Some(s) => grid::parse(s, cols, rows)?,
        None if matches!(&opts.source, Source::ActiveWindow { .. }) => grid::Viewport {
            x: 0.0, y: 0.0,
            cell_w: f64::from(img.width()) / cols as f64,
            cell_h: f64::from(img.height()) / rows as f64,
            detected: false,
        },
        None => grid::detect(&img, cols, rows),
    };
    let img = grid::crop(&img, &viewport, cols, rows)?;
    let (features, img) = Features::from_image(&img, cols, rows)?;
    let zones = Zones::new(opts.zones.0, opts.zones.1, rows, cols);
    let objs = select_objects(shapes::annotate(shapes::assemble(&features), &zones), region, &zones, None);
    let mut hash = DefaultHasher::new();
    img.as_raw().hash(&mut hash);
    let source = format!("{label} · {} · shapes only", viewport.describe(cols, rows));
    finish(&source, cols, rows, None, Some(viewport), zones, objs, opts.max_objects, hash.finish(), opts.overlay.then_some(img), region)
}

pub fn inspect_screen(screen: &Screen, source: &str, zones: (usize, usize), max_objects: usize, overlay: bool) -> Result<Look, String> {
    inspect_screen_region(screen, source, zones, max_objects, overlay, None)
}

pub fn inspect_screen_region(screen: &Screen, source: &str, zones: (usize, usize), max_objects: usize, overlay: bool, region: Option<&Region>) -> Result<Look, String> {
    let region = region.map(|r| r.resolve(screen.rows, screen.cols, zones)).transpose()?;
    let zones = Zones::new(zones.0, zones.1, screen.rows, screen.cols);
    let objs = select_objects(screen_objects(screen, &zones), region, &zones, Some(screen));
    let mut hash = DefaultHasher::new();
    (screen.cols, screen.rows, screen.cursor, &screen.cells).hash(&mut hash);
    let img = if overlay { Some(render::render_screen(screen, fonts()?)) } else { None };
    finish(source, screen.cols, screen.rows, screen.cursor, None, zones, objs, max_objects, hash.finish(), img, region)
}

fn intersection(a: Rect, b: Rect) -> Option<Rect> {
    let r = [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])];
    (r[0] <= r[2] && r[1] <= r[3]).then_some(r)
}

fn select_objects(mut objs: Vec<Obj>, region: Option<Rect>, zones: &Zones, screen: Option<&Screen>) -> Vec<Obj> {
    let Some(region) = region else { return objs };
    objs.retain_mut(|o| {
        let Some(cells) = intersection(o.cells, region) else { return false };
        if cells == o.cells { return true; }
        let old = o.cells;
        let label = o.label_cells;
        let has_text = o.text.is_some() && (o.kind != Kind::Box || old[0] == cells[0]);
        o.cells = cells;
        o.clipped = true;
        o.center = ((cells[0]+cells[2])/2, (cells[1]+cells[3])/2);
        o.zone = zones.at(o.center.0, o.center.1);
        o.rel = None;
        o.label_cells = label.and_then(|rect| intersection(rect, region));
        o.text = None;
        if has_text && (label.is_none() || o.label_cells.is_some()) {
            if let Some(screen) = screen { shapes::attach_text(std::slice::from_mut(o), screen); }
        }
        true
    });
    // Relative positions published alongside a clipped parent use its visible bounds.
    let parents: std::collections::HashMap<_, _> = objs.iter().filter(|o| o.clipped).map(|o| (o.id, o.cells)).collect();
    for o in &mut objs {
        if let Some(rect) = o.parent.and_then(|id| parents.get(&id)) {
            o.rel = Some(shapes::relative_center(o.center, *rect));
        }
    }
    objs
}

#[allow(clippy::too_many_arguments)]
fn finish(source: &str, cols: usize, rows: usize, cursor: Option<(usize, usize)>, viewport: Option<grid::Viewport>,
          zones: Zones, objs: Vec<Obj>, max_objects: usize, hash: u64, image: Option<image::RgbImage>, region: Option<Rect>) -> Result<Look, String> {
    let cursor = cursor.filter(|&(row, col)| region.is_none_or(|rect| crate::region::contains(rect, row, col)));
    let reported = &objs[..objs.len().min(max_objects)];
    let snapshot = format!("{:08x}", hash as u32);
    let mut png = Vec::new();
    let mut path = None;
    if let Some(img) = image {
        let overlay = render::overlay_region(&img, cols, rows, reported, &zones, fonts()?, region.unwrap_or([0,0,rows-1,cols-1]));
        overlay.write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png).map_err(|e| format!("cannot encode overlay: {e}"))?;
        let dir = out_dir();
        std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        let area = region.map(|[t,l,b,r]| format!("-{t}-{l}-{b}-{r}")).unwrap_or_default();
        let p = dir.join(format!("{snapshot}{area}-{}x{}-{}.png", zones.rows, zones.cols, reported.len()));
        std::fs::write(&p, &png).map_err(|e| format!("cannot write {}: {e}", p.display()))?;
        prune(&dir, 32);
        path = Some(p);
    }

    let source_line = region.map(|[t,l,b,r]| format!("{source} · region r{t}-{b} c{l}-{r}"));
    let text = format_text(source_line.as_deref().unwrap_or(source), cols, rows, cursor, &snapshot, &zones, &objs, max_objects, path.as_deref());
    let mut json = json!({
        "version": 1,
        "source": source,
        "cols": cols,
        "rows": rows,
        "cursor": cursor,
        "snapshot": snapshot,
        "zones": { "rows": zones.rows, "cols": zones.cols, "row_edges": zones.row_edges, "col_edges": zones.col_edges },
        "viewport": viewport,
        "total_objects": objs.len(),
        "objects": reported,
    });
    if let Some(region) = region { json["region"] = json!(region); }
    if let Some(p) = &path {
        json["overlay"] = json!(p);
    }
    Ok(Look { text, json, png, path })
}

#[allow(clippy::too_many_arguments)]
fn format_text(source: &str, cols: usize, rows: usize, cursor: Option<(usize, usize)>, snapshot: &str, zones: &Zones, objs: &[Obj], max: usize, path: Option<&Path>) -> String {
    let mut s = String::new();
    let cursor = cursor.map_or("cursor hidden or unknown".to_string(), |(r, c)| format!("cursor r{r} c{c}"));
    let last = zones.letter(zones.rows - 1, zones.cols - 1);
    let _ = writeln!(s, "{source}");
    let _ = writeln!(s, "{cols}x{rows} cells · {cursor} · snapshot {snapshot} · zones A-{last} ({}x{}, row-major) · {} objects", zones.rows, zones.cols, objs.len());
    if let Some(path) = path {
        let _ = writeln!(s, "overlay {}", path.display());
    }
    s.push_str(&object_lines(objs, max));
    s
}

/// Numbered objects of a cell screen, with their text.
pub fn screen_objects(screen: &Screen, zones: &Zones) -> Vec<Obj> {
    let mut objs = shapes::annotate(shapes::assemble(&Features::from_screen(screen)), zones);
    shapes::attach_text(&mut objs, screen);
    objs
}

/// One line per object, at most `max`, then a line saying how many were left out.
pub fn object_lines(objs: &[Obj], max: usize) -> String {
    let mut s = String::new();
    for o in objs.iter().take(max) {
        let [r0, c0, r1, c1] = o.cells;
        let rows = if r1 > r0 { format!("r{r0}-{r1}") } else { format!("r{r0}") };
        let mut line = format!("#{:<3} {:<5} {}  {:<8} c{c0}-{c1}", o.id, o.kind.as_str(), o.zone, rows);
        if o.clipped { line.push_str(" (clipped)"); }
        if let Some(t) = &o.text {
            let first = t.lines().next().unwrap_or("");
            let mut shown: String = first.chars().take(MAX_TEXT).collect();
            if first.chars().count() > MAX_TEXT {
                shown.push('…');
            }
            let more = t.lines().count().saturating_sub(1);
            let _ = write!(line, "  {shown:?}");
            if more > 0 {
                let _ = write!(line, " (+{more} lines)");
            }
        }
        if let Some(p) = o.parent {
            let _ = write!(line, "  in #{p}");
        }
        let _ = writeln!(s, "{line}");
    }
    if objs.len() > max {
        let _ = writeln!(s, "… {} more objects not listed (raise max_objects)", objs.len() - max);
    }
    s
}

#[cfg(test)]
mod region_tests {
    use super::*;

    #[test]
    fn crossing_text_is_clipped_without_renumbering_the_object() {
        let screen = Screen::from_ansi_rows("PRIVATEvisibleSECRET", 20, 1);
        let zones = Zones::new(1, 1, 1, 20);
        let objects = screen_objects(&screen, &zones);
        let id = objects.iter().find(|o| o.text.as_deref() == Some("PRIVATEvisibleSECRET")).unwrap().id;
        let partial = select_objects(objects, Some([0,7,0,13]), &zones, Some(&screen));
        let text = partial.iter().find(|o| o.id == id).unwrap();
        assert!(text.clipped);
        assert_eq!(text.cells, [0,7,0,13]);
        assert_eq!(text.center, (0,10));
        assert_eq!(text.text.as_deref(), Some("visible"));
    }
}
