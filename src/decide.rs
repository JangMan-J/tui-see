//! Regional clean screen capture and calibrated UI suspicion grading via `liquid/d1.3-ultra`.

use std::fs::{self, File, OpenOptions};
use std::io::{Cursor, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use image::RgbImage;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::grid;
use crate::look::{self, Look, Source};
use crate::region::{Rect, Region};
use crate::render;
use crate::screen::Screen;

pub const DEFAULT_DECISIONS_URL: &str = "https://openrouter.ai/api/alpha/decisions";
pub const DEFAULT_SYSTEMONE_URL: &str = "http://127.0.0.1:18081/v1/systemone";
pub const DEFAULT_LOCAL_URL: &str = "http://127.0.0.1:8080/v1/chat/completions";
pub const DEFAULT_DECIDER_MODEL: &str = "liquid/d1.3-ultra";
/// Minimum pixel dimensions for regional crops so vision patch encoders never reject small slices.
pub const MIN_CROP_PX: (u32, u32) = (220, 140);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeciderProtocol {
    /// OpenRouter `/api/alpha/decisions` (`{model, state: [...], questions}` -> `{answers}`).
    Decisions,
    /// `llama-server` `/v1/systemone` for `LiquidAI/d1-2B-GGUF` (`{state: str, images: [...], questions}` -> `{answers}`).
    SystemOne,
    /// Local / self-hosted OpenAI-compatible multimodal `/v1/chat/completions` (`llama-server`, vLLM, SGLang).
    LocalChatCompletions,
}

pub fn resolve_endpoint_and_protocol(override_endpoint: Option<&str>) -> (String, DeciderProtocol) {
    let raw = override_endpoint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            std::env::var("TUISEE_DECIDER_ENDPOINT")
                .ok()
                .or_else(|| std::env::var("OPENROUTER_DECISIONS_URL").ok())
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| DEFAULT_DECISIONS_URL.to_owned());

    if matches!(raw.to_ascii_lowercase().as_str(), "systemone" | "d1" | "d1-local") {
        return (DEFAULT_SYSTEMONE_URL.to_owned(), DeciderProtocol::SystemOne);
    }
    if raw.eq_ignore_ascii_case("local") {
        return (DEFAULT_LOCAL_URL.to_owned(), DeciderProtocol::LocalChatCompletions);
    }
    if raw.contains("/systemone") {
        return (raw, DeciderProtocol::SystemOne);
    }
    if raw.contains("/decisions") {
        return (raw, DeciderProtocol::Decisions);
    }
    if raw.ends_with("/v1/chat/completions") || raw.ends_with("/chat/completions") {
        return (raw, DeciderProtocol::LocalChatCompletions);
    }
    let trimmed = raw.trim_end_matches('/');
    if trimmed.starts_with("http://127.0.0.1")
        || trimmed.starts_with("http://localhost")
        || trimmed.starts_with("http://[::1]")
        || trimmed.starts_with("http://10.")
        || trimmed.starts_with("http://192.168.")
        || trimmed.contains(".ts.net")
    {
        return (
            format!("{trimmed}/v1/systemone"),
            DeciderProtocol::SystemOne,
        );
    }
    (raw, DeciderProtocol::Decisions)
}

static NEXT_REQ: AtomicU64 = AtomicU64::new(0);
static OP_CACHED_KEY: OnceLock<Option<String>> = OnceLock::new();

#[derive(Clone, Debug)]
pub struct CleanCanvas {
    pub image: RgbImage,
    pub screen: Option<Screen>,
    pub cols: usize,
    pub rows: usize,
    pub source_label: String,
    pub snapshot: String,
}

