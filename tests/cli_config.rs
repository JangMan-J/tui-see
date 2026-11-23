use std::path::Path;
use std::process::Command;

use serde_json::Value;

fn tuisee() -> Command {
    Command::new(env!("CARGO_BIN_EXE_tuisee"))
}

#[test]
fn mcp_flag_prints_a_standalone_client_configuration() {
    let output = tuisee().arg("--mcp").output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(output.stderr.is_empty());
    let config: Value = serde_json::from_slice(&output.stdout).unwrap();
    let server = &config["mcpServers"]["tuisee"];
    let command = Path::new(server["command"].as_str().unwrap());
    assert!(command.is_absolute());
    assert_eq!(command.canonicalize().unwrap(), Path::new(env!("CARGO_BIN_EXE_tuisee")).canonicalize().unwrap());
    assert_eq!(server["args"], serde_json::json!(["mcp"]));
    assert_eq!(config["mcpServers"].as_object().unwrap().len(), 1);
}

#[test]
fn config_flag_is_distinct_from_server_command_and_other_operations() {
    for args in [
        vec!["--mcp", "look", "--image", "unused.png", "--cols", "80", "--rows", "24"],
        vec!["--mcp", "mcp"],
        vec!["look", "--image", "unused.png", "--cols", "80", "--rows", "24", "--mcp"],
    ] {
        let output = tuisee().args(&args).output().unwrap();
        assert!(!output.status.success(), "accepted {args:?}");
        assert!(output.stdout.is_empty(), "config or operation ran for {args:?}");
    }
    assert!(!tuisee().output().unwrap().status.success());
    let help = tuisee().arg("--help").output().unwrap();
    assert!(help.status.success());
    let help = String::from_utf8(help.stdout).unwrap();
    assert!(help.contains("--mcp"));
    assert!(help.contains("Run the MCP server on stdio"));
    for removed in ["answer-modal", "session-watch", "Compact NDJSON summaries", "Zellij", "panes", "steer", "guard", "act-at"] {
        assert!(!help.contains(removed), "application-specific command remains: {removed}");
    }
}

#[test]
fn removed_backend_commands_are_not_accepted() {
    for command in ["panes", "grid", "delta", "input", "wait", "watch", "steer", "guard", "act-at"] {
        let output = tuisee().arg(command).output().unwrap();
        assert!(!output.status.success(), "accepted removed command {command}");
        assert!(output.stdout.is_empty());
    }
    let output = tuisee().args(["frames", "--help"]).output().unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    assert!(help.contains("--from-jsonl"));
    assert!(!help.contains("zellij"));
    assert!(!help.contains("--record"));
}
