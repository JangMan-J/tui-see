//! One bounded, literal invocation of a caller-selected viewport exporter.
use crate::screen::Screen;
use std::{
    io::{self, Read},
    os::{fd::AsRawFd, unix::process::CommandExt},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const LIMITS: Limits = Limits {
    runtime: Duration::from_secs(5),
    stdout: 8 * 1024 * 1024,
    stderr: 64 * 1024,
};

#[derive(Clone, Copy)]
struct Limits {
    runtime: Duration,
    stdout: usize,
    stderr: usize,
}

/// Executes argv directly. Any shell must be explicitly supplied by the caller.
/// The command exports styled viewport rows, not an interactive terminal session.
pub(crate) fn capture_rows(argv: &[String], cols: usize, rows: usize) -> Result<Screen, String> {
    capture(argv, cols, rows, LIMITS)
}

struct Reap {
    child: Child,
    complete: bool,
}

impl Drop for Reap {
    fn drop(&mut self) {
        if !self.complete {
            // The child was placed in a new process group. Include descendants
            // holding inherited pipes so they cannot keep an errored capture alive.
            unsafe {
                libc::kill(-(self.child.id() as i32), libc::SIGKILL);
            }
            let _ = self.child.kill();
        }
        // try_wait may already have reaped it; wait also handles that cached status.
        let _ = self.child.wait();
    }
}

fn capture(argv: &[String], cols: usize, rows: usize, limits: Limits) -> Result<Screen, String> {
    Screen::validate_capture_size(cols, rows)?;
    if argv.first().is_none_or(String::is_empty) || argv.iter().any(|arg| arg.contains('\0')) {
        return Err(
            "capture command needs a nonempty executable and argv without NUL bytes".into(),
        );
    }
    let started = Instant::now();
    let child = Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(|error| format!("cannot start capture command {:?}: {error}", argv[0]))?;
    let mut process = Reap {
        child,
        complete: false,
    };
    let mut stdout = process
        .child
        .stdout
        .take()
        .ok_or("capture stdout pipe missing")?;
    let mut stderr = process
        .child
        .stderr
        .take()
        .ok_or("capture stderr pipe missing")?;
    nonblocking(stdout.as_raw_fd())?;
    nonblocking(stderr.as_raw_fd())?;
    let mut output = Vec::new();
    let mut diagnostics = Vec::new();
    let (mut out_done, mut err_done) = (false, false);
    loop {
        if started.elapsed() >= limits.runtime {
            return Err(format!(
                "capture command timed out after {}ms",
                limits.runtime.as_millis()
            ));
        }
        // One bounded read from each pipe per iteration prevents either a noisy
        // stderr or a continuous stdout producer from starving the other or the clock.
        if !out_done {
            out_done = read_pipe(&mut stdout, &mut output, limits.stdout, "stdout")?;
        }
        if !err_done {
            err_done = read_pipe(&mut stderr, &mut diagnostics, limits.stderr, "stderr")?;
        }
        // Keep the process group leader unreaped while inherited pipes are open.
        // A timeout can then terminate that group without a recycled PID.
        if out_done && err_done && let Some(status) = process.child.try_wait()
            .map_err(|error| format!("wait for capture command: {error}"))? {
            process.complete = true;
            if !status.success() {
                let diagnostic: String = String::from_utf8_lossy(&diagnostics)
                    .chars()
                    .take(2048)
                    .collect();
                return Err(format!(
                    "capture command failed ({status}): {}",
                    diagnostic.trim_end()
                ));
            }
            return Screen::from_viewport_bytes(&output, cols, rows);
        }
        let mut pipes = [
            libc::pollfd {
                fd: if out_done { -1 } else { stdout.as_raw_fd() },
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: if err_done { -1 } else { stderr.as_raw_fd() },
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let remaining = limits.runtime.saturating_sub(started.elapsed());
        let timeout = remaining.as_millis().min(25) as i32;
        let result =
            unsafe { libc::poll(pipes.as_mut_ptr(), pipes.len() as libc::nfds_t, timeout) };
        if result < 0 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(format!("poll capture pipes: {error}"));
            }
        }
    }
}

fn nonblocking(fd: std::os::fd::RawFd) -> Result<(), String> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(format!(
            "configure capture pipe: {}",
            io::Error::last_os_error()
        ));
    }
    Ok(())
}

fn read_pipe(
    reader: &mut impl Read,
    output: &mut Vec<u8>,
    limit: usize,
    label: &str,
) -> Result<bool, String> {
    let mut buffer = [0; 16 * 1024];
    match reader.read(&mut buffer) {
        Ok(0) => Ok(true),
        Ok(count) => {
            if count > limit.saturating_sub(output.len()) {
                return Err(format!("capture {label} exceeded {limit} bytes"));
            }
            output.extend_from_slice(&buffer[..count]);
            Ok(false)
        }
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(format!("read capture {label}: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).into()).collect()
    }
    fn short_limits() -> Limits {
        Limits {
            runtime: Duration::from_millis(100),
            stdout: 1024,
            stderr: 1024,
        }
    }

    #[test]
    fn literal_argv_preserves_shell_metacharacters_and_ansi_styles() {
        let result = capture_rows(
            &args(&["printf", "%s", "\x1b[31m$(echo nope);x\nnext"]),
            30,
            3,
        )
        .unwrap();
        assert!(result.text(0, 0, 29).starts_with("$(echo nope);x"));
        assert!(result.text(1, 0, 29).starts_with("next"));
        assert_eq!(result.at(0, 0).fg, crate::screen::palette(1));
        assert_eq!(result.at(1, 0).fg, crate::screen::palette(1));
        assert_eq!(result.cursor, None);
    }

    #[test]
    fn invalid_arguments_and_failed_commands_are_errors() {
        for argv in [vec![], args(&[""]), args(&["printf", "bad\0arg"])] {
            assert!(capture_rows(&argv, 10, 2).is_err());
        }
        assert!(capture_rows(&args(&["printf", "ok"]), 0, 2).is_err());
        assert!(
            capture_rows(&args(&["/nonexistent/tuisee-capture-test"]), 10, 2)
                .unwrap_err()
                .contains("cannot start")
        );
        let error =
            capture_rows(&args(&["sh", "-c", "printf diagnostic >&2; exit 7"]), 10, 2).unwrap_err();
        assert!(error.contains("7") && error.contains("diagnostic"));
        assert!(
            capture_rows(&args(&["printf", "\\377"]), 10, 2)
                .unwrap_err()
                .contains("UTF-8")
        );
    }

    #[test]
    fn stdout_and_stderr_limits_stop_continuous_producers() {
        for (command, label) in [
            ("while :; do printf abcdefghijklmnop; done", "stdout"),
            ("while :; do printf abcdefghijklmnop >&2; done", "stderr"),
        ] {
            let error = capture(
                &args(&["sh", "-c", command]),
                10,
                2,
                Limits {
                    runtime: Duration::from_secs(2),
                    ..short_limits()
                },
            )
            .unwrap_err();
            assert!(error.contains(&format!("{label} exceeded")), "{error}");
        }
    }

    #[test]
    fn deadline_covers_silent_process_and_inherited_pipe_after_parent_exit() {
        for command in ["sleep 30", "sleep 30 & exit 0"] {
            let began = Instant::now();
            let error = capture(&args(&["sh", "-c", command]), 10, 2, short_limits()).unwrap_err();
            assert!(error.contains("timed out"), "{error}");
            assert!(began.elapsed() < Duration::from_secs(2));
        }
    }
}
