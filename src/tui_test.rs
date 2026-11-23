//! Live ANSI frames from an owned tui-test session's automatically flushed cast.

use crate::screen::Screen;
use serde_json::Value;
use std::{
    fs::{self, File},
    io::Read,
    os::unix::fs::DirBuilderExt,
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

static NEXT_SESSION: AtomicU64 = AtomicU64::new(0);

/// Input authority for exactly one owned capture. Only its source can create it.
#[derive(Clone)]
pub(crate) struct InputHandle {
    binary: PathBuf,
    session: String,
    enabled: Arc<Mutex<bool>>,
}

impl InputHandle {
    /// Prevent future input, waiting for any input already being dispatched.
    pub(crate) fn disable(&self) {
        *self
            .enabled
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = false;
    }

    /// Dispatch exactly one operation, once. Success acknowledges dispatch; the
    /// subsequent vision stream reports its visible effect. Click is (row, col).
    pub(crate) fn dispatch(
        &self,
        key: Option<&str>,
        text: Option<&str>,
        click: Option<(usize, usize)>,
    ) -> Result<(), String> {
        if usize::from(key.is_some()) + usize::from(text.is_some()) + usize::from(click.is_some())
            != 1
        {
            return Err("supply exactly one of key, text, or click".into());
        }
        let args = if let Some(key) = key {
            validate_key(key)?;
            vec!["key".into(), "press".into(), "--".into(), key.into()]
        } else if let Some(text) = text {
            if text.is_empty() || text.contains('\0') {
                return Err("text must be nonempty and contain no NUL bytes".into());
            }
            vec!["type".into(), "--".into(), text.into()]
        } else {
            let (row, col) = click.unwrap();
            vec![
                "mouse".into(),
                "click".into(),
                col.to_string(),
                row.to_string(),
            ]
        };
        let enabled = self
            .enabled
            .lock()
            .map_err(|_| "input session lock failed")?;
        if !*enabled {
            return Err("capture session is no longer accepting input".into());
        }
        if let Some((row, col)) = click {
            let size = command(
                &self.binary,
                &self.session,
                &["get".into(), "size".into()],
                None,
            )?;
            let size = size.get("value").unwrap_or(&size);
            let cols = size
                .get("cols")
                .and_then(Value::as_u64)
                .ok_or("tui-test did not report viewport width")?;
            let rows = size
                .get("rows")
                .and_then(Value::as_u64)
                .ok_or("tui-test did not report viewport height")?;
            if row as u64 >= rows || col as u64 >= cols {
                return Err(format!(
                    "click row {row}, col {col} is outside the {cols}x{rows} viewport"
                ));
            }
        }
        command(&self.binary, &self.session, &args, None).map(|_| ())
    }
}

fn validate_key(token: &str) -> Result<(), String> {
    let parts: Vec<_> = token.split('+').collect();
    let (key, modifiers) = parts.split_last().ok_or("key must not be empty")?;
    let lower = key.to_ascii_lowercase();
    let named = matches!(
        lower.as_str(),
        "up" | "down"
            | "left"
            | "right"
            | "home"
            | "end"
            | "pageup"
            | "pagedown"
            | "insert"
            | "delete"
            | "backspace"
            | "tab"
            | "enter"
            | "return"
            | "space"
            | "escape"
            | "esc"
    ) || lower
        .strip_prefix('f')
        .and_then(|n| n.parse::<u8>().ok())
        .is_some_and(|n| (1..=12).contains(&n) && lower == format!("f{n}"));
    if !named && !(key.chars().count() == 1 && key.chars().all(|c| !c.is_control())) {
        return Err(format!(
            "unknown key {key:?}; use a named key or one character, or send literal text"
        ));
    }
    for modifier in modifiers {
        if !matches!(
            modifier.to_ascii_lowercase().as_str(),
            "ctrl"
                | "control"
                | "alt"
                | "option"
                | "shift"
                | "super"
                | "command"
                | "cmd"
                | "win"
                | "windows"
                | "hyper"
                | "meta"
        ) {
            return Err(format!("unknown key modifier {modifier:?}"));
        }
    }
    Ok(())
}

struct Session {
    binary: PathBuf,
    name: String,
    directory: PathBuf,
    active: bool,
    input_enabled: Arc<Mutex<bool>>,
}

impl Session {
    fn new() -> Result<Self, String> {
        let binary = if let Some(path) = std::env::var_os("TUI_TEST_BIN") {
            PathBuf::from(path)
        } else {
            std::env::var_os("PATH")
                .and_then(|path| {
                    std::env::split_paths(&path)
                        .map(|dir| dir.join("tui-test"))
                        .find(|path| path.is_file())
                })
                .or_else(|| {
                    std::env::var_os("HOME")
                        .map(|home| PathBuf::from(home).join(".local/bin/tui-test"))
                        .filter(|path| path.is_file())
                })
                .ok_or("tui-test is required: install it or set TUI_TEST_BIN")?
        };
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| error.to_string())?
            .as_nanos();
        let name = format!(
            "tuisee-{}-{unique}-{}",
            std::process::id(),
            NEXT_SESSION.fetch_add(1, Ordering::Relaxed)
        );
        let directory = std::env::temp_dir().join(&name);
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&directory)
            .map_err(|error| format!("create tui-test directory: {error}"))?;
        Ok(Self {
            binary,
            name,
            directory,
            active: false,
            input_enabled: Arc::new(Mutex::new(false)),
        })
    }

    fn command(&self, args: &[String], cancelled: Option<&AtomicBool>) -> Result<Value, String> {
        command(&self.binary, &self.name, args, cancelled)
    }

    fn input_handle(&self) -> InputHandle {
        InputHandle {
            binary: self.binary.clone(),
            session: self.name.clone(),
            enabled: self.input_enabled.clone(),
        }
    }

    fn close(&mut self) -> Result<(), String> {
        if self.active {
            self.input_handle().disable();
            self.command(&["close".into()], None)?;
            self.active = false;
            // tui-test leaves these pointers/locks after closing. This globally unique
            // session name belongs only to this capture; do not enumerate other sessions.
            if let Some(home) = std::env::var_os("HOME") {
                let runtime = PathBuf::from(home).join(".tui-test");
                for suffix in ["recording", "pid.lock"] {
                    let path = runtime.join(format!("{}.{suffix}", self.name));
                    match fs::remove_file(path) {
                        Ok(()) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(error) => {
                            return Err(format!("remove tui-test session metadata: {error}"));
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.close();
        let _ = fs::remove_dir_all(&self.directory);
    }
}

fn command(
    binary: &std::path::Path,
    session: &str,
    args: &[String],
    cancelled: Option<&AtomicBool>,
) -> Result<Value, String> {
    let mut child = Command::new(binary)
        .args(["--session", session, "--json"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("start {}: {error}", binary.display()))?;
    // Drain both pipes while waiting; even large state responses cannot block the child.
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let out = thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).map(|_| bytes)
    });
    let err = thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr.read_to_end(&mut bytes).map(|_| bytes)
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => {}
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(error.to_string());
            }
        }
        if cancelled.is_some_and(|flag| flag.load(Ordering::Relaxed))
            || started.elapsed() > Duration::from_secs(5)
        {
            let _ = child.kill();
            let _ = child.wait();
            break Err("tui-test command cancelled or timed out".to_string());
        }
        thread::sleep(Duration::from_millis(5));
    };
    let stdout = out
        .join()
        .map_err(|_| "tui-test stdout reader failed")?
        .map_err(|error| error.to_string())?;
    let stderr = err
        .join()
        .map_err(|_| "tui-test stderr reader failed")?
        .map_err(|error| error.to_string())?;
    let status = status?;
    if !status.success() {
        return Err(format!(
            "tui-test {} failed: {}{}",
            args.first().map(String::as_str).unwrap_or(""),
            String::from_utf8_lossy(&stdout),
            String::from_utf8_lossy(&stderr)
        ));
    }
    let response: Value = serde_json::from_slice(&stdout)
        .map_err(|error| format!("invalid tui-test response: {error}"))?;
    if response.get("ok").and_then(Value::as_bool) == Some(false) {
        return Err(format!("tui-test failed: {response}"));
    }
    Ok(response.get("data").cloned().unwrap_or(response))
}

