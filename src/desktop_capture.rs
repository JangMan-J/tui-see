//! On-demand capture of the active desktop window without changing focus.

use image::RgbImage;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, Read};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const TIMEOUT: Duration = Duration::from_secs(8);
const MAX_PNG_BYTES: u64 = 64 * 1024 * 1024;
static NEXT_CAPTURE: AtomicU64 = AtomicU64::new(0);

struct CaptureDirectory(PathBuf);

impl CaptureDirectory {
    fn create() -> Result<Self, String> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH)
            .map_err(|error| format!("desktop capture clock: {error}"))?.as_nanos();
        for _ in 0..8 {
            let path = std::env::temp_dir().join(format!("tuisee-window-{}-{now}-{}",
                std::process::id(), NEXT_CAPTURE.fetch_add(1, Ordering::Relaxed)));
            match fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(format!("create private desktop capture directory: {error}")),
            }
        }
        Err("could not create a unique private desktop capture directory".into())
    }
}

impl Drop for CaptureDirectory {
    fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
}

fn available(name: &str) -> Result<PathBuf, String> {
    std::env::var_os("PATH").and_then(|paths| std::env::split_paths(&paths)
        .map(|dir| dir.join(name)).find(|path| path.is_file()))
        .ok_or_else(|| format!("active window capture requires installed {name}; use capture_argv or stream_attach for direct terminal-cell inspection"))
}

fn private_file(path: &Path) -> Result<File, String> {
    OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)
        .map_err(|error| format!("create private capture output: {error}"))
}

fn read_limited(path: &Path, limit: u64) -> Result<String, String> {
    let mut bytes = Vec::new();
    File::open(path).map_err(|error| error.to_string())?.take(limit).read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    Ok(String::from_utf8_lossy(&bytes).trim().to_string())
}

fn terminate_group(child: &mut std::process::Child) {
    // Each capture command starts its own process group; no existing desktop
    // application is a member of this group.
    unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL); }
    let _ = child.kill();
    let _ = child.wait();
}

