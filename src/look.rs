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
use crate::shapes::{self, Obj, Zones};

pub enum Source {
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
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", unsafe { libc::geteuid() })))
        .join("tuisee")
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
    let Source::Image { path, cols, rows, viewport: given } = &opts.source;
    let (cols, rows) = (*cols, *rows);
    let img = image::open(path).map_err(|e| format!("cannot read image {}: {e}", path.display()))?.to_rgb8();
    let viewport = match given {
        Some(s) => grid::parse(s, cols, rows)?,
        None => grid::detect(&img, cols, rows),
    };
    let img = grid::crop(&img, &viewport, cols, rows)?;
    let (features, img) = Features::from_image(&img, cols, rows)?;
    let zones = Zones::new(opts.zones.0, opts.zones.1, rows, cols);
    let objs = shapes::annotate(shapes::assemble(&features), &zones);
    let mut hash = DefaultHasher::new();
    img.as_raw().hash(&mut hash);
    let source = format!("image {} · {} · shapes only, no text (a screenshot carries no characters)", path.display(), viewport.describe(cols, rows));
    finish(&source, cols, rows, None, Some(viewport), zones, objs, opts.max_objects, hash.finish(), opts.overlay.then_some(img))
}

pub fn inspect_screen(screen: &Screen, source: &str, zones: (usize, usize), max_objects: usize, overlay: bool) -> Result<Look, String> {
    let zones = Zones::new(zones.0, zones.1, screen.rows, screen.cols);
    let objs = screen_objects(screen, &zones);
    let mut hash = DefaultHasher::new();
    (screen.cols, screen.rows, screen.cursor, &screen.cells).hash(&mut hash);
    let img = if overlay { Some(render::render_screen(screen, fonts()?)) } else { None };
    finish(source, screen.cols, screen.rows, screen.cursor, None, zones, objs, max_objects, hash.finish(), img)
}

#[allow(clippy::too_many_arguments)]
fn finish(source: &str, cols: usize, rows: usize, cursor: Option<(usize, usize)>, viewport: Option<grid::Viewport>,
          zones: Zones, objs: Vec<Obj>, max_objects: usize, hash: u64, image: Option<image::RgbImage>) -> Result<Look, String> {
    let reported = &objs[..objs.len().min(max_objects)];
    let snapshot = format!("{:08x}", hash as u32);
    let mut png = Vec::new();
    let mut path = None;
    if let Some(img) = image {
        let overlay = render::overlay(&img, cols, rows, reported, &zones, fonts()?);
        overlay.write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png).map_err(|e| format!("cannot encode overlay: {e}"))?;
        let dir = out_dir();
        std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        let p = dir.join(format!("{snapshot}-{}x{}-{}.png", zones.rows, zones.cols, reported.len()));
        std::fs::write(&p, &png).map_err(|e| format!("cannot write {}: {e}", p.display()))?;
        prune(&dir, 32);
        path = Some(p);
    }

    let text = format_text(source, cols, rows, cursor, &snapshot, &zones, &objs, max_objects, path.as_deref());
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
