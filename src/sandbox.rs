//! Throwaway Zellij sessions for real-program verification: each runs one real program in a pane of
//! an exact size, inside the private server directory of [`zellij::isolate`] (never a live session).
//!
//! A real Zellij client is attached in a pseudo-terminal of the requested size, so the pane starts at
//! that size and the program sees the same SIGWINCH-free geometry it would in a user's terminal.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use crate::zellij::{self, Pane};

static COUNTER: AtomicU32 = AtomicU32::new(0);

/// What to run and how large the terminal is.
#[derive(Clone, Debug)]
pub struct Spec {
    /// Program and arguments for the session's only pane.
    pub argv: Vec<String>,
    /// Extra environment for the program.
    pub env: Vec<(String, String)>,
    pub cols: u16,
    pub rows: u16,
    /// Working directory of the program; default: Zellij's.
    pub cwd: Option<PathBuf>,
}

impl Spec {
    pub fn new<S: Into<String>>(argv: impl IntoIterator<Item = S>, cols: u16, rows: u16) -> Spec {
        Spec { argv: argv.into_iter().map(Into::into).collect(), env: Vec::new(), cols, rows, cwd: None }
    }
}

/// One real Zellij session with a real attached client and one pane. Killed and deleted on drop.
pub struct Session {
    pub name: String,
    pub pane: Pane,
    dir: PathBuf,
    client: Child,
    /// Held so the client's terminal stays open for the session's life.
    #[allow(dead_code)]
    master: OwnedFd,
}

fn kdl(s: &str) -> String {
    serde_json::to_string(s).unwrap()
}