fn run(mut command: Command, directory: &Path, label: &str, deadline: Instant) -> Result<PathBuf, String> {
    let stdout_path = directory.join(format!("{label}.stdout"));
    let stderr_path = directory.join(format!("{label}.stderr"));
    command.stdin(Stdio::null()).stdout(Stdio::from(private_file(&stdout_path)?))
        .stderr(Stdio::from(private_file(&stderr_path)?)).process_group(0);
    let mut child = command.spawn().map_err(|error| format!("start {label}: {error}"))?;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                // try_wait already reaped the child. Do not signal its former
                // process group: that numeric ID can now be reused.
                if status.success() { return Ok(stdout_path); }
                let detail = read_limited(&stderr_path, 4096).unwrap_or_default();
                return Err(format!("{label} active-window capture failed ({status}): {detail}; run in the local desktop session or use capture_argv or stream_attach for direct terminal-cell inspection"));
            }
            Ok(None) => {}
            Err(error) => {
                terminate_group(&mut child);
                return Err(format!("wait for {label}: {error}"));
            }
        }
        if Instant::now() >= deadline {
            terminate_group(&mut child);
            return Err(format!("{label} active-window capture timed out after 8 seconds; run in the local desktop session or use capture_argv or stream_attach for direct terminal-cell inspection"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Backend { KdeWayland, X11 }

fn backend(session_type: &str, wayland: bool, x11: bool, desktop: &str) -> Result<Backend, String> {
    if wayland || session_type.eq_ignore_ascii_case("wayland") {
        if !wayland {
            return Err("active window capture needs WAYLAND_DISPLAY from the local KDE desktop session; use capture_argv or stream_attach for direct terminal-cell inspection in headless sessions".into());
        }
        if !desktop.split([':', ';']).any(|part| part.eq_ignore_ascii_case("KDE")) {
            return Err("active window capture on Wayland currently requires KDE Spectacle; use capture_argv or stream_attach for direct terminal-cell inspection on another desktop".into());
        }
        Ok(Backend::KdeWayland)
    } else if x11 { Ok(Backend::X11) } else {
        Err("active window capture needs a local graphical session (WAYLAND_DISPLAY or DISPLAY); use capture_argv or stream_attach for direct terminal-cell inspection in headless sessions".into())
    }
}

fn active_x11_id(output: &str) -> Result<String, String> {
    let token = output.split_whitespace().find(|token| token.starts_with("0x"))
        .ok_or("X11 did not report an active window; focus the desired window or use capture_argv or stream_attach for direct terminal-cell inspection")?;
    let digits = token.strip_prefix("0x").unwrap();
    if digits.is_empty() || !digits.chars().all(|ch| ch.is_ascii_hexdigit())
        || u64::from_str_radix(digits, 16).ok().is_none_or(|value| value == 0) {
        return Err("X11 has no valid active window; focus the desired window or use capture_argv or stream_attach for direct terminal-cell inspection".into());
    }
    Ok(token.to_string())
}

fn decode(path: &Path) -> Result<RgbImage, String> {
    let metadata = fs::metadata(path).map_err(|error| format!("desktop capture produced no PNG: {error}"))?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_PNG_BYTES {
        return Err("desktop capture PNG must be a regular nonempty file of at most 64 MiB".into());
    }
    let file = File::open(path).map_err(|error| format!("open captured PNG: {error}"))?;
    let mut reader = image::ImageReader::with_format(BufReader::new(file), image::ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().map(|image| image.to_rgb8()).map_err(|error| format!("decode captured window: {error}"))
}

/// Capture pixels from the currently active window. Images remain local and the
/// private temporary directory is removed on success and every error path.
pub(crate) fn active_window() -> Result<RgbImage, String> {
    let has = |key| std::env::var_os(key).is_some_and(|value| !value.is_empty());
    let selected = backend(&std::env::var("XDG_SESSION_TYPE").unwrap_or_default(),
        has("WAYLAND_DISPLAY"), has("DISPLAY"), &std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default())?;
    let directory = CaptureDirectory::create()?;
    let path = directory.0.join("window.png");
    let deadline = Instant::now() + TIMEOUT;
    match selected {
        Backend::KdeWayland => {
            let mut command = Command::new(available("spectacle")?);
            command.args(["--background", "--nonotify", "--activewindow", "--no-decoration", "--no-shadow", "--output"])
                .arg(&path);
            run(command, &directory.0, "spectacle", deadline)?;
        }
        Backend::X11 => {
            let mut query = Command::new(available("xprop")?);
            query.args(["-root", "_NET_ACTIVE_WINDOW"]);
            let output = run(query, &directory.0, "xprop", deadline)?;
            let id = active_x11_id(&read_limited(&output, 4096)?)?;
            let mut command = Command::new(available("import")?);
            let mut output = OsString::from("PNG:");
            output.push(&path);
            command.args(["-silent", "-window", &id]).arg(output);
            run(command, &directory.0, "import", deadline)?;
        }
    }
    decode(&path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn backend_selection_does_not_fall_back_to_xwayland_or_start_a_gui_headlessly() {
        assert_eq!(backend("wayland",true,true,"KDE").unwrap(),Backend::KdeWayland);
        assert_eq!(backend("x11",false,true,"KDE").unwrap(),Backend::X11);
        assert!(backend("",false,false,"").unwrap_err().contains("capture_argv"));
        assert!(backend("wayland",false,true,"KDE").is_err());
        assert!(backend("wayland",true,true,"GNOME").is_err());
    }

    #[test]
    fn x11_active_id_is_a_nonzero_hex_window_not_shell_text() {
        assert_eq!(active_x11_id("_NET_ACTIVE_WINDOW(WINDOW): window id # 0x120abcd").unwrap(),"0x120abcd");
        for text in ["_NET_ACTIVE_WINDOW: not found", "window id # 0x0", "window id # 0x1;other"] {
            assert!(active_x11_id(text).is_err());
        }
    }

    #[test]
    fn private_output_is_cleaned_and_png_is_decoded_locally() {
        let path;
        {
            let directory = CaptureDirectory::create().unwrap();
            path=directory.0.clone();
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777,0o700);
            let png=path.join("fixture.png");
            RgbImage::from_pixel(3,2,image::Rgb([17,33,65])).save(&png).unwrap();
            assert_eq!(decode(&png).unwrap().get_pixel(1,1),&image::Rgb([17,33,65]));
        }
        assert!(!path.exists());
    }

    #[test]
    fn command_timeout_terminates_and_reaps_its_process() {
        let directory=CaptureDirectory::create().unwrap();
        let mut command=Command::new("/bin/sleep");
        command.arg("30");
        let started=Instant::now();
        assert!(run(command,&directory.0,"sleep",started+Duration::from_millis(30)).unwrap_err().contains("timed out"));
        assert!(started.elapsed()<Duration::from_secs(2));
    }
}
