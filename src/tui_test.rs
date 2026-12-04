//! Live terminal frames and input from owned or explicitly attached tui-test sessions.

use crate::screen::Screen;
use serde_json::Value;
use std::{
    fs::{self, File},
    io::{Read, Seek},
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

/// Input authority for exactly one capture. Only its source can create it.
#[derive(Clone)]
enum InputTransport {
    InProcess(Arc<tui_test::Engine>),
    External {
        binary: PathBuf,
        identity: (u64, Option<u64>),
    },
    Custom(
        Arc<
            dyn Fn(Option<&str>, Option<&str>, Option<(usize, usize)>) -> Result<(), String>
                + Send
                + Sync,
        >,
    ),
}

/// Input authority for exactly one capture. Only its source can create it.
#[derive(Clone)]
pub(crate) struct InputHandle {
    transport: InputTransport,
    session: String,
    enabled: Arc<Mutex<bool>>,
}

impl InputHandle {
    pub(crate) fn from_custom(
        session: String,
        dispatch_fn: Arc<
            dyn Fn(Option<&str>, Option<&str>, Option<(usize, usize)>) -> Result<(), String>
                + Send
                + Sync,
        >,
    ) -> Self {
        Self {
            transport: InputTransport::Custom(dispatch_fn),
            session,
            enabled: Arc::new(Mutex::new(true)),
        }
    }

    pub(crate) fn session_name(&self) -> &str {
        &self.session
    }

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
        if let Some(key) = key {
            validate_key(key)?;
        } else if let Some(text) = text {
            if text.is_empty() || text.contains('\0') {
                return Err("text must be nonempty and contain no NUL bytes".into());
            }
        }
        let enabled = self
            .enabled
            .lock()
            .map_err(|_| "input session lock failed")?;
        if !*enabled {
            return Err("capture session is no longer accepting input".into());
        }
        match &self.transport {
            InputTransport::InProcess(engine) => {
                use tui_test::{
                    KeyAction, MouseAction, MouseOptions, Operation, OperationResult,
                };
                if let Some((row, col)) = click {
                    let size = match engine
                        .execute(Operation::GetSize)
                        .map_err(|error| format!("tui-test get size failed: {}", error.message))?
                    {
                        OperationResult::Size(size) => size,
                        _ => return Err("tui-test did not report viewport size".into()),
                    };
                    if row >= usize::from(size.rows) || col >= usize::from(size.cols) {
                        return Err(format!(
                            "click row {row}, col {col} is outside the {}x{} viewport",
                            size.cols, size.rows
                        ));
                    }
                    engine
                        .execute(Operation::Mouse {
                            action: MouseAction::Click {
                                x: Some(col as u16),
                                y: Some(row as u16),
                                on_text: None,
                                options: MouseOptions::default(),
                                clicks: 1,
                            },
                        })
                        .map_err(|error| format!("tui-test mouse click failed: {}", error.message))?;
                } else if let Some(key) = key {
                    engine
                        .execute(Operation::Key {
                            keys: vec![key.into()],
                            action: KeyAction::Press,
                        })
                        .map_err(|error| format!("tui-test key press failed: {}", error.message))?;
                } else if let Some(text) = text {
                    engine
                        .execute(Operation::Write { data: text.into() })
                        .map_err(|error| format!("tui-test write failed: {}", error.message))?;
                }
                Ok(())
            }
            InputTransport::External { binary, identity } => {
                if native_identity(binary, &self.session, None)? != *identity {
                    return Err(
                        "attached session was replaced; attach the new session explicitly".into(),
                    );
                }
                let args = if let Some(key) = key {
                    vec!["key".into(), "press".into(), "--".into(), key.into()]
                } else if let Some(text) = text {
                    vec!["type".into(), "--".into(), text.into()]
                } else {
                    let (row, col) = click.unwrap();
                    let size = command(
                        binary,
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
                    vec![
                        "mouse".into(),
                        "click".into(),
                        col.to_string(),
                        row.to_string(),
                    ]
                };
                command(binary, &self.session, &args, None).map(|_| ())
            }
            InputTransport::Custom(dispatch_fn) => dispatch_fn(key, text, click),
        }
    }
}

pub(crate) fn validate_key(token: &str) -> Result<(), String> {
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

fn find_binary() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("TUI_TEST_BIN") {
        return Ok(PathBuf::from(path));
    }
    if let Some(sibling) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("tui-test")))
        .filter(|path| path.is_file())
    {
        return Ok(sibling);
    }
    if let Some(manifest_dir) = option_env!("CARGO_MANIFEST_DIR") {
        for profile in ["release", "debug"] {
            let vendored = PathBuf::from(manifest_dir)
                .join("vendor/tui-test/target")
                .join(profile)
                .join("tui-test");
            if vendored.is_file() {
                return Ok(vendored);
            }
        }
    }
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
        .ok_or_else(|| "tui-test is required: build vendor/tui-test, install it, or set TUI_TEST_BIN".to_string())
}