#[derive(Clone, Copy, Default)]
enum AnsiState {
    #[default]
    Text,
    Escape,
    Designate(usize),
    Intermediate,
    Csi,
    String {
        osc: bool,
        escape: bool,
    },
}

/// vt100 ignores DEC character sets and REP. Normalize their printable glyphs
/// before parsing, without rewriting parameters or strings such as OSC titles.
#[derive(Default)]
struct DecGraphics {
    sets: [bool; 4],
    active: usize,
    single: Option<usize>,
    saved: ([bool; 4], usize),
    state: AnsiState,
    previous: Option<char>,
    utf8: Vec<u8>,
    repeat_count: Option<u16>,
}

impl DecGraphics {
    fn translate(&mut self, input: &[u8]) -> Vec<u8> {
        let mut output = Vec::with_capacity(input.len());
        for &byte in input {
            let mut glyph = None;
            let mut repeat = 0;
            match self.state {
                AnsiState::Text => match byte {
                    0x1b => self.state = AnsiState::Escape,
                    0x0e => self.active = 1,
                    0x0f => self.active = 0,
                    0x20..=0xff if byte != 0x7f => {
                        let set = self.single.take().unwrap_or(self.active);
                        if self.sets[set] {
                            glyph = dec_glyph(byte);
                        }
                        if let Some(character) =
                            glyph.or_else(|| byte.is_ascii().then_some(char::from(byte)))
                        {
                            self.previous = Some(character);
                            self.utf8.clear();
                        } else {
                            if byte >= 0xc0 {
                                self.utf8.clear();
                            }
                            self.utf8.push(byte);
                            match std::str::from_utf8(&self.utf8) {
                                Ok(text) => {
                                    self.previous = text.chars().last();
                                    self.utf8.clear();
                                }
                                Err(error)
                                    if error.error_len().is_some() || self.utf8.len() >= 4 =>
                                {
                                    self.utf8.clear()
                                }
                                Err(_) => {}
                            }
                        }
                    }
                    _ => {}
                },
                AnsiState::Escape => {
                    self.state = AnsiState::Text;
                    match byte {
                        0x1b => self.state = AnsiState::Escape,
                        b'[' => {
                            self.state = AnsiState::Csi;
                            self.repeat_count = Some(0);
                        }
                        b']' => {
                            self.state = AnsiState::String {
                                osc: true,
                                escape: false,
                            }
                        }
                        b'P' | b'X' | b'^' | b'_' => {
                            self.state = AnsiState::String {
                                osc: false,
                                escape: false,
                            }
                        }
                        b'(' => self.state = AnsiState::Designate(0),
                        b')' => self.state = AnsiState::Designate(1),
                        b'*' => self.state = AnsiState::Designate(2),
                        b'+' => self.state = AnsiState::Designate(3),
                        b'N' => self.single = Some(2),
                        b'O' => self.single = Some(3),
                        b'n' => self.active = 2,
                        b'o' => self.active = 3,
                        b'7' => self.saved = (self.sets, self.active),
                        b'8' => (self.sets, self.active) = self.saved,
                        b'c' => *self = Self::default(),
                        0x20..=0x2f => self.state = AnsiState::Intermediate,
                        _ => {}
                    }
                }
                AnsiState::Designate(set) => {
                    if byte == 0x1b {
                        self.state = AnsiState::Escape;
                    } else if (0x30..=0x7e).contains(&byte) {
                        self.sets[set] = byte == b'0';
                        self.state = AnsiState::Text;
                    }
                }
                AnsiState::Intermediate => {
                    if byte == 0x1b {
                        self.state = AnsiState::Escape;
                    } else if (0x30..=0x7e).contains(&byte) || byte == 0x18 || byte == 0x1a {
                        self.state = AnsiState::Text;
                    }
                }
                AnsiState::Csi => {
                    if byte == 0x1b {
                        self.state = AnsiState::Escape;
                    } else if (0x40..=0x7e).contains(&byte) || byte == 0x18 || byte == 0x1a {
                        if byte == b'b' {
                            repeat = self.repeat_count.map(|count| count.max(1)).unwrap_or(0);
                        }
                        self.state = AnsiState::Text;
                    } else if byte.is_ascii_digit() {
                        self.repeat_count = self.repeat_count.map(|count| {
                            count
                                .saturating_mul(10)
                                .saturating_add(u16::from(byte - b'0'))
                        });
                    } else if byte >= 0x20 {
                        self.repeat_count = None;
                    }
                }
                AnsiState::String { osc, escape } => {
                    self.state = if (osc && byte == 7)
                        || (escape && byte == b'\\')
                        || byte == 0x18
                        || byte == 0x1a
                    {
                        AnsiState::Text
                    } else {
                        AnsiState::String {
                            osc,
                            escape: byte == 0x1b,
                        }
                    };
                }
            }
            if let Some(glyph) = glyph {
                output.extend_from_slice(glyph.encode_utf8(&mut [0; 4]).as_bytes());
            } else {
                output.push(byte);
            }
            // Leave REP itself in the stream (vt100 ignores it), then provide its
            // repeated character. The count is bounded like terminal parameters.
            if let Some(character) = self.previous {
                for _ in 0..repeat {
                    output.extend_from_slice(character.encode_utf8(&mut [0; 4]).as_bytes());
                }
            }
        }
        output
    }
}