#[derive(Clone, Debug)]
pub struct DecideInput {
    pub claim: String,
    pub expected: Option<String>,
    pub interaction_trace: Option<String>,
    pub region: Option<Region>,
    pub compare_region: Option<Region>,
    pub zones: (usize, usize),
    pub model: Option<String>,
    pub endpoint: Option<String>,
    pub bundle_dir: Option<PathBuf>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DecideOutcome {
    pub verdict: String,
    pub defect_probability: f64,
    pub app_defect_probability: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worse_than_reference_probability: Option<f64>,
    pub category: String,
    pub severity_score: f64,
    pub model: String,
    pub snapshot: String,
    pub region_cells: Rect,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compare_region_cells: Option<Rect>,
    pub bundle_dir: PathBuf,
    pub full_clean_png: PathBuf,
    pub region_clean_png: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compare_clean_png: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overlay_png: Option<PathBuf>,
    pub raw_answers: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Value>,
}

/// Capture an unannotated clean `RgbImage` from a standalone `look::Source`.
pub fn capture_clean_source(source: &Source) -> Result<CleanCanvas, String> {
    match source {
        Source::ActiveWindow { cols, rows, viewport } => {
            Screen::validate_capture_size(*cols, *rows)?;
            let raw = crate::desktop_capture::active_window()?;
            let vp = match viewport {
                Some(s) => grid::parse(s, *cols, *rows)?,
                None => grid::Viewport {
                    x: 0.0,
                    y: 0.0,
                    cell_w: f64::from(raw.width()) / *cols as f64,
                    cell_h: f64::from(raw.height()) / *rows as f64,
                    detected: false,
                },
            };
            let cropped = grid::crop(&raw, &vp, *cols, *rows)?;
            let snapshot = hash_bytes(cropped.as_raw());
            Ok(CleanCanvas {
                image: cropped,
                screen: None,
                cols: *cols,
                rows: *rows,
                source_label: format!("active desktop window ({cols}x{rows})"),
                snapshot,
            })
        }
        Source::Image { path, cols, rows, viewport } => {
            Screen::validate_capture_size(*cols, *rows)?;
            let raw = image::open(path)
                .map_err(|e| format!("cannot read image {}: {e}", path.display()))?
                .to_rgb8();
            let vp = match viewport {
                Some(s) => grid::parse(s, *cols, *rows)?,
                None => grid::detect(&raw, *cols, *rows),
            };
            let cropped = grid::crop(&raw, &vp, *cols, *rows)?;
            let snapshot = hash_bytes(cropped.as_raw());
            Ok(CleanCanvas {
                image: cropped,
                screen: None,
                cols: *cols,
                rows: *rows,
                source_label: format!("image {} ({cols}x{rows})", path.display()),
                snapshot,
            })
        }
        Source::CaptureCommand { argv, cols, rows } => {
            Screen::validate_capture_size(*cols, *rows)?;
            let screen = crate::ansi_capture::capture_rows(argv, *cols, *rows)?;
            capture_clean_screen(&screen, "live terminal capture")
        }
    }
}

/// Rasterize an unannotated clean `RgbImage` from a live `Screen` buffer.
pub fn capture_clean_screen(screen: &Screen, label: &str) -> Result<CleanCanvas, String> {
    let fonts = look::fonts()?;
    let img = render::render_screen(screen, fonts);
    let snapshot = hash_bytes(img.as_raw());
    Ok(CleanCanvas {
        image: img,
        cols: screen.cols,
        rows: screen.rows,
        screen: Some(screen.clone()),
        source_label: format!("{label} ({}x{})", screen.cols, screen.rows),
        snapshot,
    })
}

fn hash_bytes(bytes: &[u8]) -> String {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    bytes.hash(&mut h);
    format!("{:08x}", h.finish() as u32)
}

pub fn encode_png(img: &RgbImage) -> Result<Vec<u8>, String> {
    let mut buf = Vec::new();
    img.write_to(&mut Cursor::new(&mut buf), image::ImageFormat::Png)
        .map_err(|e| format!("encode PNG: {e}"))?;
    Ok(buf)
}

fn default_verdicts_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("TUI_ARENA_VERDICTS_DIR") {
        return PathBuf::from(p);
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join(".local/state/tui-arena/verdicts")
}

fn extract_screen_text(screen: &Screen, rect: Rect) -> String {
    let [r0, c0, r1, c1] = rect;
    let mut lines = Vec::new();
    for r in r0..=r1.min(screen.rows.saturating_sub(1)) {
        let mut line = String::new();
        for c in c0..=c1.min(screen.cols.saturating_sub(1)) {
            let cell = screen.at(r, c);
            if cell.width == 0 {
                continue;
            }
            if cell.ch.is_empty() {
                line.push(' ');
            } else {
                line.push_str(&cell.ch);
            }
        }
        let trimmed = line.trim_end();
        if !trimmed.is_empty() {
            lines.push(format!("r{r:02}: {trimmed}"));
        }
    }
    if lines.len() > 24 {
        lines.truncate(24);
        lines.push("...".into());
    }
    lines.join("\n")
}

fn read_key_from_auth_file(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let val: Value = serde_json::from_str(&text).ok()?;
    for provider in ["openrouter-decisions", "openrouter"] {
        if let Some(entry) = val.get(provider) {
            for field in ["key", "apiKey", "access"] {
                if let Some(s) = entry.get(field).and_then(Value::as_str) {
                    let trimmed = s.trim();
                    if trimmed.starts_with("sk-or-") {
                        return Some(trimmed.to_owned());
                    }
                }
            }
        }
    }
    None
}

fn lookup_op_key() -> Option<String> {
    OP_CACHED_KEY
        .get_or_init(|| {
            let list_out = Command::new("op")
                .args(["item", "list", "--format", "json"])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                .ok()?;
            if !list_out.status.success() {
                return None;
            }
            let items: Vec<Value> = serde_json::from_slice(&list_out.stdout).ok()?;
            for wanted in [
                "OPENROUTER_MODAL_API_KEY",
                "_OROUTER_API_KEY",
                "OPENROUTER_API_KEY_LATEST_MODELS",
                "OPENROUTER_KEY",
            ] {
                let Some(item) = items
                    .iter()
                    .find(|it| it.get("title").and_then(Value::as_str) == Some(wanted))
                else {
                    continue;
                };
                let Some(id) = item.get("id").and_then(Value::as_str) else {
                    continue;
                };
                let vault = item
                    .get("vault")
                    .and_then(|v| v.get("id"))
                    .and_then(Value::as_str);
                let mut cmd = Command::new("op");
                cmd.args(["item", "get", id, "--format", "json"]);
                if let Some(vid) = vault {
                    cmd.args(["--vault", vid]);
                }
                let out = cmd.stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
                if !out.status.success() {
                    continue;
                }
                let detail: Value = serde_json::from_slice(&out.stdout).ok()?;
                if let Some(fields) = detail.get("fields").and_then(Value::as_array) {
                    for f in fields {
                        if let Some(v) = f.get("value").and_then(Value::as_str) {
                            let trimmed = v.trim();
                            if trimmed.starts_with("sk-or-") {
                                return Some(trimmed.to_owned());
                            }
                        }
                    }
                }
            }
            None
        })
        .clone()
}

pub fn resolve_decisions_api_key() -> Result<String, String> {
    for var in [
        "OPENROUTER_DECISIONS_API_KEY",
        "OPENROUTER_MODAL_API_KEY",
        "OPENROUTER_API_KEY",
        "_OROUTER_API_KEY",
    ] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Ok(trimmed.to_owned());
            }
        }
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        for rel in [".cellar/agent/auth.json", ".pi/agent/auth.json"] {
            if let Some(key) = read_key_from_auth_file(&home.join(rel)) {
                return Ok(key);
            }
        }
    }
    if let Some(key) = lookup_op_key() {
        return Ok(key);
    }
    Err("missing OpenRouter Decisions API key: set OPENROUTER_API_KEY / _OROUTER_API_KEY, configure openrouter-decisions in ~/.cellar/agent/auth.json, or unlock op (OPENROUTER_MODAL_API_KEY)".into())
}

