//! Profiling harness: run the --once summary pipeline on a dump-screen --ansi fixture, no Zellij.
//! Usage: observe_bench <fixture.ansi> [frames]
use std::time::Instant;

use jing_sight::observe::{Config, Source, Tracker};
use jing_sight::screen::Screen;

/// Visible text of one ANSI dump row (SGR/cursor sequences stripped), for dims without Zellij facts.
fn visible(line: &str) -> String {
    let mut out = String::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            for n in chars.by_ref() {
                if n.is_ascii_alphabetic() { break; }
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn main() {
    let path = std::env::args().nth(1).expect("usage: observe_bench <fixture.ansi> [frames]");
    let frames: u64 = std::env::args().nth(2).and_then(|s| s.parse().ok()).unwrap_or(1);
    let text = std::fs::read_to_string(&path).expect("read fixture");
    let cfg = Config { session: "s".into(), pane: "terminal_1".into(), poll_ms: 500, heartbeat_ms: 1000, lines: 12 };
    let line: Vec<&str> = text.lines().collect();
    let cols = line.iter().map(|l| visible(l).chars().count()).max().unwrap_or(80).max(20);
    let rows = line.len().max(1);
    for _ in 0..frames {
        let t0 = Instant::now();
        let mut tr = Tracker::new(cfg.clone(), 1_000_000, 0);
        tr.facts(jing_sight::observe::Facts { rows, cols, ..Default::default() });
        tr.frame(1000, Source::Poll, &text);
        let out = tr.final_line(1000);
        println!("{}x{} {} bytes out, {:?}", rows, cols, out.len(), t0.elapsed());
        println!("{}", out);
    }
    // Diagnostics: how many cells differ from the default background?
    let s = Screen::from_ansi_rows(&text, cols, rows);
    let n_bg = s.cells.iter().filter(|c| c.bg != jing_sight::screen::DEFAULT_BG).count();
    println!("cells={} nondefault_bg={}", s.cells.len(), n_bg);
}