fn dec_glyph(byte: u8) -> Option<char> {
    // DEC Special Graphics, positions 0x5f through 0x7e (VT100 table).
    const GLYPHS: [char; 32] = [
        ' ', '◆', '▒', '␉', '␌', '␍', '␊', '°', '±', '␤', '␋', '┘', '┐', '┌', '└', '┼', '⎺', '⎻',
        '─', '⎼', '⎽', '├', '┤', '┴', '┬', '│', '≤', '≥', 'π', '≠', '£', '·',
    ];
    byte.checked_sub(0x5f)
        .and_then(|index| GLYPHS.get(usize::from(index)))
        .copied()
}

struct Cast {
    parser: vt100::Parser,
    graphics: DecGraphics,
    pending: Vec<u8>,
    header: bool,
    emitted: bool,
    last_ms: u64,
}

impl Cast {
    fn new(cols: u16, rows: u16) -> Self {
        Self {
            parser: vt100::Parser::new(rows, cols, 0),
            graphics: DecGraphics::default(),
            pending: Vec::new(),
            header: false,
            emitted: false,
            last_ms: 0,
        }
    }

    fn line(
        &mut self,
        bytes: &[u8],
        callback: &mut impl FnMut(Option<Screen>, u64) -> Result<(), String>,
    ) -> Result<(), String> {
        let value: Value = serde_json::from_slice(bytes)
            .map_err(|error| format!("invalid tui-test cast: {error}"))?;
        if !self.header {
            if value.get("version").and_then(Value::as_u64) != Some(2) {
                return Err("tui-test recording must be asciicast version 2".into());
            }
            let cols = dimension(&value, "width")?;
            let rows = dimension(&value, "height")?;
            validate_size(cols, rows)?;
            self.parser.screen_mut().set_size(rows, cols);
            self.header = true;
            return Ok(());
        }
        let event = value
            .as_array()
            .filter(|event| event.len() >= 3)
            .ok_or("invalid cast event")?;
        let seconds = event[0]
            .as_f64()
            .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
            .ok_or("invalid cast timestamp")?;
        let kind = event[1].as_str().ok_or("invalid cast event type")?;
        let data = event[2].as_str().ok_or("invalid cast event data")?;
        match kind {
            "o" => self
                .parser
                .process(&self.graphics.translate(data.as_bytes())),
            "r" => {
                let (cols, rows) = data.split_once('x').ok_or("invalid cast resize")?;
                let cols = cols
                    .parse::<u16>()
                    .ok()
                    .filter(|size| *size > 0)
                    .ok_or("invalid cast width")?;
                let rows = rows
                    .parse::<u16>()
                    .ok()
                    .filter(|size| *size > 0)
                    .ok_or("invalid cast height")?;
                validate_size(cols, rows)?;
                self.parser.screen_mut().set_size(rows, cols);
            }
            _ => return Ok(()),
        }
        // Preserve recording time even when delivery is delayed. Idle ticks have a
        // separate wall clock and must not distort motion between output events.
        self.last_ms = self.last_ms.max((seconds * 1000.0) as u64);
        self.emitted = true;
        callback(Some(Screen::from_vt(self.parser.screen())), self.last_ms)
    }