struct PrivateTempDir(PathBuf);

impl PrivateTempDir {
    fn create() -> Result<Self, String> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos();
        for _ in 0..8 {
            let dir = std::env::temp_dir().join(format!(
                "tuisee-decide-{}-{now}-{}",
                std::process::id(),
                NEXT_REQ.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => return Ok(Self(dir)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("create private decide temp dir: {e}")),
            }
        }
        Err("could not allocate unique decide temp dir".into())
    }
}

impl Drop for PrivateTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn post_json_curl(url: &str, api_key: Option<&str>, payload: &Value) -> Result<Value, String> {
    let tmp = PrivateTempDir::create()?;
    let hdr_path = tmp.0.join("headers.txt");
    let body_path = tmp.0.join("body.json");
    let resp_path = tmp.0.join("resp.json");

    {
        let mut hf = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&hdr_path)
            .map_err(|e| format!("write headers file: {e}"))?;
        if let Some(key) = api_key.filter(|k| !k.trim().is_empty()) {
            writeln!(hf, "Authorization: Bearer {key}").map_err(|e| e.to_string())?;
        }
        writeln!(hf, "Content-Type: application/json").map_err(|e| e.to_string())?;
        writeln!(hf, "X-OpenRouter-Title: tui-arena").map_err(|e| e.to_string())?;
    }
    {
        let mut bf = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&body_path)
            .map_err(|e| format!("write payload file: {e}"))?;
        serde_json::to_writer(&mut bf, payload).map_err(|e| format!("serialize payload: {e}"))?;
    }

    let mut child = Command::new("curl")
        .args([
            "--silent",
            "--show-error",
            "--max-time",
            "25",
            "--write-out",
            "%{http_code}",
            "--output",
        ])
        .arg(&resp_path)
        .arg("--header")
        .arg(format!("@{}", hdr_path.display()))
        .arg("--data-binary")
        .arg(format!("@{}", body_path.display()))
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn curl for decisions API: {e}"))?;

    let deadline = Instant::now() + Duration::from_secs(28);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("decisions API request timed out after 28s".into());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(15)),
            Err(e) => return Err(format!("wait curl: {e}")),
        }
    };

    let mut code_str = String::new();
    if let Some(mut out) = child.stdout.take() {
        let _ = out.read_to_string(&mut code_str);
    }
    let mut err_str = String::new();
    if let Some(mut err) = child.stderr.take() {
        let _ = err.read_to_string(&mut err_str);
    }
    let body = fs::read_to_string(&resp_path).unwrap_or_default();
    if !status.success() {
        return Err(format!("decisions curl failed ({status}): {} {}", err_str.trim(), body.trim()));
    }
    let http_code: u16 = code_str.trim().parse().unwrap_or(0);
    if !(200..300).contains(&http_code) {
        return Err(format!(
            "decisions API HTTP {http_code}: {}",
            body.chars().take(600).collect::<String>()
        ));
    }
    serde_json::from_str(&body).map_err(|e| format!("parse decisions JSON: {e}: {body}"))
}

