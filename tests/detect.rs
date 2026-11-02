use jing_sight::features::Features;
use jing_sight::render::{render_screen, Fonts};
use jing_sight::screen::Screen;
use jing_sight::shapes::{annotate, assemble, attach_text, Kind, Obj, Rect, Zones};

fn cells_path(s: &Screen) -> Vec<Obj> {
    let mut objs = annotate(assemble(&Features::from_screen(s)), &Zones::new(3, 4, s.rows, s.cols));
    attach_text(&mut objs, s);
    objs
}

fn pixel_path(s: &Screen) -> Vec<Obj> {
    let img = render_screen(s, &Fonts::load(18.0).expect("a monospace font"));
    let (f, _) = Features::from_image(&img, s.cols, s.rows).unwrap();
    annotate(assemble(&f), &Zones::new(3, 4, s.rows, s.cols))
}

type Shape = (usize, Kind, Rect, Option<usize>, Option<Rect>);

fn shapes(objs: &[Obj]) -> Vec<Shape> {
    objs.iter().map(|o| (o.id, o.kind, o.cells, o.parent, o.label_cells)).collect()
}

fn synthetic() -> Screen {
    let rows = [
        format!("\x1b[7m{:<40}\x1b[0m", " App"),
        String::new(),
        format!("┌─ Files {}┐  ╔═ Ok? {}╗", "─".repeat(9), "═".repeat(11)),
        format!("│{:<17}│  ║{:17}║", " alpha", ""),
        format!("│\x1b[7m{:<17}\x1b[0m│  ║ \x1b[42m Yes \x1b[0m  \x1b[41m No \x1b[0m{:5}║", " beta", ""),
        format!("│{:<17}│  ║{:17}║", " gamma  delta", ""),
        format!("│{:<17}│  ║{:17}║", " x y", ""),
        format!("└{}┘  ╚{}╝", "─".repeat(17), "═".repeat(17)),
        String::new(),
        "─".repeat(12),
        "Status: ok".to_string(),
        String::new(),
    ];
    Screen::from_ansi_rows(&rows.join("\n"), 40, 12)
}

fn data(name: &str) -> Screen {
    let path = format!("{}/tests/data/{name}-100x30.ansi", env!("CARGO_MANIFEST_DIR"));
    Screen::from_ansi_rows(&std::fs::read_to_string(path).unwrap(), 100, 30)
}

#[test]
fn synthetic_screen_reads_as_designed() {
    use Kind::*;
    let objs = cells_path(&synthetic());
    let got: Vec<(usize, Kind, Rect, Option<&str>, Option<usize>)> =
        objs.iter().map(|o| (o.id, o.kind, o.cells, o.text.as_deref(), o.parent)).collect();
    let want = vec![
        (1, Bar, [0, 0, 0, 39], Some("App"), None),
        (2, Text, [0, 1, 0, 3], Some("App"), Some(1)),
        (3, Box, [2, 0, 7, 18], Some("Files"), None),
        (4, Text, [2, 3, 2, 7], Some("Files"), Some(3)),
        (5, Box, [2, 21, 7, 39], Some("Ok?"), None),
        (6, Text, [2, 24, 2, 26], Some("Ok?"), Some(5)),
        (7, Text, [3, 2, 3, 6], Some("alpha"), Some(3)),
        (8, Row, [4, 1, 4, 17], Some("beta"), Some(3)),
        (9, Chip, [4, 23, 4, 27], Some("Yes"), Some(5)),
        (10, Chip, [4, 30, 4, 33], Some("No"), Some(5)),
        (11, Text, [5, 2, 5, 6], Some("gamma"), Some(3)),
        (12, Text, [5, 9, 5, 13], Some("delta"), Some(3)),
        (13, Text, [6, 2, 6, 4], Some("x y"), Some(3)),
        (14, Rule, [9, 0, 9, 11], None, None),
        (15, Text, [10, 0, 10, 9], Some("Status: ok"), None),
    ];
    assert_eq!(got, want);
}

#[test]
fn fixture_screen_finds_panels_modal_buttons_and_bands() {
    let objs = cells_path(&data("fixture"));
    let find = |kind: Kind, cells: Rect| objs.iter().find(|o| o.kind == kind && o.cells == cells).map(|o| o.text.clone().unwrap_or_default());
    for (kind, cells, text) in [
        (Kind::Box, [2, 1, 20, 30], "Sources"),
        (Kind::Box, [2, 33, 20, 98], "Details"),
        (Kind::Box, [9, 52, 15, 85], "Confirm"),
        (Kind::Row, [6, 3, 6, 28], "northwind"),
        (Kind::Chip, [13, 60, 13, 64], "Yes"),
        (Kind::Chip, [13, 72, 13, 75], "No"),
        (Kind::Chip, [22, 2, 22, 5], "OK"),
        (Kind::Chip, [22, 9, 22, 16], "Cancel"),
        (Kind::Rule, [13, 34, 13, 51], ""),
        (Kind::Rule, [13, 86, 13, 97], ""),
    ] {
        assert_eq!(find(kind, cells).as_deref(), Some(text), "{kind:?} {cells:?}");
    }
    let count = |k: &[Kind]| objs.iter().filter(|o| k.contains(&o.kind)).count();
    assert_eq!(count(&[Kind::Box]), 3);
    assert_eq!(count(&[Kind::Bar]), 2);
    assert_eq!(count(&[Kind::Rule]), 2);
    assert_eq!(count(&[Kind::Row, Kind::Chip, Kind::Block]), 5);
    // 38 text runs, 5 of them folded into the highlighted row and the four buttons
    assert_eq!(count(&[Kind::Text, Kind::Glyph]), 33);
}

