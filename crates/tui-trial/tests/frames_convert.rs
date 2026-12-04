use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::Value;

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("tuisee-convert-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn converts_saved_viewport_events_with_explicit_spacing() {
    let scratch = Scratch::new();
    let input = scratch.0.join("viewport.jsonl");
    let output = scratch.0.join("frames.ndjson");
    std::fs::write(&input, concat!(
        "{\"event\":\"connected\"}\n\n",
        "{\"event\":\"frame\",\"viewport\":[\"ABC\",\"DEF\"]}\n",
        "[\"XYZ\",\"DEF\"]\n"
    )).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_tui-trial"))
        .args(["frames", "--from-jsonl"]).arg(&input)
        .args(["--cols", "3", "--dt-ms", "125", "--name", "saved", "--out"]).arg(&output)
        .output().unwrap();
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    let data = std::fs::read_to_string(&output).unwrap();
    let lines: Vec<Value> = data.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0]["type"], "header");
    assert_eq!(lines[0]["name"], "saved");
    assert_eq!(lines[0]["cols"], 3);
    assert_eq!(lines[0]["rows"], 2);
    assert_eq!(lines[1]["seq"], 0);
    assert_eq!(lines[1]["t"], 0);
    assert_eq!(lines[2]["seq"], 1);
    assert_eq!(lines[2]["t"], 125_000_000);
    assert_eq!(lines[2]["cells"][0], serde_json::json!(["X", "Y", "Z"]));
}

#[test]
fn conversion_rejects_invalid_dimensions_and_spacing_before_writing() {
    let scratch = Scratch::new();
    let input = scratch.0.join("viewport.jsonl");
    let output = scratch.0.join("frames.ndjson");
    std::fs::write(&input, "{\"event\":\"frame\",\"viewport\":[\"x\"]}\n").unwrap();
    for extra in [vec!["--rows", "0"], vec!["--dt-ms", "0"], vec!["--dt-ms", "18446744073709551615"]] {
        let result = Command::new(env!("CARGO_BIN_EXE_tui-trial"))
            .args(["frames", "--from-jsonl"]).arg(&input)
            .args(["--cols", "1", "--out"]).arg(&output).args(&extra)
            .output().unwrap();
        assert!(!result.status.success(), "accepted {extra:?}");
        assert!(!output.exists(), "wrote output for invalid {extra:?}");
    }
}

#[test]
fn conversion_rejects_malformed_viewport_rows() {
    let scratch = Scratch::new();
    let input = scratch.0.join("viewport.jsonl");
    for data in ["{\"viewport\":42}", "{\"viewport\":[1]}", "[]"] {
        std::fs::write(&input, data).unwrap();
        let mut output = Vec::new();
        let options = tui_trial::frames::Convert { cols: 3, rows: None, dt_ns: 1, name: "test", note: "" };
        assert!(tui_trial::frames::convert_jsonl(&input, &mut output, &options).is_err());
        assert!(output.is_empty());
    }
}