/// Extract calibrated `P(Yes)` from OpenAI-compatible `/v1/chat/completions` `top_logprobs`.
pub fn parse_chat_yes_no_logprob(resp: &Value) -> Option<f64> {
    let top = resp
        .pointer("/choices/0/logprobs/content/0/top_logprobs")
        .and_then(Value::as_array)?;
    let mut yes_lp: Option<f64> = None;
    let mut no_lp: Option<f64> = None;
    for entry in top {
        let tok = entry.get("token").and_then(Value::as_str)?.trim().to_ascii_lowercase();
        let lp = entry.get("logprob").and_then(Value::as_f64)?;
        if matches!(tok.as_str(), "yes" | "true" | "y") {
            yes_lp = Some(yes_lp.map_or(lp, |prev| prev.max(lp)));
        } else if matches!(tok.as_str(), "no" | "false" | "n") {
            no_lp = Some(no_lp.map_or(lp, |prev| prev.max(lp)));
        }
    }
    match (yes_lp, no_lp) {
        (Some(y), Some(n)) => {
            let max_lp = y.max(n);
            let py = (y - max_lp).exp();
            let pn = (n - max_lp).exp();
            Some((py / (py + pn)).clamp(0.0, 1.0))
        }
        (Some(_), None) => Some(0.95),
        (None, Some(_)) => Some(0.05),
        (None, None) => None,
    }
}