struct Session {
    engine: Arc<tui_test::Engine>,
    name: String,
    active: bool,
    input_enabled: Arc<Mutex<bool>>,
}

impl Session {
    fn new() -> Result<Self, String> {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| error.to_string())?
            .as_nanos();
        let name = format!(
            "tui-see-{}-{unique}-{}",
            std::process::id(),
            NEXT_SESSION.fetch_add(1, Ordering::Relaxed)
        );
        let engine = Arc::new(tui_test::Engine::new(
            name.clone(),
            Arc::new(tui_test::logger::Logger::disabled()),
            std::env::temp_dir().join(format!("{name}.cast")),
        ));
        Ok(Self {
            engine,
            name,
            active: false,
            input_enabled: Arc::new(Mutex::new(false)),
        })
    }

    fn input_handle(&self) -> InputHandle {
        InputHandle {
            transport: InputTransport::InProcess(self.engine.clone()),
            session: self.name.clone(),
            enabled: self.input_enabled.clone(),
        }
    }

    fn close(&mut self) -> Result<(), String> {
        if self.active {
            self.input_handle().disable();
            let result = self
                .engine
                .execute(tui_test::Operation::Close)
                .map(|_| ())
                .map_err(|error| format!("tui-test close failed: {}", error.message));
            self.active = false;
            return result;
        }
        Ok(())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.close();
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
pub(crate) struct DecGraphics {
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
    pub(crate) fn translate(&mut self, input: &[u8]) -> Vec<u8> {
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
    snapshot_only: bool,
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
            snapshot_only: false,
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
        if self.snapshot_only {
            callback(None, self.last_ms)
        } else {
            callback(Some(Screen::from_vt(self.parser.screen())), self.last_ms)
        }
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

    #[cfg(test)]
    fn tick(
        &mut self,
        elapsed: Duration,
        callback: &mut impl FnMut(Option<Screen>, u64) -> Result<(), String>,
    ) -> Result<(), String> {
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

/// Native discovery does not start a daemon or open a terminal.
pub(crate) fn list_sessions() -> Result<Value, String> {
    let Ok(binary) = find_binary() else {
        return Ok(serde_json::json!({ "sessions": [] }));
    };
    command(&binary, "default", &["sessions".into()], None)
}

fn native_identity(
    binary: &std::path::Path,
    name: &str,
    cancelled: Option<&AtomicBool>,
) -> Result<(u64, Option<u64>), String> {
    let status = command(binary, name, &["daemon".into(), "status".into()], cancelled)?;
    Ok((
        status["pid"]
            .as_u64()
            .ok_or("tui-test daemon did not report its identity")?,
        status["shell_pid"].as_u64(),
    ))
}

fn rgb(value: &Value) -> Option<crate::screen::Rgb> {
    let text = value.as_str()?.strip_prefix('#')?;
    if text.len() != 6 {
        return None;
    }
    let value = u32::from_str_radix(text, 16).ok()?;
    Some(crate::screen::Rgb(
        (value >> 16) as u8,
        (value >> 8) as u8,
        value as u8,
    ))
}

fn native_color(value: &Value, colors: &Value, foreground: bool) -> crate::screen::Rgb {
    // Default is a terminal attribute, not an explicit RGB fill. Normalize it
    // exactly like Screen::from_vt so theme colors do not become false chips.
    if value.as_str() == Some("default") {
        return if foreground { crate::screen::DEFAULT_FG } else { crate::screen::DEFAULT_BG };
    }
    if let Some(index) = value.as_u64().and_then(|n| u8::try_from(n).ok()) {
        return rgb(&colors["palette"][index.to_string()])
            .unwrap_or_else(|| crate::screen::palette(index));
    }
    rgb(value)
        .or_else(|| {
            rgb(&colors[if foreground {
                "foreground"
            } else {
                "background"
            }])
        })
        .unwrap_or(if foreground {
            crate::screen::DEFAULT_FG
        } else {
            crate::screen::DEFAULT_BG
        })
}

fn native_screen(state: &Value, cells: &Value) -> Result<Screen, String> {
    let cols = dimension(state, "cols")?;
    let rows = dimension(state, "rows")?;
    validate_size(cols, rows)?;
    let (cols, rows) = (usize::from(cols), usize::from(rows));
    let values = cells["cells"]
        .as_array()
        .ok_or("tui-test did not report cells")?;
    if values.len() != cols * rows {
        return Err("tui-test viewport changed during cell capture".into());
    }
    let mut output = vec![crate::screen::Cell::default(); cols * rows];
    let mut seen = vec![false; cols * rows];
    for value in values {
        let col = value["x"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .filter(|n| *n < cols)
            .ok_or("invalid native cell column")?;
        let row = value["y"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .filter(|n| *n < rows)
            .ok_or("invalid native cell row")?;
        let index = row * cols + col;
        if seen[index] {
            return Err("duplicate native terminal cell".into());
        }
        seen[index] = true;
        let mut fg = native_color(&value["fg"], &state["colors"], true);
        let mut bg = native_color(&value["bg"], &state["colors"], false);
        if value["inverse"] == true {
            std::mem::swap(&mut fg, &mut bg);
        }
        if value["invisible"] == true {
            fg = bg;
        }
        let ch = value["char"]
            .as_str()
            .ok_or("native cell has no text")?
            .to_string();
        output[index] = crate::screen::Cell {
            ch,
            width: 1,
            fg,
            bg,
            bold: value["bold"] == true,
            dim: value["dim"] == true,
            underline: value["underline"] == true,
        };
    }
    // Native cells encode wide continuations as empty text. Use the same width
    // parser as cast capture to distinguish them from ordinary blank cells.
    let mut widths = std::collections::HashMap::new();
    for row in 0..rows {
        for col in 0..cols {
            let index = row * cols + col;
            if output[index].width == 0 {
                continue;
            }
            let wide = *widths.entry(output[index].ch.clone()).or_insert_with(|| {
                let mut parser = vt100::Parser::new(1, 4, 0);
                parser.process(output[index].ch.as_bytes());
                parser
                    .screen()
                    .cell(0, 0)
                    .is_some_and(|cell| cell.is_wide())
            });
            if wide && col + 1 < cols && output[index + 1].ch.is_empty() {
                output[index].width = 2;
                output[index + 1].width = 0;
            }
        }
    }
    let cursor = if state["cursor"]["visible"] == false {
        None
    } else {
        state["cursor"]["y"]
            .as_u64()
            .zip(state["cursor"]["x"].as_u64())
            .filter(|(row, col)| *row < rows as u64 && *col < cols as u64)
            .map(|(row, col)| (row as usize, col as usize))
    };
    Ok(Screen {
        cols,
        rows,
        cells: output,
        cursor,
    })
}

fn snapshot(
    binary: &std::path::Path,
    name: &str,
    cancelled: &AtomicBool,
) -> Result<(Screen, bool), String> {
    // Resize can race the two native read commands. Retry a coherent viewport,
    // never an input operation, and keep malformed responses bounded.
    let mut last_error = String::new();
    for _ in 0..3 {
        let state = command(binary, name, &["state".into()], Some(cancelled))?;
        let cols = dimension(&state, "cols")?;
        let rows = dimension(&state, "rows")?;
        validate_size(cols, rows)?;
        let cells = match command(
            binary,
            name,
            &[
                "cells".into(),
                "0".into(),
                "0".into(),
                cols.to_string(),
                rows.to_string(),
            ],
            Some(cancelled),
        ) {
            Ok(cells) => cells,
            Err(error) => {
                last_error = error;
                continue;
            }
        };
        match native_screen(&state, &cells) {
            Ok(screen) => {
                return Ok((
                    screen,
                    !state["exited"].is_null() || !state["exit_signal"].is_null(),
                ));
            }
            Err(error) => last_error = error,
        }
    }
    Err(last_error)
}

struct RevokeInput(InputHandle);
impl Drop for RevokeInput {
    fn drop(&mut self) {
        self.0.disable();
    }
}

/// Observe and control an existing native terminal without owning its lifetime.
/// Returning, cancellation, callback failure and unwinding revoke input only.
pub(crate) fn attach_with_input(
    name: &str,
    cancelled: &AtomicBool,
    on_ready: impl FnOnce(InputHandle) -> Result<(), String>,
    mut on_tick: impl FnMut(Option<Screen>, u64) -> Result<(), String>,
) -> Result<(), String> {
    let binary = find_binary()?;
    let names = command(&binary, "default", &["sessions".into()], Some(cancelled))?;
    if !names["sessions"]
        .as_array()
        .is_some_and(|names| names.iter().any(|value| value.as_str() == Some(name)))
    {
        return Err(format!("unknown tui-test session {name:?}"));
    }
    let identity = native_identity(&binary, name, Some(cancelled))?;
    let (mut initial, mut ended) = snapshot(&binary, name, cancelled)?;
    let handle = InputHandle {
        transport: InputTransport::External {
            binary: binary.clone(),
            identity,
        },
        session: name.into(),
        enabled: Arc::new(Mutex::new(true)),
    };
    let _revoke = RevokeInput(handle.clone());
    if cancelled.load(Ordering::Relaxed) {
        return Ok(());
    }
    on_ready(handle)?;
    // An automatic recording, when present, begins at program startup. Replay
    // silently to its tail, then expose only the current baseline and new events.
    let recording = std::env::var_os("HOME")
        .filter(|_| std::path::Path::new(name).components().count() == 1)
        .and_then(|home| {
            fs::read_to_string(
                PathBuf::from(home)
                    .join(".tui-test")
                    .join(format!("{name}.recording")),
            )
            .ok()
        })
        .map(|path| path.trim().to_string())
        .filter(|path| !path.is_empty());
    let mut cast_file = recording
        .filter(|path| fs::metadata(path).is_ok_and(|meta| meta.is_file()))
        .and_then(|path| File::open(path).ok())
        .filter(|file| {
            file.metadata()
                .is_ok_and(|meta| meta.is_file() && meta.len() <= 64 * 1024 * 1024)
        });
    let mut cast = Cast::new(initial.cols as u16, initial.rows as u16);
    if let Some(file) = &mut cast_file {
        let end = file.metadata().map_err(|error| error.to_string())?.len();
        let warmup = Instant::now();
        cast.snapshot_only = true;
        let replay = (|| {
            while file.stream_position().map_err(|error| error.to_string())? < end {
                if cancelled.load(Ordering::Relaxed) {
                    return Ok(());
                }
                cast.drain(file, false, cancelled, &mut |_, _| {
                    if warmup.elapsed() > Duration::from_secs(1) {
                        Err("recording warm-up budget elapsed".into())
                    } else { Ok(()) }
                })?;
            }
            Ok::<_, String>(())
        })();
        cast.snapshot_only = false;
        if replay.is_err() || !cast.emitted {
            cast_file = None;
            if !cancelled.load(Ordering::Relaxed) {
                (initial, ended) = snapshot(&binary, name, cancelled)?;
            }
        }
    }
    if cancelled.load(Ordering::Relaxed) { return Ok(()); }
    if native_identity(&binary, name, Some(cancelled))? != identity {
        return Err("attached session was replaced".into());
    }
    let base_ms = cast.last_ms;
    let mut last = if cast_file.is_some() {
        Screen::from_vt(cast.parser.screen())
    } else {
        initial
    };
    on_tick(Some(last.clone()), 0)?;
    if ended {
        return Ok(());
    }
    let started = Instant::now();
    let mut next_identity = Instant::now();
    let result = (|| {
        loop {
            if cancelled.load(Ordering::Relaxed) {
                return Ok(());
            }
            if Instant::now() >= next_identity {
                if native_identity(&binary, name, Some(cancelled))? != identity {
                    return Err("attached session was replaced".into());
                }
                if let Some(file) = &mut cast_file {
                    let state = command(&binary, name, &["state".into()], Some(cancelled))?;
                    if !state["exited"].is_null() || !state["exit_signal"].is_null() {
                        cast.drain(file, true, cancelled, &mut |screen, at| {
                            on_tick(screen, at.saturating_sub(base_ms))
                        })?;
                        return Ok(());
                    }
                }
                next_identity = Instant::now() + Duration::from_millis(100);
            }
            if let Some(file) = &mut cast_file {
                cast.drain(file, false, cancelled, &mut |screen, at| {
                    on_tick(screen, at.saturating_sub(base_ms))
                })?;
            } else {
                let (current, ended) = snapshot(&binary, name, cancelled)?;
                if native_identity(&binary, name, Some(cancelled))? != identity {
                    return Err("attached session was replaced".into());
                }
                if current.cols != last.cols
                    || current.rows != last.rows
                    || current.cells != last.cells
                    || current.cursor != last.cursor
                {
                    on_tick(Some(current.clone()), started.elapsed().as_millis() as u64)?;
                    last = current;
                }
                if ended {
                    return Ok(());
                }
            }
            on_tick(None, started.elapsed().as_millis() as u64)?;
            thread::sleep(Duration::from_millis(25));
        }
    })();
    if cancelled.load(Ordering::Relaxed) {
        Ok(())
    } else {
        result
    }
}

fn snapshot_color(
    color: Option<tui_test::terminal::cell::Color>,
    colors: &tui_test::terminal::emu::ColorTable,
    default_palette: &[tui_test::profile::Rgb; 16],
    foreground: bool,
) -> crate::screen::Rgb {
    use tui_test::terminal::cell::Color;
    match color {
        None => {
            if foreground {
                crate::screen::DEFAULT_FG
            } else {
                crate::screen::DEFAULT_BG
            }
        }
        Some(Color::Named(named)) => {
            let idx = usize::from(named.index());
            let rgb = colors.palette[idx];
            if rgb != default_palette[idx] {
                crate::screen::Rgb(rgb.r, rgb.g, rgb.b)
            } else {
                crate::screen::palette(named.index())
            }
        }
        Some(Color::Idx(idx)) => crate::screen::palette(idx),
        Some(Color::Rgb(r, g, b)) => crate::screen::Rgb(r, g, b),
    }
}

fn screen_from_snapshot(snap: &tui_test::engine::LiveSnapshot) -> Result<Screen, String> {
    use tui_test::terminal::cell::Attrs;
    let (cols, rows) = snap.frame.size;
    validate_size(cols, rows)?;
    let (cols, rows) = (usize::from(cols), usize::from(rows));
    let default_palette = tui_test::profile::Colors::default().ansi();
    let mut cells = Vec::with_capacity(cols * rows);
    for row in 0..rows {
        let line = snap.frame.grid.get(row);
        for col in 0..cols {
            let Some(emu_cell) = line.and_then(|r| r.get(col)) else {
                cells.push(crate::screen::Cell {
                    width: 1,
                    fg: crate::screen::DEFAULT_FG,
                    bg: crate::screen::DEFAULT_BG,
                    ..Default::default()
                });
                continue;
            };
            let mut fg = snapshot_color(emu_cell.fg, &snap.colors, &default_palette, true);
            let mut bg = snapshot_color(emu_cell.bg, &snap.colors, &default_palette, false);
            if emu_cell.attrs.contains(Attrs::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            if emu_cell.attrs.contains(Attrs::INVISIBLE) {
                fg = bg;
            }
            if emu_cell.ch.is_empty() {
                if col > 0 {
                    if let Some(prev) = cells.last_mut() {
                        prev.width = 2;
                    }
                }
                cells.push(crate::screen::Cell {
                    ch: String::new(),
                    width: 0,
                    fg,
                    bg,
                    bold: emu_cell.attrs.contains(Attrs::BOLD),
                    dim: emu_cell.attrs.contains(Attrs::DIM),
                    underline: emu_cell.underline.is_underlined(),
                });
            } else {
                cells.push(crate::screen::Cell {
                    ch: emu_cell.ch.to_string(),
                    width: 1,
                    fg,
                    bg,
                    bold: emu_cell.attrs.contains(Attrs::BOLD),
                    dim: emu_cell.attrs.contains(Attrs::DIM),
                    underline: emu_cell.underline.is_underlined(),
                });
            }
        }
    }
    let cursor = if snap.frame.cursor_visible {
        let (col, row) = (usize::from(snap.frame.cursor.0), usize::from(snap.frame.cursor.1));
        (row < rows && col < cols).then_some((row, col))
    } else {
        None
    };
    Ok(Screen {
        cols,
        rows,
        cells,
        cursor,
    })
}

/// Run an argv in an owned terminal and stream its output directly from the in-process emulator.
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
    let options = tui_test::api::RunOptions {
        backend: tui_test::Backend::default(),
        program: program[0].clone(),
        args: program[1..].to_vec(),
        profile: tui_test::profile::Profile::default(),
        cols,
        rows,
        cwd: None,
        env: Vec::new(),
        wait_ready: None,
        restart: false,
        timeouts: tui_test::api::Timeouts::default(),
        recording: tui_test::api::AutomaticRecording::default(),
        style: tui_test::render::style::Style::default(),
    };
    session.active = true;
    let started = Instant::now();
    let result = (|| {
        session
            .engine
            .execute(tui_test::Operation::Run(options))
            .map_err(|error| format!("tui-test run failed: {}", error.message))?;
        if cancelled.load(Ordering::Relaxed) {
            return Ok(());
        }
        *session
            .input_enabled
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = true;
        on_ready(session.input_handle())?;
        let mut last_rev = 0u64;
        let mut emitted = false;
        loop {
            if cancelled.load(Ordering::Relaxed) {
                return Ok(());
            }
            match session
                .engine
                .wait_for_frame(Some(last_rev), Duration::from_millis(25))
            {
                Some(snap) => {
                    let t_ms = started.elapsed().as_millis() as u64;
                    if snap.revision != last_rev {
                        last_rev = snap.revision;
                        emitted = true;
                        on_tick(Some(screen_from_snapshot(&snap)?), t_ms)?;
                    }
                    if snap.frame.exited.is_some() || snap.exit_signal.is_some() {
                        session.close()?;
                        if !emitted {
                            on_tick(Some(screen_from_snapshot(&snap)?), t_ms)?;
                        }
                        on_tick(None, t_ms)?;
                        if let Some(code) = snap.frame.exited.filter(|code| *code != 0) {
                            return Err(format!("tui-test child exited with status {code}"));
                        }
                        if let Some(signal) = snap.exit_signal {
                            return Err(format!("tui-test child exited from signal {signal}"));
                        }
                        return Ok(());
                    }
                }
                None => {
                    let elapsed = started.elapsed().as_millis() as u64;
                    if !emitted && elapsed >= 100 {
                        if let Some(snap) = session.engine.wait_for_frame(None, Duration::ZERO) {
                            emitted = true;
                            on_tick(Some(screen_from_snapshot(&snap)?), elapsed)?;
                            continue;
                        }
                    }
                    on_tick(None, elapsed)?;
                }
            }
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
    fn recording_warmup_reconstructs_without_materializing_historical_frames() {
        let mut cast = Cast::new(8, 2);
        cast.snapshot_only = true;
        let mut callbacks = 0;
        let mut replay = |screen: Option<Screen>, _| {
            assert!(screen.is_none());
            callbacks += 1;
            Ok(())
        };
        cast.line(br#"{"version":2,"width":8,"height":2}"#, &mut replay).unwrap();
        cast.line(br#"[0.001,"o","hello"]"#, &mut replay).unwrap();
        cast.line(br#"[0.002,"o","!"]"#, &mut replay).unwrap();
        assert_eq!(callbacks, 2);
        assert!(Screen::from_vt(cast.parser.screen()).text(0, 0, 7).starts_with("hello!"));
    }

    #[test]
    fn native_terminal_defaults_do_not_become_background_chips() {
        let state=serde_json::json!({"cols":6,"rows":3,"cursor":{"visible":false},
            "colors":{"foreground":"#c0c0c0","background":"#000000","palette":{}}});
        let cells:Vec<_>=(0..3).flat_map(|row|(0..6).map(move |col|serde_json::json!({
            "x":col,"y":row,"char":if row==1 && col==1 {"x"} else {" "},
            "fg":"default","bg":"default","inverse":row==1 && col==1
        }))).collect();
        let screen=native_screen(&state,&serde_json::json!({"cells":cells})).unwrap();
        let observation=crate::eye::describe(&screen);
        let chips=observation["chips"].as_array().unwrap();
        assert_eq!(chips.len(),1,"native default background became chips: {observation}");
        assert_eq!(chips[0]["rect"],serde_json::json!([1,1,1,1]));
        assert_eq!(screen.at(0,0).fg,crate::screen::DEFAULT_FG);
        assert_eq!(screen.at(0,0).bg,crate::screen::DEFAULT_BG);
        assert_eq!(screen.at(1,1).fg,crate::screen::DEFAULT_BG);
        assert_eq!(screen.at(1,1).bg,crate::screen::DEFAULT_FG);
    }

    #[test]
    fn native_cells_preserve_wide_graphemes_effective_style_and_hidden_cursor() {
        let state = serde_json::json!({"cols":4,"rows":1,"cursor":{"x":3,"y":0,"visible":false},
            "colors":{"foreground":"#123456","background":"#010203","palette":{"1":"#abcdef"}}});
        let cell = |x, ch, fg, bg, inverse| serde_json::json!({"x":x,"y":0,"char":ch,"fg":fg,"bg":bg,"inverse":inverse,"bold":true,"dim":true,"underline":true});
        let values = serde_json::json!({"cells":[cell(0,"界",serde_json::json!(1),serde_json::json!("default"),true),
            cell(1,"",serde_json::json!(1),serde_json::json!("default"),true),
            cell(2,"é",serde_json::json!("default"),serde_json::json!("#ff0000"),false),
            cell(3," ",serde_json::json!("default"),serde_json::json!("default"),false)]});
        let screen = native_screen(&state, &values).unwrap();
        assert_eq!(screen.at(0, 0).width, 2);
        assert_eq!(screen.at(0, 1).width, 0);
        assert_eq!(screen.at(0, 2).ch, "é");
        assert_eq!(screen.at(0, 0).fg, crate::screen::DEFAULT_BG);
        assert_eq!(screen.at(0, 0).bg, crate::screen::Rgb(171, 205, 239));
        assert_eq!(screen.at(0, 2).fg, crate::screen::DEFAULT_FG);
        assert!(screen.at(0, 0).bold && screen.at(0, 0).dim && screen.at(0, 0).underline);
        assert_eq!(screen.cursor, None);
        assert!(native_screen(&state, &serde_json::json!({"cells":[]})).is_err());
        let mut repeated = values.clone();
        repeated["cells"][3]["x"] = serde_json::json!(0);
        assert!(native_screen(&state, &repeated).is_err());
    }

    #[test]
    #[ignore = "requires installed tui-test and python3; creates and finally closes its own fixture sessions"]
    fn live_attach_observes_input_and_detaches_without_closing_external_session() {
        use std::cell::RefCell;
        assert!(
            attach_with_input(
                "tuisee-no-such-attach-fixture",
                &AtomicBool::new(false),
                |_| Ok(()),
                |_, _| Ok(())
            )
            .is_err()
        );
        for recorded in [false, true] {
            use std::os::unix::fs::DirBuilderExt;
            let binary = find_binary().unwrap();
            let unique = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
            let name = format!("tuisee-ext-fixture-{}-{unique}", std::process::id());
            let dir = std::env::temp_dir().join(&name);
            fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
            let mut args = vec!["run".into()];
            if recorded {
                let config = dir.join("config.toml");
                fs::write(&config,"[recording]\ndirectory = \"casts\"\n[trace]\nmode = \"on\"\ndirectory = \"traces\"\n").unwrap();
                args.extend(["--config".into(), config.to_string_lossy().into_owned()]);
            }
            args.extend(["--cols".into(),"40".into(),"--rows".into(),"6".into(),"--".into(),"python3".into(),"-u".into(),"-c".into(),
                "import os,tty,time;tty.setraw(0);os.write(1,b'READY');ch=os.read(0,1);os.write(1,b' GOT:'+ch);time.sleep(60)".into()]);
            command(&binary, &name, &args, None).unwrap();
            let cancelled = AtomicBool::new(false);
            let handle = RefCell::new(None::<InputHandle>);
            let mut sent = false;
            let mut observed = false;
            let began = Instant::now();
            attach_with_input(
                &name,
                &cancelled,
                |input| {
                    *handle.borrow_mut() = Some(input);
                    Ok(())
                },
                |screen, _| {
                    if began.elapsed() > Duration::from_secs(10) {
                        return Err("attach fixture timed out".into());
                    }
                    if let Some(screen) = screen {
                        let text = (0..screen.rows)
                            .map(|row| screen.text(row, 0, screen.cols - 1))
                            .collect::<Vec<_>>()
                            .join("\n");
                        if !sent && text.contains("READY") {
                            handle
                                .borrow()
                                .as_ref()
                                .unwrap()
                                .dispatch(None, Some("x"), None)?;
                            sent = true;
                        }
                        if text.contains("GOT:x") {
                            observed = true;
                            cancelled.store(true, Ordering::Release);
                        }
                    }
                    Ok(())
                },
            )
            .unwrap();
            assert!(observed, "recorded={recorded}");
            assert!(
                handle
                    .borrow()
                    .as_ref()
                    .unwrap()
                    .dispatch(Some("Enter"), None, None)
                    .is_err()
            );
            assert!(command(&binary, &name, &["state".into()], None).unwrap()["exited"].is_null());
            let error_handle = RefCell::new(None::<InputHandle>);
            assert!(
                attach_with_input(
                    &name,
                    &AtomicBool::new(false),
                    |input| {
                        *error_handle.borrow_mut() = Some(input);
                        Ok(())
                    },
                    |_, _| Err("consumer failed".into())
                )
                .is_err()
            );
            assert!(
                error_handle
                    .borrow()
                    .as_ref()
                    .unwrap()
                    .dispatch(Some("Enter"), None, None)
                    .is_err()
            );
            assert!(command(&binary, &name, &["state".into()], None).unwrap()["exited"].is_null());
            let _ = command(&binary, &name, &["close".into()], None);
            let _ = fs::remove_dir_all(&dir);
        }
    }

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
            transport: InputTransport::External {
                binary: "not-an-executable".into(),
                identity: (0, None),
            },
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
