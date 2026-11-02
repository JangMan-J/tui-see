//! Persistent, opt-in bounded reflex. Control lock serializes replacement and foreground steering.
use crate::{eye, interact, steer};
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    os::{
        fd::AsRawFd,
        unix::{fs::OpenOptionsExt, process::CommandExt},
    },
    path::PathBuf,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
static STOP: AtomicBool = AtomicBool::new(false);
extern "C" fn terminate(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
fn session(s: Option<&str>) -> Result<String, String> {
    s.map(str::to_owned)
        .or_else(|| std::env::var("ZELLIJ_SESSION_NAME").ok())
        .ok_or("explicit session required outside Zellij".into())
}
fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b == b'_' {
                (b as char).to_string()
            } else {
                format!("~{b:02x}")
            }
        })
        .collect()
}
fn path(s: &str, p: &str) -> Result<PathBuf, String> {
    let root = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() })))
        .join("jing")
        .join("sight");
    fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    Ok(root.join(format!("guard-{}-{}.json", encode(s), encode(p))))
}
pub struct Lock(File);
impl Drop for Lock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}
fn lock(p: &std::path::Path) -> Result<Lock, String> {
    let f = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(p)
        .map_err(|e| e.to_string())?;
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(Lock(f))
}
fn read(p: &std::path::Path) -> Result<Value, String> {
    serde_json::from_slice(&fs::read(p).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
}
fn write(p: &std::path::Path, v: &Value) -> Result<(), String> {
    let tmp = p.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&tmp, serde_json::to_vec(v).unwrap())
        .and_then(|_| fs::rename(tmp, p))
        .map_err(|e| e.to_string())
}
fn alive(v: &Value) -> bool {
    v["pid"]
        .as_i64()
        .filter(|p| *p > 1)
        .is_some_and(|p| unsafe { libc::kill(p as i32, 0) == 0 })
}
fn stop_locked(p: &std::path::Path) -> Result<Value, String> {
    let mut v = read(p).unwrap_or(json!({"status":"stopped","steps":[]}));
    // Only signal a PID while the worker's lifetime lock is held, never a stale receipt's PID.
    let f = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(p.with_extension("lock"))
        .map_err(|e| e.to_string())?;
    let running = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0;
    if running && alive(&v) {
        unsafe {
            libc::kill(v["pid"].as_i64().unwrap() as i32, libc::SIGTERM);
        }
        let end = Instant::now() + Duration::from_millis(500);
        while Instant::now() < end {
            if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err("guard did not stop within 500ms; no replacement started".into());
        }
        v = read(p)?;
    }
    v["status"] = json!("stopped");
    v["stop_reason"] = json!("disarmed");
    v["updated_at_ms"] = json!(now());
    write(p, &v)?;
    Ok(v)
}
/// Foreground steering owns this lock until it exits; the previous worker is fully stopped first.
pub fn foreground(s: Option<&str>, pane: &str) -> Result<Lock, String> {
    let s = session(s)?;
    let p = path(&s, pane)?;
    let l = lock(&p.with_extension("control.lock"))?;
    stop_locked(&p)?;
    Ok(l)
}
fn validate(ttl: u64, actions: u64) -> Result<(), String> {
    if !(1..=300000).contains(&ttl) {
        return Err("ttl_ms must be 1..=300000".into());
    }
    if !(1..=512).contains(&actions) {
        return Err("max_actions must be 1..=512".into());
    }
    Ok(())
}
pub fn run(
    s: Option<&str>,
    pane: &str,
    avoid: &[String],
    ttl: u64,
    actions: u64,
    stale: u64,
    status: bool,
    stop: bool,
    daemon: bool,
) -> Result<Value, String> {
    validate(ttl, actions)?;
    if status && stop {
        return Err("status and stop conflict".into());
    }
    let s = session(s)?;
    let pane = crate::zellij::normalize(pane);
    let p = path(&s, &pane)?;
    if daemon {
        return worker(&s, &pane, avoid, ttl, actions, stale, &p);
    }
    let _control = lock(&p.with_extension("control.lock"))?;
    if stop {
        return stop_locked(&p);
    }
    if status {
        let mut v =
            read(&p).unwrap_or(json!({"status":"stopped","stop_reason":"disarmed","steps":[]}));
        v["pid_alive"] = json!(alive(&v));
        if v["status"] == "armed" && !alive(&v) {
            v["status"] = json!("stopped");
        }
        return Ok(v);
    }
    interact::target(Some(&s), &pane)?;
    stop_locked(&p)?;
    let v = eye::observe(Some(&s), &pane)?;
    let c = match steer::chip(&v) {
        Ok(c) => c.clone(),
        Err(r) => return Ok(json!({"stage":"refused","reason":r})),
    };
    write(&p, &json!({"status":"starting","chip":c,"steps":[]}))?;
    let mut cmd = Command::new(std::env::current_exe().map_err(|e| e.to_string())?);
    cmd.args([
        "guard",
        "--daemon",
        "--pane",
        &pane,
        "--session",
        &s,
        "--ttl-ms",
        &ttl.to_string(),
        "--max-actions",
        &actions.to_string(),
        "--max-stale-ms",
        &stale.to_string(),
    ]);
    for g in avoid {
        cmd.args(["--avoid-glyph", g]);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let pid = child.id();
    let end = Instant::now() + Duration::from_millis(500);
    while Instant::now() < end {
        if let Ok(mut v) = read(&p) {
            if v["status"] == "armed" && v["pid"] == pid {
                v["stage"] = json!("armed");
                return Ok(v);
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = child.kill();
    let _ = child.wait();
    Err("guard failed to arm within 500ms".into())
}
fn worker(
    s: &str,
    pane: &str,
    avoid: &[String],
    ttl: u64,
    max: u64,
    stale: u64,
    p: &std::path::Path,
) -> Result<Value, String> {
    let _l = lock(&p.with_extension("lock"))?;
    STOP.store(false, Ordering::Relaxed);
    unsafe {
        libc::signal(libc::SIGTERM, terminate as *const () as libc::sighandler_t);
    }
    let started = Instant::now();
    let mut v = read(p)?;
    v["last_pos"] = v["chip"]["pos"].clone();
    v["last_velocity"] = v["chip"]["velocity"].clone();
    v["status"] = json!("armed");
    v["pid"] = json!(std::process::id());
    v["pane"] = json!(pane);
    v["session"] = json!(s);
    v["started_at_ms"] = json!(now());
    v["ttl_ms"] = json!(ttl);
    v["max_actions"] = json!(max);
    v["avoid_glyphs"] = json!(avoid);
    v["actions_taken"] = json!(0);
    v["updated_at_ms"] = json!(now());
    write(p, &v)?;
    let mut pending: Option<([i64; 2], bool, Instant)> = None;
    let reason = loop {
        if STOP.load(Ordering::Relaxed) {
            break "disarmed";
        }
        if started.elapsed().as_millis() >= ttl as u128 {
            break "ttl_expired";
        }
        if v["actions_taken"].as_u64().unwrap() >= max {
            break "max_actions";
        }
        let frame = match eye::observe(Some(s), pane) {
            Ok(f) => f,
            Err(_) => break "pane_closed",
        };
        let c = match steer::chip(&frame) {
            Ok(c) => c,
            Err(r) => break r,
        };
        let pos = steer::pos(c);
        v["last_pos"] = json!(pos);
        v["last_velocity"] = c["velocity"].clone();
        v["updated_at_ms"] = json!(now());
        let waiting = pending.is_some_and(|(from, vertical, t)| {
            let axis = if vertical { 0 } else { 1 };
            pos[axis] == from[axis] && t.elapsed() < Duration::from_millis(250)
        });
        if !waiting {
            pending = None;
            match steer::guard(&frame, c, avoid, stale) {
                Err(r) => break r,
                Ok(None) => {}
                Ok(Some((key, r))) => {
                    if STOP.load(Ordering::Relaxed) {
                        break "disarmed";
                    }
                    if interact::input(Some(s), pane, &[key.into()], None).is_err() {
                        break "pane_closed";
                    }
                    v["steps"]
                        .as_array_mut()
                        .unwrap()
                        .push(json!({"at_ms":now(),"key":key,"from":pos,"reason":r}));
                    v["actions_taken"] = json!(v["actions_taken"].as_u64().unwrap() + 1);
                    pending = Some((pos, key == "Up" || key == "Down", Instant::now()));
                }
            }
        }
        write(p, &v)?;
        std::thread::sleep(Duration::from_millis(40));
    };
    v["status"] = json!("stopped");
    v["stop_reason"] = json!(reason);
    v["updated_at_ms"] = json!(now());
    write(p, &v)?;
    Ok(v)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn atomic_receipt_and_disarm_preserve_steps() {
        let dir = std::env::temp_dir().join(format!("jing-sight-guard-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("receipt.json");
        let original =
            json!({"status":"armed","pid":0,"steps":[{"reason":"wall_guard","key":"Left"}]});
        write(&p, &original).unwrap();
        assert_eq!(read(&p).unwrap(), original);
        let v = stop_locked(&p).unwrap();
        assert_eq!(v["status"], "stopped");
        assert_eq!(v["stop_reason"], "disarmed");
        assert_eq!(v["steps"], original["steps"]);
        assert!(!alive(&v));
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn limits() {
        assert!(validate(1, 1).is_ok());
        assert!(validate(300000, 512).is_ok());
        for (t, a) in [(0, 1), (300001, 1), (1, 0), (1, 513)] {
            assert!(validate(t, a).is_err())
        }
    }
    #[test]
    fn keys_cannot_collide() {
        assert_ne!(encode("a/b"), encode("a_b"));
        assert!(!encode("../").contains('/'));
    }
}
