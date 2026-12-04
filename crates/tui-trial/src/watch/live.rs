//! Drive the entrant engine with live terminal cells and elapsed-time wakes.
use super::engine::{Delivery, Engine, Frame, Slots};
use crate::frames;
use std::{io::Write, path::Path, sync::atomic::AtomicBool, time::Duration};

pub struct LiveOptions<'a> {
    pub program: &'a [String],
    pub cols: u16,
    pub rows: u16,
    pub oracle: Option<&'a Path>,
    pub duration: Option<Duration>,
    pub record: Option<&'a Path>,
    pub seed: u64,
}

pub fn watch(
    slots: Slots,
    opts: &LiveOptions,
    cancelled: &AtomicBool,
    mut deliver: impl FnMut(&Delivery),
) -> Result<(Engine, u64), String> {
    let name = opts.program.first().ok_or("supply a program")?;
    let (cols, rows) = (usize::from(opts.cols), usize::from(opts.rows));
    let theme = serde_json::json!({"fg":"#cccccc","bg":"#1c1c1e"});
    let mut engine = Engine::new(slots, name, theme, opts.seed, "live", cols, rows);
    engine.start("cells")?;
    let mut writer = opts
        .record
        .map(std::fs::File::create)
        .transpose()
        .map_err(|e| e.to_string())?
        .map(std::io::BufWriter::new);
    if let Some(w) = &mut writer {
        writeln!(
            w,
            "{}",
            frames::header(name, cols, rows, "tui-trial-record", "live watch")
        )
        .map_err(|e| e.to_string())?;
    }
    let mut seq = 0;
    let mut size = (cols, rows);
    let mut emitted = 0;
    let mut last = 0;
    frames::capture(
        opts.program,
        opts.cols,
        opts.rows,
        opts.duration,
        opts.oracle,
        cancelled,
        |screen, t| {
            last = t;
            if let Some(screen) = screen {
                let json = frames::frame(&screen, seq, t, None, true);
                if let Some(w) = &mut writer {
                    writeln!(w, "{json}").map_err(|e| e.to_string())?;
                }
                let dims = (screen.cols, screen.rows);
                let frame = Frame {
                    seq,
                    t,
                    screen,
                    json,
                };
                if seq == 0 || dims != size {
                    engine.reset(t, if seq == 0 { "start" } else { "resize" }, dims.0, dims.1);
                    engine.prime(frame);
                    size = dims;
                } else {
                    engine.frame(frame);
                }
                seq += 1;
            } else if seq > 0 {
                engine.run_wake_due(t);
            }
            for d in &engine.deliveries[emitted..] {
                deliver(d);
            }
            emitted = engine.deliveries.len();
            Ok(())
        },
    )?;
    engine.finish(last, 0);
    for d in &engine.deliveries[emitted..] {
        deliver(d);
    }
    if let Some(w) = &mut writer {
        w.flush().map_err(|e| e.to_string())?;
    }
    Ok((engine, seq))
}
