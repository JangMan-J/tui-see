//! Feed terminal output to the vision tracker and deliver updates on its deadline.
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub fn validate(program: &[String], cols: u16, rows: u16) -> Result<(), String> {
    if program.first().is_none_or(String::is_empty) {
        return Err("supply a program and its arguments".into());
    }
    if cols == 0 || rows == 0 || usize::from(cols) * usize::from(rows) > 40_000 {
        return Err("supply a nonempty viewport with at most 40000 cells".into());
    }
    Ok(())
}

pub fn run(
    program: &[String],
    cols: u16,
    rows: u16,
    cancelled: &AtomicBool,
    mut emit: impl FnMut(Value, &dyn Fn() -> Option<Value>) -> Result<(), String>,
) -> Result<(), String> {
    validate(program, cols, rows)?;
    let mut tracker = crate::vision_stream::Tracker::new();
    let start = Instant::now();
    let now_ms = || start.elapsed().as_millis() as u64;
    let capture = crate::tui_test::run(program, cols, rows, cancelled, |screen, source_ms| {
        if let Some(screen) = screen {
            tracker.ingest(screen, source_ms);
        }
        if let Some(event) = tracker.flush(now_ms()) {
            emit(event, &|| tracker.snapshot())?;
        }
        Ok(())
    });
    if let Some(deadline) = tracker.deadline_ms() {
        while now_ms() < deadline && !cancelled.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(
                deadline.saturating_sub(now_ms()).min(20),
            ));
        }
        if !cancelled.load(Ordering::Relaxed) {
            if let Some(event) = tracker.flush(now_ms()) {
                emit(event, &|| tracker.snapshot())?;
            }
        }
    }
    capture
}