fn evaluate_via_local_chat(
    url: &str,
    api_key: Option<&str>,
    model: &str,
    state: &[Value],
    has_compare: bool,
) -> Result<(Value, String, Option<Value>), String> {
    // 1. Calibrated single-token Yes/No logprob pass for defect_present
    let mut yn_content = state.to_vec();
    yn_content.push(json!({
        "type": "text",
        "text": "Does Image 2 visibly exhibit the specific terminal UI defect described in the candidate hypothesis (rather than normal terminal UI rendering)? Answer with a single token: Yes or No."
    }));
    let yn_payload = json!({
        "model": model,
        "messages": [{"role": "user", "content": yn_content}],
        "max_tokens": 1,
        "temperature": 0.0,
        "logprobs": true,
        "top_logprobs": 10,
    });
    let yn_resp = post_json_curl(url, api_key, &yn_payload)?;
    let logprob_noul = parse_chat_yes_no_logprob(&yn_resp);

    // 2. Structured JSON rubric pass for category, severity, and fallback probabilities
    let mut rubric_content = state.to_vec();
    rubric_content.push(json!({
        "type": "text",
        "text": concat!(
            "Evaluate Image 2 neutrally and reply ONLY with a JSON object matching:\n",
            "{\"defect_present\": <0.0..1.0>, \"app_defect_not_capture_noise\": <0.0..1.0>, ",
            "\"worse_than_reference\": <0.0..1.0>, ",
            "\"category\": \"border_or_alignment\"|\"clipping_or_overflow\"|\"menu_or_focus_stack\"|\"color_or_contrast\"|\"garbled_glyph_or_ansi\"|\"freeze_or_unresponsive\"|\"clean_no_defect\", ",
            "\"severity\": <0.0..3.0>}"
        )
    }));
    let rubric_payload = json!({
        "model": model,
        "messages": [{"role": "user", "content": rubric_content}],
        "max_tokens": 180,
        "temperature": 0.0,
        "response_format": { "type": "json_object" }
    });
    let rubric_resp = post_json_curl(url, api_key, &rubric_payload)?;
    let raw_text = rubric_resp
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .unwrap_or("{}");
    let parsed: Value = serde_json::from_str(raw_text.trim()).unwrap_or_else(|_| json!({}));

    let defect_noul = logprob_noul
        .or_else(|| parsed.get("defect_present").and_then(Value::as_f64))
        .unwrap_or(0.0)
        .clamp(0.0, 1.0);
    let app_noul = parsed
        .get("app_defect_not_capture_noise")
        .and_then(Value::as_f64)
        .unwrap_or(defect_noul)
        .clamp(0.0, 1.0);
    let cat = parsed
        .get("category")
        .and_then(Value::as_str)
        .unwrap_or(if defect_noul >= 0.5 { "border_or_alignment" } else { "clean_no_defect" });
    let sev = parsed
        .get("severity")
        .and_then(Value::as_f64)
        .unwrap_or(defect_noul * 2.5)
        .clamp(0.0, 3.0);

    let mut answers = json!({
        "defect_present": { "type": "noul", "noul": defect_noul, "logprob_calibrated": logprob_noul.is_some() },
        "app_defect_not_capture_noise": { "type": "noul", "noul": app_noul },
        "category": { "type": "choice", "choice": cat },
        "severity": { "type": "score", "score": sev },
    });
    if has_compare {
        let wp = parsed
            .get("worse_than_reference")
            .and_then(Value::as_f64)
            .unwrap_or(defect_noul)
            .clamp(0.0, 1.0);
        answers["worse_than_reference"] = json!({ "type": "noul", "noul": wp });
    }
    let resolved_model = rubric_resp
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or(model)
        .to_owned();
    Ok((answers, resolved_model, rubric_resp.get("usage").cloned()))
}