    fn drain(
        &mut self,
        file: &mut File,
        final_read: bool,
        cancelled: &AtomicBool,
        callback: &mut impl FnMut(Option<Screen>, u64) -> Result<(), String>,
    ) -> Result<(), String> {
        loop {
            if cancelled.load(Ordering::Relaxed) {
                return Ok(());
            }
            let mut buffer = [0; 65536];
            let count = file
                .read(&mut buffer)
                .map_err(|error| format!("read tui-test recording: {error}"))?;
            self.pending.extend_from_slice(&buffer[..count]);
            let complete = self
                .pending
                .iter()
                .rposition(|byte| *byte == b'\n')
                .map(|index| index + 1)
                .unwrap_or(0);
            let bytes: Vec<_> = self.pending.drain(..complete).collect();
            for line in bytes
                .split(|byte| *byte == b'\n')
                .filter(|line| !line.is_empty())
            {
                if cancelled.load(Ordering::Relaxed) {
                    return Ok(());
                }
                self.line(line, callback)?;
            }
            if self.pending.len() > 8 * 1024 * 1024 {
                return Err("tui-test cast record exceeds 8 MiB".into());
            }
            if !final_read || count == 0 {
                break;
            }
        }
        if final_read && !self.pending.is_empty() {
            let bytes = std::mem::take(&mut self.pending);
            self.line(&bytes, callback)?;
        }
        Ok(())
    }