impl Session {
    /// Start the session and wait until its pane exists with its final size. Isolates this process's
    /// Zellij commands first ([`zellij::isolate`]).
    pub fn start(spec: &Spec) -> Result<Session, String> {
        let root = zellij::isolate()?;
        let name = format!("tsw-{}-{}", std::process::id(), COUNTER.fetch_add(1, Ordering::SeqCst));
        let dir = root.join(&name);
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let layout = dir.join("layout.kdl");
        let mut args: Vec<String> = spec.env.iter().map(|(k, v)| format!("{k}={v}")).collect();
        args.extend(spec.argv.iter().cloned());
        let args: Vec<String> = args.iter().map(|a| kdl(a)).collect();
        let cwd = spec.cwd.as_ref().map(|c| format!(" cwd={}", kdl(&c.to_string_lossy()))).unwrap_or_default();
        std::fs::write(&layout, format!("layout {{\n    pane borderless=true command=\"env\"{cwd} {{\n        args {}\n    }}\n}}\n", args.join(" "))).map_err(|e| e.to_string())?;
        // Quiet, hermetic UI: no release notes or tips pane, no frames, no serialization into the user's cache.
        std::fs::write(root.join("config.kdl"), "show_release_notes false\nshow_startup_tips false\npane_frames false\nsession_serialization false\ndefault_mode \"locked\"\n").map_err(|e| e.to_string())?;

        let size = libc::winsize { ws_row: spec.rows, ws_col: spec.cols, ws_xpixel: 0, ws_ypixel: 0 };
        let (mut m, mut s) = (-1, -1);
        // SAFETY: valid out-pointers and a valid winsize; openpty fills both descriptors on success.
        if unsafe { libc::openpty(&mut m, &mut s, std::ptr::null_mut(), std::ptr::null(), &size) } != 0 {
            return Err(format!("openpty failed: {}", std::io::Error::last_os_error()));
        }
        // SAFETY: openpty returned two fresh descriptors that nothing else owns.
        let (master, slave) = unsafe { (OwnedFd::from_raw_fd(m), OwnedFd::from_raw_fd(s)) };
        let dup = |fd: &OwnedFd| fd.try_clone().map_err(|e| e.to_string());
        let mut client = zellij::command();
        client
            .args(["--session", &name, "--new-session-with-layout"])
            .arg(&layout)
            .env("TERM", "xterm-256color")
            .env("COLORTERM", "truecolor")
            .stdin(Stdio::from(dup(&slave)?))
            .stdout(Stdio::from(dup(&slave)?))
            .stderr(Stdio::from(slave));
        // SAFETY: setsid and ioctl are async-signal-safe; the closure touches no Rust state.
        unsafe {
            client.pre_exec(|| {
                libc::setsid();
                libc::ioctl(0, libc::TIOCSCTTY as _, 0);
                Ok(())
            });
        }
        let client = client.spawn().map_err(|e| format!("cannot run zellij: {e}"))?;
        // The client writes escape sequences continuously; drain them so it never blocks on a full pty.
        let drain = master.try_clone().map_err(|e| e.to_string())?;
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            // SAFETY: reading into a local buffer from a descriptor this thread owns.
            while unsafe { libc::read(drain.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) } > 0 {}
        });

        let mut session = Session { name, pane: Pane::default(), dir, client, master };
        let until = Instant::now() + Duration::from_secs(8);
        while Instant::now() < until {
            let found = zellij::panes(Some(&session.name))
                .ok()
                .and_then(|p| p.into_iter().find(|p| !p.is_plugin && p.cols > 0 && p.rows > 0));
            if let Some(pane) = found {
                session.pane = pane;
                return Ok(session);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Err(format!("session {} has no pane after 8 s", session.name))
    }

    /// Open one more pane in this session running `argv` (`zellij run`), and return it once it has a
    /// viewport.
    pub fn run_pane<S: AsRef<str>>(&self, argv: &[S]) -> Result<Pane, String> {
        let before: Vec<String> = zellij::panes(Some(&self.name))?.into_iter().map(|p| p.id).collect();
        let mut args = vec!["run", "--"];
        args.extend(argv.iter().map(AsRef::as_ref));
        zellij::zellij(Some(&self.name), &args)?;
        let until = Instant::now() + Duration::from_secs(8);
        while Instant::now() < until {
            let found = zellij::panes(Some(&self.name))
                .ok()
                .and_then(|p| p.into_iter().find(|p| !p.is_plugin && p.cols > 0 && p.rows > 0 && !before.contains(&p.id)));
            if let Some(pane) = found {
                return Ok(pane);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Err(format!("no new pane in {} after 8 s", self.name))
    }

    /// Send literal text to the pane (no control characters), through the same Zellij action agents use.
    pub fn write_chars(&self, text: &str) -> Result<(), String> {
        zellij::zellij(Some(&self.name), &["action", "write-chars", "--pane-id", &self.pane.id, "--", text]).map(|_| ())
    }

    /// Write raw bytes to the attached client's terminal (as a user typing at it), for client-side
    /// effects such as switching tabs that no CLI action reaches.
    pub fn write_client(&self, bytes: &[u8]) -> Result<(), String> {
        // SAFETY: writing from a live buffer to a descriptor this struct owns.
        let n = unsafe { libc::write(self.master.as_raw_fd(), bytes.as_ptr().cast(), bytes.len()) };
        if n < 0 { Err(std::io::Error::last_os_error().to_string()) } else { Ok(()) }
    }

    /// Send one key by name (`Enter`, `Down`, `Ctrl u`, ...).
    pub fn send_key(&self, key: &str) -> Result<(), String> {
        zellij::zellij(Some(&self.name), &["action", "send-keys", "--pane-id", &self.pane.id, "--", key]).map(|_| ())
    }

    /// The pane's styled viewport as `zellij action dump-screen --ansi` prints it.
    pub fn dump(&self) -> Result<String, String> {
        zellij::dump(Some(&self.name), &self.pane.id)
    }

    /// Poll the pane's plain text until `needle` is visible or `timeout` passes. Returns the matching text.
    pub fn until_visible(&self, needle: &str, timeout: Duration) -> Result<String, String> {
        let until = Instant::now() + timeout;
        loop {
            let dump = zellij::zellij(Some(&self.name), &["action", "dump-screen", "--pane-id", &self.pane.id])?;
            if dump.contains(needle) {
                return Ok(dump);
            }
            if Instant::now() >= until {
                return Err(format!("{needle:?} not visible in {} after {timeout:?}", self.name));
            }
            std::thread::sleep(Duration::from_millis(40));
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.client.kill();
        let _ = self.client.wait();
        let _ = zellij::command().args(["kill-session", &self.name]).output();
        let _ = zellij::command().args(["delete-session", "--force", &self.name]).output();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