/// Crop clean regional evidence, submit to `liquid/d1.3-ultra` via `/api/alpha/decisions`, and persist bundle.
pub fn evaluate_canvas(
    canvas: &CleanCanvas,
    looked: Option<&Look>,
    input: &DecideInput,
) -> Result<DecideOutcome, String> {
    if input.claim.trim().is_empty() {
        return Err("claim must be non-empty".into());
    }
    let full_rect = [0, 0, canvas.rows.saturating_sub(1), canvas.cols.saturating_sub(1)];
    let region_cells = match &input.region {
        Some(r) => r.resolve(canvas.rows, canvas.cols, input.zones)?,
        None => full_rect,
    };
    let compare_cells = match &input.compare_region {
        Some(r) => Some(r.resolve(canvas.rows, canvas.cols, input.zones)?),
        None => None,
    };

    let region_img = render::crop_clean_region(
        &canvas.image,
        canvas.cols,
        canvas.rows,
        region_cells,
        Some(MIN_CROP_PX),
    );
    let compare_img = compare_cells.map(|rect| {
        render::crop_clean_region(&canvas.image, canvas.cols, canvas.rows, rect, Some(MIN_CROP_PX))
    });

    let full_png = encode_png(&canvas.image)?;
    let region_png = encode_png(&region_img)?;
    let compare_png = compare_img.as_ref().map(encode_png).transpose()?;

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let root_dir = input.bundle_dir.clone().unwrap_or_else(default_verdicts_dir);
    let bundle_dir = root_dir.join(format!("{ts}-{}", canvas.snapshot));
    fs::create_dir_all(&bundle_dir)
        .map_err(|e| format!("create verdict bundle dir {}: {e}", bundle_dir.display()))?;

    let full_path = bundle_dir.join("full_clean.png");
    let region_path = bundle_dir.join("region_clean.png");
    fs::write(&full_path, &full_png).map_err(|e| format!("write {}: {e}", full_path.display()))?;
    fs::write(&region_path, &region_png)
        .map_err(|e| format!("write {}: {e}", region_path.display()))?;

    let compare_path = if let Some(bytes) = &compare_png {
        let p = bundle_dir.join("compare_clean.png");
        fs::write(&p, bytes).map_err(|e| format!("write {}: {e}", p.display()))?;
        Some(p)
    } else {
        None
    };

    let overlay_path = if let Some(l) = looked.filter(|l| !l.png.is_empty()) {
        let p = bundle_dir.join("overlay.png");
        fs::write(&p, &l.png).map_err(|e| format!("write {}: {e}", p.display()))?;
        Some(p)
    } else {
        None
    };

    let mut context_lines = vec![
        format!("Source: {}", canvas.source_label),
        format!(
            "Target region cells (inclusive 0-based): rows {}..={}, cols {}..={}",
            region_cells[0], region_cells[2], region_cells[1], region_cells[3]
        ),
        format!("Candidate anomaly hypothesis to verify neutrally: {}", input.claim.trim()),
    ];
    if let Some(exp) = input.expected.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        context_lines.push(format!("Expected clean UI behavior: {exp}"));
    }
    if let Some(trace) = input
        .interaction_trace
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        context_lines.push(format!("Preceding interaction steps: {trace}"));
    }
    if let Some(cr) = compare_cells {
        context_lines.push(format!(
            "Reference comparison region cells (Image 3): rows {}..={}, cols {}..={}",
            cr[0], cr[2], cr[1], cr[3]
        ));
    }
    if let Some(scr) = &canvas.screen {
        let snippet = extract_screen_text(scr, region_cells);
        if !snippet.is_empty() {
            context_lines.push(format!("Target region extracted text:\n{snippet}"));
        }
    }
    context_lines.push(
        "Image 1 is the unannotated full terminal render. Image 2 is the unannotated zoomed crop of the target region."
            .into(),
    );
    if compare_png.is_some() {
        context_lines.push("Image 3 is the unannotated zoomed crop of the peer harness reference region.".into());
    }

    let b64 = base64::engine::general_purpose::STANDARD;
    let mut state = vec![
        json!(context_lines.join("\n")),
        json!({
            "type": "image_url",
            "image_url": { "url": format!("data:image/png;base64,{}", b64.encode(&full_png)) }
        }),
        json!({
            "type": "image_url",
            "image_url": { "url": format!("data:image/png;base64,{}", b64.encode(&region_png)) }
        }),
    ];
    if let Some(bytes) = &compare_png {
        state.push(json!({
            "type": "image_url",
            "image_url": { "url": format!("data:image/png;base64,{}", b64.encode(bytes)) }
        }));
    }

    let mut questions = serde_json::Map::new();
    questions.insert(
        "defect_present".into(),
        json!({
            "type": "noul",
            "instructions": "Does Image 2 (in the context of Image 1) visibly exhibit the specific terminal UI defect described in the candidate hypothesis, rather than normal/intended terminal UI rendering?",
            "criteria": {
                "true": "A genuine visual, layout, glyph, focus, clipping, or state defect matching the hypothesis is visible in Image 2",
                "false": "Image 2 shows normal, clean, or expected terminal UI rendering, or contradicts the hypothesis"
            }
        }),
    );
    questions.insert(
        "app_defect_not_capture_noise".into(),
        json!({
            "type": "noul",
            "instructions": "Is the observed state inside the TUI application itself rather than external split-divider chrome or a benign mid-typing frame?",
            "criteria": {
                "true": "Inside the TUI application's own rendering, layout, borders, overlays, or input handling",
                "false": "Merely a split border between terminals, empty idle state, or non-defect"
            }
        }),
    );
    if compare_png.is_some() {
        questions.insert(
            "worse_than_reference".into(),
            json!({
                "type": "noul",
                "instructions": "Comparing Image 2 (target harness) against Image 3 (peer reference harness), does Image 2 exhibit a rendering or interaction regression that Image 3 handles cleanly?",
                "criteria": {
                    "true": "Image 2 shows broken alignment, clipping, clutter, or stuck state not present in Image 3",
                    "false": "Image 2 is at least as clean and well-formed as Image 3"
                }
            }),
        );
    }
    questions.insert(
        "category".into(),
        json!({
            "type": "choice",
            "instructions": "Which terminal UI defect class best characterizes Image 2?",
            "criteria": {
                "border_or_alignment": "Disconnected box-drawing corners, misaligned columns, asymmetric margins, or broken frame geometry",
                "clipping_or_overflow": "Text overflowing bounds, truncated labels without ellipsis, or overlapping widgets",
                "menu_or_focus_stack": "Broken picker/menu state, wrong focus indicator, or stranded modal overlay",
                "color_or_contrast": "Illegible foreground/background contrast, unintended opaque slab, or leaked highlight",
                "garbled_glyph_or_ansi": "Raw leaked escape sequences, replacement characters, or broken wide-character cell alignment",
                "freeze_or_unresponsive": "Blank/corrupted viewport, vanished prompt, or dead UI after input",
                "clean_no_defect": "Clean terminal UI with no visible defect"
            }
        }),
    );
    questions.insert(
        "severity".into(),
        json!({
            "type": "score",
            "instructions": "How severe is any terminal UI defect visible in Image 2?",
            "criteria": [
                "Clean / expected TUI rendering with no defect",
                "Minor cosmetic spacing, alignment, or palette polish nit",
                "Clear UI bug (broken border join, clipped text, overlapped chrome, wrong menu/focus state)",
                "Severe UI failure (corrupted screen, raw ANSI leak, stuck/blank viewport)"
            ]
        }),
    );

    let (url, protocol) = resolve_endpoint_and_protocol(input.endpoint.as_deref());
    let model = input
        .model
        .clone()
        .or_else(|| std::env::var("TUISEE_DECIDER_MODEL").ok().filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| match protocol {
            DeciderProtocol::Decisions => DEFAULT_DECIDER_MODEL.to_owned(),
            DeciderProtocol::SystemOne => "LiquidAI/d1-2B-GGUF".to_owned(),
            DeciderProtocol::LocalChatCompletions => "local-vlm".to_owned(),
        });

    let (answers, resolved_model, usage) = match protocol {
        DeciderProtocol::Decisions => {
            let api_key = resolve_decisions_api_key()?;
            let payload = json!({
                "model": model,
                "state": state,
                "questions": questions,
            });
            let resp = post_json_curl(&url, Some(&api_key), &payload)?;
            let ans = resp
                .get("answers")
                .cloned()
                .ok_or_else(|| format!("decisions response missing 'answers': {resp}"))?;
            let rm = resp
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or(&model)
                .to_owned();
            (ans, rm, resp.get("usage").cloned())
        }
        DeciderProtocol::SystemOne => {
            let optional_key = std::env::var("LOCAL_DECIDER_API_KEY").ok();
            let mut images = vec![
                format!("data:image/png;base64,{}", b64.encode(&full_png)),
                format!("data:image/png;base64,{}", b64.encode(&region_png)),
            ];
            if let Some(bytes) = &compare_png {
                images.push(format!("data:image/png;base64,{}", b64.encode(bytes)));
            }
            let payload = json!({
                "state": context_lines.join("\n"),
                "images": images,
                "questions": questions,
            });
            let resp = post_json_curl(&url, optional_key.as_deref(), &payload)?;
            let ans = resp
                .get("answers")
                .or_else(|| resp.get("results"))
                .cloned()
                .ok_or_else(|| format!("systemone response missing 'answers': {resp}"))?;
            let rm = resp
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or(&model)
                .to_owned();
            (ans, rm, resp.get("usage").cloned())
        }
        DeciderProtocol::LocalChatCompletions => {
            let optional_key = std::env::var("LOCAL_DECIDER_API_KEY")
                .ok()
                .or_else(|| resolve_decisions_api_key().ok());
            // Convert plain string first state item into OpenAI multimodal text content part
            let mut chat_parts = Vec::with_capacity(state.len());
            for item in &state {
                if let Some(s) = item.as_str() {
                    chat_parts.push(json!({"type": "text", "text": s}));
                } else {
                    chat_parts.push(item.clone());
                }
            }
            evaluate_via_local_chat(
                &url,
                optional_key.as_deref(),
                &model,
                &chat_parts,
                compare_png.is_some(),
            )?
        }
    };

    let defect_prob = answers
        .get("defect_present")
        .and_then(|v| v.get("noul"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let app_prob = answers
        .get("app_defect_not_capture_noise")
        .and_then(|v| v.get("noul"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let worse_prob = answers
        .get("worse_than_reference")
        .and_then(|v| v.get("noul"))
        .and_then(Value::as_f64);
    let category = answers
        .get("category")
        .and_then(|v| v.get("choice"))
        .and_then(Value::as_str)
        .unwrap_or("clean_no_defect")
        .to_owned();
    let severity_score = answers
        .get("severity")
        .and_then(|v| v.get("score"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);

    let verdict = if defect_prob >= 0.72
        && app_prob >= 0.60
        && severity_score >= 1.25
        && category != "clean_no_defect"
    {
        "confirmed"
    } else if defect_prob >= 0.45 && severity_score >= 0.90 {
        "borderline"
    } else {
        "dismissed"
    }
    .to_owned();

    let outcome = DecideOutcome {
        verdict,
        defect_probability: defect_prob,
        app_defect_probability: app_prob,
        worse_than_reference_probability: worse_prob,
        category,
        severity_score,
        model: resolved_model,
        snapshot: canvas.snapshot.clone(),
        region_cells,
        compare_region_cells: compare_cells,
        bundle_dir: bundle_dir.clone(),
        full_clean_png: full_path,
        region_clean_png: region_path,
        compare_clean_png: compare_path,
        overlay_png: overlay_path,
        raw_answers: answers,
        usage,
    };

    let verdict_file = File::create(bundle_dir.join("verdict.json"))
        .map_err(|e| format!("create verdict.json: {e}"))?;
    serde_json::to_writer_pretty(
        verdict_file,
        &json!({
            "claim": input.claim,
            "expected": input.expected,
            "interaction_trace": input.interaction_trace,
            "outcome": &outcome,
        }),
    )
    .map_err(|e| format!("write verdict.json: {e}"))?;

    Ok(outcome)
}

pub fn format_outcome_text(o: &DecideOutcome) -> String {
    let mut s = format!(
        "verdict: {} (defect_noul={:.3}, app_noul={:.3}, severity={:.2}/3.00, category={})\nmodel: {} · snapshot: {} · region: r{}..{} c{}..{}\nbundle: {}\nregion_clean_png: {}",
        o.verdict,
        o.defect_probability,
        o.app_defect_probability,
        o.severity_score,
        o.category,
        o.model,
        o.snapshot,
        o.region_cells[0],
        o.region_cells[2],
        o.region_cells[1],
        o.region_cells[3],
        o.bundle_dir.display(),
        o.region_clean_png.display(),
    );
    if let Some(wp) = o.worse_than_reference_probability {
        s.push_str(&format!("\nworse_than_reference_noul: {wp:.3}"));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_crop_upscales_tiny_regions_above_decider_floor() {
        let full = RgbImage::from_pixel(880, 576, image::Rgb([18, 20, 26]));
        // 1 row x 8 cols -> 88x24 px raw, must integer-upscale >= (220, 140)
        let cropped = render::crop_clean_region(&full, 80, 24, [0, 0, 0, 7], Some(MIN_CROP_PX));
        assert!(cropped.width() >= MIN_CROP_PX.0, "width={}", cropped.width());
        assert!(cropped.height() >= MIN_CROP_PX.1, "height={}", cropped.height());
        assert_eq!(cropped.width() % 88, 0);
        assert_eq!(cropped.height() % 24, 0);
    }

    #[test]
    fn endpoint_detection_routes_openrouter_and_local_servers() {
        assert_eq!(
            resolve_endpoint_and_protocol(None),
            (DEFAULT_DECISIONS_URL.to_owned(), DeciderProtocol::Decisions)
        );
        assert_eq!(
            resolve_endpoint_and_protocol(Some("local")),
            (DEFAULT_LOCAL_URL.to_owned(), DeciderProtocol::LocalChatCompletions)
        );
        assert_eq!(
            resolve_endpoint_and_protocol(Some("http://127.0.0.1:8081")),
            ("http://127.0.0.1:8081/v1/systemone".to_owned(), DeciderProtocol::SystemOne)
        );
        assert_eq!(
            resolve_endpoint_and_protocol(Some("http://127.0.0.1:8081/v1/chat/completions")),
            ("http://127.0.0.1:8081/v1/chat/completions".to_owned(), DeciderProtocol::LocalChatCompletions)
        );
        assert_eq!(
            resolve_endpoint_and_protocol(Some("http://127.0.0.1:8081/api/alpha/decisions")),
            ("http://127.0.0.1:8081/api/alpha/decisions".to_owned(), DeciderProtocol::Decisions)
        );
        let mock = json!({
            "choices": [{
                "logprobs": {
                    "content": [{
                        "top_logprobs": [
                            {"token": "Yes", "logprob": -0.10536},
                            {"token": "No", "logprob": -2.30258}
                        ]
                    }]
                }
            }]
        });
        let p = parse_chat_yes_no_logprob(&mock).unwrap();
        assert!(p > 0.89 && p < 0.91, "p={p}");
    }
}