#[test]
fn pixels_agree_with_cells() {
    for (name, screen) in [("synthetic", synthetic()), ("fixture", data("fixture")), ("nano", data("nano"))] {
        let (cells, pixels) = (shapes(&cells_path(&screen)), shapes(&pixel_path(&screen)));
        let only_cells: Vec<_> = cells.iter().filter(|s| !pixels.contains(s)).collect();
        let only_pixels: Vec<_> = pixels.iter().filter(|s| !cells.contains(s)).collect();
        assert!(only_cells.is_empty() && only_pixels.is_empty(), "{name}: cells only {only_cells:?}\npixels only {only_pixels:?}");
    }
}

mod screenshots {
    use super::*;
    use image::{Rgb, RgbImage};
    use jing_sight::grid;

    /// Objects from a screenshot: find the viewport (or use `given`), crop, then the pixel path.
    fn from_shot(img: &RgbImage, cols: usize, rows: usize, given: Option<&str>) -> (grid::Viewport, Vec<Obj>) {
        let v = match given {
            Some(s) => grid::parse(s, cols, rows).unwrap(),
            None => grid::detect(img, cols, rows),
        };
        let crop = grid::crop(img, &v, cols, rows).unwrap();
        let (f, _) = Features::from_image(&crop, cols, rows).unwrap();
        (v, annotate(assemble(&f), &Zones::new(3, 4, rows, cols)))
    }

    /// The screen inside a window: outer colour, a title bar with a few dark marks, uneven padding.
    fn framed(screen: &RgbImage) -> RgbImage {
        let (w, h) = (screen.width(), screen.height());
        let mut img = RgbImage::from_pixel(w + 46, h + 70, Rgb([110, 90, 120]));
        for y in 20..h + 60 {
            for x in 10..w + 36 {
                img.put_pixel(x, y, Rgb([28, 28, 30]));
            }
        }
        for y in 20..40 {
            for x in 10..w + 36 {
                let mark = (14..26).contains(&y) && (x / 7) % 3 == 0 && x > 200 && x < 420;
                img.put_pixel(x, y, if mark { Rgb([40, 40, 40]) } else { Rgb([215, 210, 210]) });
            }
        }
        image::imageops::replace(&mut img, screen, 23, 47);
        img
    }

    #[test]
    fn framed_screens_find_their_grid() {
        let fonts = Fonts::load(18.0).unwrap();
        for (name, screen) in [("synthetic", synthetic()), ("fixture", data("fixture"))] {
            let want = shapes(&cells_path(&screen));
            let render = render_screen(&screen, &fonts);
            let (cw, ch) = (render.width() as f64 / screen.cols as f64, render.height() as f64 / screen.rows as f64);
            let (v, objs) = from_shot(&framed(&render), screen.cols, screen.rows, None);
            assert!((v.x - 23.0).abs() < 1.0 && (v.y - 47.0).abs() < 1.0, "{name}: {v:?}");
            assert!((v.cell_w - cw).abs() < 0.01 && (v.cell_h - ch).abs() < 0.02, "{name}: {v:?}");
            assert_eq!(shapes(&objs), want, "{name}");
        }
    }

    #[test]
    fn tui_test_screenshots_read_like_the_cells() {
        let want = shapes(&cells_path(&data("fixture")));
        for (file, x, y, cw, ch) in [
            ("tui-test-fixture-100x30.png", 39.0, 62.0, 10.0, 21.0),
            ("tui-test-fixture-100x30-zoom1.5.png", 58.5, 93.0, 15.0, 31.5),
        ] {
            let path = format!("{}/tests/data/{file}", env!("CARGO_MANIFEST_DIR"));
            let img = image::open(path).unwrap().to_rgb8();
            let (v, objs) = from_shot(&img, 100, 30, None);
            assert!((v.x - x).abs() < 1.0 && (v.y - y).abs() < 1.0, "{file}: {v:?}");
            assert!((v.cell_w - cw).abs() < 0.01 && (v.cell_h - ch).abs() < 0.01, "{file}: {v:?}");
            assert_eq!(shapes(&objs), want, "{file}: detected");
            let given = format!("{x},{y},{},{}", cw * 100.0, ch * 30.0);
            assert_eq!(shapes(&from_shot(&img, 100, 30, Some(&given)).1), want, "{file}: given viewport");
        }
    }
}
