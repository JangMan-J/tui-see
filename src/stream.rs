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
    run_with_input(
        program,
        cols,
        rows,
        cancelled,
        |_| Ok(()),
        |_, _, _| Ok(()),
        |event, snapshot, _screen| emit(event, snapshot),
    )
}

pub fn capture_raw(
    program: &[String],
    cols: u16,
    rows: u16,
    cancelled: &AtomicBool,
    mut on_tick: impl FnMut(Option<crate::screen::Screen>, u64, &dyn Fn(&str) -> Result<(), String>) -> Result<(), String>,
) -> Result<(), String> {
    validate(program, cols, rows)?;
    let handle = std::cell::OnceCell::new();
    crate::tui_test::run_with_input(
        program,
        cols,
        rows,
        cancelled,
        |input| {
            let _ = handle.set(input);
            Ok(())
        },
        |screen, t_ms| {
            let send_text = |text: &str| {
                if let Some(input) = handle.get() {
                    input.dispatch(None, Some(text), None)
                } else {
                    Ok(())
                }
            };
            on_tick(screen, t_ms, &send_text)
        },
    )
}

pub(crate) fn run_with_input(
    program: &[String],
    cols: u16,
    rows: u16,
    cancelled: &AtomicBool,
    on_ready: impl FnOnce(crate::tui_test::InputHandle) -> Result<(), String>,
    on_source: impl FnMut(&crate::screen::Screen, &Value, u64) -> Result<(), String>,
    emit: impl FnMut(Value, &dyn Fn() -> Option<Value>, &crate::screen::Screen) -> Result<(), String>,
) -> Result<(), String> {
    validate(program, cols, rows)?;
    drive(
        cancelled,
        |on_tick| {
            crate::tui_test::run_with_input(program, cols, rows, cancelled, on_ready, on_tick)
        },
        on_source,
        emit,
    )
}

pub(crate) fn attach_with_input(
    name: &str,
    cancelled: &AtomicBool,
    on_ready: impl FnOnce(crate::tui_test::InputHandle) -> Result<(), String>,
    on_source: impl FnMut(&crate::screen::Screen, &Value, u64) -> Result<(), String>,
    emit: impl FnMut(Value, &dyn Fn() -> Option<Value>, &crate::screen::Screen) -> Result<(), String>,
) -> Result<(), String> {
    if crate::zellij::is_zellij_target(name) {
        drive(
            cancelled,
            |on_tick| crate::zellij::attach_with_input(name, cancelled, on_ready, on_tick),
            on_source,
            emit,
        )
    } else {
        drive(
            cancelled,
            |on_tick| crate::tui_test::attach_with_input(name, cancelled, on_ready, on_tick),
            on_source,
            emit,
        )
    }
}

fn drive(
    cancelled: &AtomicBool,
    capture: impl FnOnce(
        &mut dyn FnMut(Option<crate::screen::Screen>, u64) -> Result<(), String>,
    ) -> Result<(), String>,
    mut on_source: impl FnMut(&crate::screen::Screen, &Value, u64) -> Result<(), String>,
    mut emit: impl FnMut(
        Value,
        &dyn Fn() -> Option<Value>,
        &crate::screen::Screen,
    ) -> Result<(), String>,
) -> Result<(), String> {
    let mut tracker = crate::vision_stream::Tracker::new();
    let start = Instant::now();
    let now_ms = || start.elapsed().as_millis() as u64;
    let capture = capture(&mut |screen, source_ms| {
        if let Some(screen) = screen {
            tracker.ingest(screen, source_ms);
            let (screen, observation) = tracker
                .latest_observation()
                .expect("ingested a source frame");
            on_source(screen, observation, source_ms)?;
        }
        if let Some(event) = tracker.flush(now_ms()) {
            emit(
                event,
                &|| tracker.snapshot(),
                tracker
                    .delivered_screen()
                    .expect("flushed tracker has a screen"),
            )?;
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
                emit(
                    event,
                    &|| tracker.snapshot(),
                    tracker
                        .delivered_screen()
                        .expect("flushed tracker has a screen"),
                )?;
            }
        }
    }
    capture
}
