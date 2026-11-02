//! Live mode: a Zellij pane (existing, or a spawned fixture) drives the engine on the real clock.
//! The engine evaluates on exactly two triggers: a frame arriving, or a wake it armed itself.

use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use crate::frames::{self, FixtureSession, Subscriber};
use crate::screen::Screen;
use crate::watch::engine::{Delivery, Engine, Frame, Slots};
use crate::zellij;

pub struct LiveOptions<'a> {
    pub session: Option<&'a str>,
    /// Watch this pane...
    pub pane: Option<&'a str>,
    /// ...or spawn this fixture in an owned session and watch it.
    pub fixture: Option<&'a [String]>,
    pub oracle: Option<&'a Path>,
    /// Stop after this long; `None` runs until the pane closes.
    pub duration: Option<Duration>,
    /// Also write a frames file of what was seen.
    pub record: Option<&'a Path>,
    pub seed: u64,
}

/// Run until the pane closes or `duration` passes. `on_delivery` is called for each delivery as it
/// happens. Returns the engine.
pub fn watch(slots: Slots, opts: &LiveOptions, mut on_delivery: impl FnMut(&Delivery)) -> Result<Engine, String> {
    let t0 = frames::monotonic_ns();
    let fixture = match opts.fixture {
        Some(f) => Some(FixtureSession::start(f, t0, opts.oracle)?),
        None => None,
    };
    let (session, pane) = match (&fixture, opts.pane) {
        (Some(fx), _) => (Some(fx.session.clone()), fx.pane.clone()),
        (None, Some(p)) => {
            let id = zellij::normalize(p);
            let panes = zellij::panes(opts.session)?;
            let pane = panes.into_iter().find(|x| x.id == id).ok_or_else(|| format!("pane {id} not found"))?;
            (opts.session.map(str::to_string), pane)
        }
        (None, None) => return Err("give a pane or a fixture".into()),
    };
    let (cols, rows) = (pane.cols, pane.rows);
    let sub = Subscriber::start(session.as_deref(), &pane.id)?;
    let theme = serde_json::json!({"fg": "#cccccc", "bg": "#1c1c1e"});
    let mut engine = Engine::new(slots, &pane.id, theme, opts.seed, "live", cols, rows);
    engine.start("cells")?;
    let mut recorder = match opts.record {
        Some(p) => {
            let f = std::fs::File::create(p).map_err(|e| format!("cannot write {}: {e}", p.display()))?;
            let mut w = std::io::BufWriter::new(f);
            use std::io::Write as _;
            writeln!(w, "{}", frames::header(&pane.id, cols, rows, "jing-sight-record", &format!("live watch of {} {cols}x{rows}", pane.id))).map_err(|e| e.to_string())?;
            Some(w)
        }
        None => None,
    };
    let deadline = opts.duration.map(|d| std::time::Instant::now() + d);
    let mut seq = 0u64;
    let mut primed = false;
    let mut delivered = 0usize;
    let mut last_t = 0u64;
    loop {
        let now = frames::monotonic_ns() - t0;
        // Wait for a frame, the armed wake, or the deadline, whichever is first.
        let mut wait = Duration::from_secs(3600);
        if let Some(wt) = engine.wake_t {
            wait = wait.min(Duration::from_nanos(wt.saturating_sub(now)));
        }
        if let Some(dl) = deadline {
            wait = wait.min(dl.saturating_duration_since(std::time::Instant::now()));
        }
        match sub.rx.recv_timeout(wait) {
            Ok((at, vp)) => {
                let t = at - t0;
                let screen = Screen::from_ansi_rows(&vp.join("\n"), cols, rows);
                let json = frames::frame(&screen, seq, t, Some(&vp), true);
                if let Some(w) = recorder.as_mut() {
                    use std::io::Write as _;
                    let _ = writeln!(w, "{json}");
                }
                let frame = Frame { seq, t, screen, json };
                seq += 1;
                last_t = t;
                if !primed {
                    engine.reset(t, "start", cols, rows);
                    engine.prime(frame);
                    primed = true;
                } else {
                    engine.frame(frame);
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                let now = frames::monotonic_ns() - t0;
                if deadline.is_some_and(|dl| std::time::Instant::now() >= dl) {
                    break;
                }
                engine.run_wake_due(now);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                // The pane is gone (or Zellij is).
                let now = frames::monotonic_ns() - t0;
                engine.reset(now, "closed", cols, rows);
                break;
            }
        }
        for d in &engine.deliveries[delivered..] {
            on_delivery(d);
        }
        delivered = engine.deliveries.len();
    }
    if let Some(fx) = &fixture {
        fx.send_quit();
    }
    engine.finish(last_t, 0);
    for d in &engine.deliveries[delivered..] {
        on_delivery(d);
    }
    Ok(engine)
}

pub fn delivery_json(d: &Delivery) -> Value {
    serde_json::to_value(d).unwrap()
}
