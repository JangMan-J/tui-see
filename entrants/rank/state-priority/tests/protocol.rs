use std::io::Write;
use std::process::{Command, Stdio};

use serde_json::{json, Value};

fn run(requests: &[Value]) -> (Vec<Value>, Vec<u8>) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_state-priority"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        for request in requests {
            writeln!(stdin, "{request}").unwrap();
        }
    }
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "entrant exited unsuccessfully");
    let lines: Vec<Value> = output
        .stdout
        .split(|b| *b == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_slice(line).unwrap())
        .collect();
    assert_eq!(lines.len(), requests.len(), "one response per request");
    (lines, output.stdout)
}

fn hello(stop: bool) -> Value {
    json!({"type":"hello","protocol":2,"slot":"rank","name":"state-priority",
        "params":{"stop_on_nonfit":stop},"seed":7,"extra":"ignored"})
}

#[test]
fn mandatory_reservation_and_infeasible_keyframes() {
    let items = json!([
        {"state":"other","text":"abcdefgh","rect":null},
        {"state":"current","text":"界","rect":[0,0,0,0]},
        {"state":"transient","text":"x"},
        {"state":"current","text":"é"},
        {"state":"other","text":"o","new_item_field":123},
        {"state":"motion","text":"m"}
    ]);
    let rank = json!({"type":"rank","keyframe":true,"budget_bytes":8,
        "items":items,"unknown_request_field":true});
    let impossible = json!({"type":"rank","keyframe":true,"budget_bytes":5,"items":items});
    let (skip, _) = run(&[hello(false), rank.clone(), impossible.clone()]);
    let (stop, _) = run(&[hello(true), rank, impossible]);
    assert_eq!(skip[0], json!({"type":"ready"}));
    assert_eq!(skip[1], json!({"type":"ranked","keep":[1,3,4]})); // 3 + 1 + 2 + 1 + 1 = 8
    assert_eq!(stop[1], json!({"type":"ranked","keep":[1,3]})); // 3 + 1 + 2 = 6
    for result in [&skip[2], &stop[2]] {
        assert_eq!(result["type"], "error");
        assert_eq!(
            result["message"],
            "mandatory keyframe content exceeds budget"
        );
    }
}

#[test]
fn diff_priority_and_stop_ablation_on_identical_requests() {
    let request = json!({"type":"rank","keyframe":false,"budget_bytes":9,"items":[
        {"state":"motion","text":"m"}, {"state":"current","text":"CC"},
        {"state":"gone","text":"g"}, {"state":"transient","text":"ttt"},
        {"state":"other","text":"abcdefghij"}, {"state":"other","text":"o"},
        {"state":"transient","text":"t"}, {"state":"gone","text":"é"}
    ]});
    let (skip, _) = run(&[hello(false), request.clone()]);
    let (stop, _) = run(&[hello(true), request]);
    assert_eq!(skip[1], json!({"type":"ranked","keep":[5,3,6,2]})); // 1 + 1 + 3 + 1 + 1 + 1 + 1 = 9
    assert_eq!(stop[1], json!({"type":"ranked","keep":[]}));
}

#[test]
fn empty_zero_exact_utf8_and_newline_boundaries() {
    let requests = [
        json!({"type":"rank","keyframe":false,"budget_bytes":0,"items":[]}),
        json!({"type":"rank","keyframe":false,"budget_bytes":0,"items":[
            {"state":"other","text":""},{"state":"other","text":""}]}),
        json!({"type":"rank","keyframe":false,"budget_bytes":8,"items":[
            {"state":"other","text":"a\nb"},{"state":"current","text":"🦀"}]}),
        json!({"type":"rank","keyframe":false,"budget_bytes":7,"items":[
            {"state":"other","text":"a\nb"},{"state":"current","text":"🦀"}]}),
        json!({"type":"rank","keyframe":false,"budget_bytes":2,"items":[
            {"state":"other","text":"oversized"},{"state":"current","text":"é"}]}),
    ];
    let mut input = vec![hello(false)];
    input.extend(requests);
    let (responses, _) = run(&input);
    assert_eq!(
        responses[1..],
        [
            json!({"type":"ranked","keep":[]}),
            json!({"type":"ranked","keep":[0]}),
            json!({"type":"ranked","keep":[0,1]}), // 3 + 1 + 4 = 8
            json!({"type":"ranked","keep":[0]}),
            json!({"type":"ranked","keep":[1]}),
        ]
    );
}

#[test]
fn missing_fields_reset_repetition_and_identical_subprocess_bytes() {
    let rank = json!({"type":"rank","keyframe":false,"budget_bytes":3,"items":[
        {"state":"current","text":"a"},{"state":"other","text":"b"},
        {"state":"gone","text":"c"}]});
    let requests = [
        json!({"type":"hello","protocol":2,"slot":"rank"}),
        json!({"type":"reset","reason":"start","t":0,"cols":1,"rows":1,"unknown":true}),
        json!({"type":"prime","frame":{"seq":0,"t":0,"extra":123}}),
        rank.clone(),
        rank.clone(),
        json!({"type":"reset","reason":"gap","t":10,"cols":1,"rows":1}),
        json!({"type":"prime","frame":{"seq":1,"t":10}}),
        rank,
        json!({"type":"rank","keyframe":false,"items":[]}),
        json!({"type":"rank","keyframe":false,"budget_bytes":4,"items":[{"text":"x"}]}),
        json!({"type":"rank","keyframe":false,"budget_bytes":4,"items":[{"state":"other"}]}),
        json!({"type":"rank","keyframe":false,"budget_bytes":4,"items":[{"state":"unknown","text":"x"}]}),
    ];
    let (responses, first_bytes) = run(&requests);
    let (_, second_bytes) = run(&requests);
    assert_eq!(first_bytes, second_bytes);
    assert_eq!(responses[0], json!({"type":"ready"}));
    for index in [1, 2, 5, 6] {
        assert_eq!(responses[index], json!({"type":"ok"}));
    }
    for index in [3, 4, 7] {
        assert_eq!(responses[index], json!({"type":"ranked","keep":[1,2]}));
    }
    for index in [8, 9, 10, 11] {
        assert_eq!(responses[index]["type"], "error");
    }
}
