use jing_sight::interact;

#[test]
fn rejects_invalid_input_before_resolving_or_dispatching_to_a_pane() {
    let down = vec!["Down".to_string()];
    let two = vec!["Down".to_string(), "Enter".to_string()];
    let large = "x".repeat(4097);
    for (keys, text, expected) in [
        (&down[..], Some(""), "not both"),
        (&two[..], None, "exactly one key"),
        (&[][..], None, "give one key"),
        (&[][..], Some(""), "cannot be empty"),
        (&[][..], Some("hello\n"), "control character"),
        (&[][..], Some(large.as_str()), "4096"),
    ] {
        let error = interact::input(Some("does-not-exist"), "terminal_0", keys, text).unwrap_err();
        assert!(error.contains(expected), "{error}");
    }
}

#[test]
fn rejects_invalid_wait_before_opening_a_subscription() {
    let large = "x".repeat(257);
    for (contains, timeout) in [("", 1), (large.as_str(), 1), ("ready", 0), ("ready", 10_001)] {
        let error = interact::wait(Some("does-not-exist"), "terminal_0", contains, timeout).unwrap_err();
        assert!(error.starts_with("contains") || error.starts_with("timeout_ms"), "{error}");
    }
}