    fn tick(
        &mut self,
        elapsed: Duration,
        callback: &mut impl FnMut(Option<Screen>, u64) -> Result<(), String>,
    ) -> Result<(), String> {
        // Let a startup drawing become the initial frame; silent children still get a viewport.
        let frame = if !self.emitted && elapsed >= Duration::from_millis(100) {
            self.emitted = true;
            Some(Screen::from_vt(self.parser.screen()))
        } else {
            None
        };
        callback(frame, elapsed.as_millis() as u64)
    }
}

fn dimension(value: &Value, key: &str) -> Result<u16, String> {
    value
        .get(key)
        .and_then(Value::as_u64)
        .and_then(|size| u16::try_from(size).ok())
        .filter(|size| *size > 0)
        .ok_or_else(|| format!("invalid cast {key}"))
}

fn validate_size(cols: u16, rows: u16) -> Result<(), String> {
    if cols == 0 || rows == 0 || u32::from(cols) * u32::from(rows) > 40_000 {
        Err("terminal dimensions must be nonzero and contain at most 40,000 cells".into())
    } else {
        Ok(())
    }
}

/// Run an argv in an owned terminal and stream its output, including idle clock ticks.
/// The automatic recorder is installed before the child starts, so startup output is retained.
pub(crate) fn run_with_input(
    program: &[String],
    cols: u16,
    rows: u16,
    cancelled: &AtomicBool,
    on_ready: impl FnOnce(InputHandle) -> Result<(), String>,
    mut on_tick: impl FnMut(Option<Screen>, u64) -> Result<(), String>,
) -> Result<(), String> {
    if program.is_empty() {
        return Err("tui-test needs a program".into());
    }
    validate_size(cols, rows)?;
    if cancelled.load(Ordering::Relaxed) {
        return Ok(());
    }
    let mut session = Session::new()?;
    let config = session.directory.join("config.toml");
    fs::write(
        &config,
        "[recording]\ndirectory = \"casts\"\n[trace]\nmode = \"on\"\ndirectory = \"traces\"\n",
    )
    .map_err(|error| format!("write tui-test config: {error}"))?;
    let mut args = vec![
        "run".into(),
        "--config".into(),
        config.to_string_lossy().into_owned(),
        "--cols".into(),
        cols.to_string(),
        "--rows".into(),
        rows.to_string(),
        "--".into(),
    ];
    args.extend_from_slice(program);
    session.active = true;
    let started = Instant::now();
    let result = (|| {
        let response = session.command(&args, Some(cancelled))?;
        let path = response
            .get("recording")
            .and_then(Value::as_str)
            .ok_or("tui-test did not return a live recording path")?;
        let mut file =
            File::open(path).map_err(|error| format!("open tui-test recording: {error}"))?;
        if cancelled.load(Ordering::Relaxed) {
            return Ok(());
        }
        *session
            .input_enabled
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = true;
        on_ready(session.input_handle())?;
        let mut cast = Cast::new(cols, rows);
        let mut next_state = Instant::now();
        loop {
            cast.drain(&mut file, false, cancelled, &mut on_tick)?;
            if cancelled.load(Ordering::Relaxed) {
                return Ok(());
            }
            if Instant::now() >= next_state {
                let state = session.command(&["state".into()], Some(cancelled))?;
                next_state = Instant::now() + Duration::from_millis(100);
                if !state.get("exited").unwrap_or(&Value::Null).is_null()
                    || !state.get("exit_signal").unwrap_or(&Value::Null).is_null()
                {
                    session.close()?;
                    cast.drain(&mut file, true, cancelled, &mut on_tick)?;
                    if !cast.emitted {
                        cast.emitted = true;
                        on_tick(Some(Screen::from_vt(cast.parser.screen())), cast.last_ms)?;
                    }
                    cast.tick(started.elapsed(), &mut on_tick)?;
                    if let Some(code) = state
                        .get("exited")
                        .and_then(Value::as_i64)
                        .filter(|code| *code != 0)
                    {
                        return Err(format!("tui-test child exited with status {code}"));
                    }
                    if let Some(signal) =
                        state.get("exit_signal").filter(|signal| !signal.is_null())
                    {
                        return Err(format!("tui-test child exited from signal {signal}"));
                    }
                    return Ok(());
                }
            }
            cast.tick(started.elapsed(), &mut on_tick)?;
            thread::sleep(Duration::from_millis(25));
        }
    })();
    let cleanup = session.close();
    if cancelled.load(Ordering::Relaxed) {
        cleanup
    } else {
        result.and(cleanup)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_validates_named_keys_and_revokes_all_clones() {
        for key in ["Up", "Ctrl+C", "Shift+Tab", "F12", "a", "Alt+界"] {
            validate_key(key).unwrap();
        }
        for key in [
            "",
            "UnknownNamedKey",
            "F01",
            "F13",
            "Bogus+Up",
            "Ctrl+",
            "\n",
        ] {
            assert!(validate_key(key).is_err(), "accepted {key:?}");
        }
        let input = InputHandle {
            binary: "not-an-executable".into(),
            session: "test".into(),
            enabled: Arc::new(Mutex::new(true)),
        };
        let clone = input.clone();
        assert!(input.dispatch(None, None, None).is_err());
        assert!(input.dispatch(Some("Enter"), Some("text"), None).is_err());
        assert!(input.dispatch(None, Some(""), None).is_err());
        input.disable();
        assert!(
            clone
                .dispatch(Some("Enter"), None, None)
                .unwrap_err()
                .contains("no longer accepting")
        );
    }

    #[test]
    #[ignore = "requires installed tui-test and python3; owns and closes its session"]
    fn live_input_delivers_literal_text_key_and_zero_based_mouse() {
        use std::cell::RefCell;
        let cancelled = AtomicBool::new(false);
        let handle = RefCell::new(None::<InputHandle>);
        let mut sent = false;
        let mut observed = String::new();
        let script = r#"import os,tty
tty.setraw(0)
os.write(1,b'\x1b[?1000h\x1b[?1006hREADY\r\n')
data=b''
while True:
 data+=os.read(0,1024)
 if b'literal;$(x)' in data and b'\r' in data and b'\x1b[<0;5;3M' in data and b'\x1b[<0;5;3m' in data:
  os.write(1,b'TEXT_OK KEY_OK MOUSE_OK\r\n')
  break
"#;
        run_with_input(
            &["python3".into(), "-u".into(), "-c".into(), script.into()],
            60,
            10,
            &cancelled,
            |input| {
                *handle.borrow_mut() = Some(input);
                Ok(())
            },
            |screen, ms| {
                if ms > 3000 {
                    cancelled.store(true, Ordering::Relaxed);
                }
                if let Some(screen) = screen {
                    observed = (0..screen.rows)
                        .map(|row| screen.text(row, 0, screen.cols - 1))
                        .collect::<Vec<_>>()
                        .join("\n");
                    if !sent && observed.contains("READY") {
                        let input = handle.borrow();
                        let input = input.as_ref().unwrap();
                        assert!(input.dispatch(Some("UnknownNamedKey"), None, None).is_err());
                        assert!(input.dispatch(None, None, Some((10, 0))).is_err());
                        input.dispatch(None, Some("literal;$(x)"), None)?;
                        input.dispatch(Some("Enter"), None, None)?;
                        input.dispatch(None, None, Some((2, 4)))?;
                        sent = true;
                    }
                }
                Ok(())
            },
        )
        .unwrap();
        assert!(observed.contains("TEXT_OK KEY_OK MOUSE_OK"), "{observed}");
        assert!(
            handle
                .borrow()
                .as_ref()
                .unwrap()
                .dispatch(Some("Enter"), None, None)
                .is_err()
        );
    }

    #[test]
    fn cast_preserves_split_ansi_and_resize() {
        let mut cast = Cast::new(10, 3);
        let mut frames = Vec::new();
        let mut callback = |screen: Option<Screen>, ms| {
            frames.push((screen.unwrap(), ms));
            Ok(())
        };
        for line in [
            r#"{"version":2,"width":10,"height":3}"#,
            r#"[0.001,"o","\u001b[31"]"#,
            r#"[0.020,"o","mA\u001b[2;3H界\u001b[?25l"]"#,
            r#"[0.030,"r","12x4"]"#,
        ] {
            cast.line(line.as_bytes(), &mut callback).unwrap();
        }
        let (screen, ms) = &frames[1];
        assert_eq!(*ms, 20);
        assert_eq!(screen.at(0, 0).ch, "A");
        assert_eq!(screen.at(0, 0).fg, crate::screen::palette(1));
        assert_eq!(screen.at(1, 2).width, 2);
        assert_eq!(screen.at(1, 3).width, 0);
        assert_eq!(screen.cursor, None);
        assert_eq!((frames[2].0.cols, frames[2].0.rows), (12, 4));
    }

    #[test]
    fn silent_source_gets_frame_after_grace_period() {
        let mut cast = Cast::new(10, 3);
        let mut frames = Vec::new();
        let mut callback = |screen: Option<Screen>, ms| {
            frames.push((screen.is_some(), ms));
            Ok(())
        };
        cast.tick(Duration::from_millis(25), &mut callback).unwrap();
        cast.tick(Duration::from_millis(100), &mut callback)
            .unwrap();
        cast.tick(Duration::from_millis(125), &mut callback)
            .unwrap();
        assert_eq!(frames, vec![(false, 25), (true, 100), (false, 125)]);
    }

    #[test]
    fn idle_delivery_time_does_not_change_recorded_frame_time() {
        let mut cast = Cast::new(10, 3);
        let mut frames = Vec::new();
        let mut callback = |screen: Option<Screen>, ms| {
            frames.push((screen.is_some(), ms));
            Ok(())
        };
        cast.line(br#"{"version":2,"width":10,"height":3}"#, &mut callback)
            .unwrap();
        cast.line(br#"[0.01,"o","A"]"#, &mut callback).unwrap();
        cast.tick(Duration::from_millis(200), &mut callback)
            .unwrap();
        cast.line(br#"[0.02,"o","B"]"#, &mut callback).unwrap();
        assert_eq!(frames, vec![(true, 10), (false, 200), (true, 20)]);
    }

    #[test]
    fn oversized_cast_dimensions_are_rejected() {
        let mut cast = Cast::new(10, 3);
        let mut callback = |_: Option<Screen>, _| Ok(());
        assert!(
            cast.line(
                br#"{"version":2,"width":65535,"height":65535}"#,
                &mut callback
            )
            .is_err()
        );
        cast.line(br#"{"version":2,"width":10,"height":3}"#, &mut callback)
            .unwrap();
        assert!(
            cast.line(br#"[0.02,"r","300x300"]"#, &mut callback)
                .is_err()
        );
    }

    #[test]
    fn dec_graphics_replays_fragmented_ncurses_borders() {
        let mut cast = Cast::new(20, 3);
        let mut last = None;
        let mut callback = |screen, _| {
            last = screen;
            Ok(())
        };
        cast.line(br#"{"version":2,"width":20,"height":3}"#, &mut callback)
            .unwrap();
        // Every escape and charset designation is split across recording events.
        for byte in b"\x1b(0lqqk\x1b(B plain\r\n\x1b)0\x0ex  x\x0f ascii" {
            let event = serde_json::json!([0.01, "o", char::from(*byte).to_string()]);
            cast.line(event.to_string().as_bytes(), &mut callback)
                .unwrap();
        }
        let screen = last.unwrap();
        assert!(screen.text(0, 0, 19).starts_with("┌──┐ plain"));
        assert!(screen.text(1, 0, 19).starts_with("│  │ ascii"));
    }

    #[test]
    fn dec_graphics_leaves_escape_parameters_and_strings_intact() {
        let mut graphics = DecGraphics::default();
        let input = b"\x1b(0\x1b[0q\x1b]0;lqk\x07\x1bPqxl\x1b\\lqk";
        let expected = "\x1b(0\x1b[0q\x1b]0;lqk\x07\x1bPqxl\x1b\\┌─┐";
        let actual: Vec<u8> = input
            .iter()
            .flat_map(|byte| graphics.translate(&[*byte]))
            .collect();
        assert_eq!(String::from_utf8(actual).unwrap(), expected);
    }

    #[test]
    fn dec_graphics_restores_saved_charset_and_resets() {
        let mut graphics = DecGraphics::default();
        let input = b"\x1b(0\x1b7\x1b(Bl\x1b8l\x1bcq";
        assert_eq!(
            String::from_utf8(graphics.translate(input)).unwrap(),
            "\x1b(0\x1b7\x1b(Bl\x1b8┌\x1bcq"
        );
    }

    #[test]
    fn repeat_expands_ncurses_edges_across_fragments() {
        let mut graphics = DecGraphics::default();
        let mut parser = vt100::Parser::new(3, 30, 0);
        for byte in b"\x1b(0lq\x1b[14bk\x1b(B\r\nA\x1b[bB\x1b[0b" {
            parser.process(&graphics.translate(&[*byte]));
        }
        let screen = Screen::from_vt(parser.screen());
        assert!(screen.text(0, 0, 29).starts_with("┌───────────────┐"));
        assert!(screen.text(1, 0, 29).starts_with("AABB"));
    }

    #[test]
    fn repeat_tracks_unicode_and_ignores_private_csi() {
        let mut graphics = DecGraphics::default();
        let mut parser = vt100::Parser::new(2, 30, 0);
        for byte in "界\x1b[2b\x1b[?3b".as_bytes() {
            parser.process(&graphics.translate(&[*byte]));
        }
        let screen = Screen::from_vt(parser.screen());
        assert_eq!(screen.text(0, 0, 5), "界界界");
        assert_eq!(screen.at(0, 6).ch, "");
    }

    #[test]
    fn repeat_count_is_bounded_for_malformed_large_parameters() {
        let mut graphics = DecGraphics::default();
        let input = b"A\x1b[999999999999999999999999999999b";
        let output = graphics.translate(input);
        assert_eq!(output.len(), input.len() + usize::from(u16::MAX));
    }
}
