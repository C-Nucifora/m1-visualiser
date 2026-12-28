// SPDX-License-Identifier: GPL-3.0-or-later
//! End-to-end evaluator trace and recorded log tests on synthetic inputs.

use assert_cmd::Command;
use m1_visualiser::model::GraphModel;
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

fn cli(dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_m1-visualiser"));
    command
        .current_dir(dir)
        .arg("--project")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/overlay/Project.m1prj"
        ))
        .args(["--out", "graph"]);
    command
}

fn graph(dir: &Path, args: &[&str]) -> Value {
    cli(dir)
        .args(args)
        .args(["--format", "json"])
        .assert()
        .success();
    let bytes = fs::read(dir.join("graph")).unwrap();
    let model: GraphModel = serde_json::from_slice(&bytes).unwrap();
    serde_json::to_value(model).unwrap()
}

const TRACE: &str = r#"{
  "trace_version": 2,
  "time": [0, 1, 2, 3],
  "channels": {
    "Root.Demo.Output": [null, 7, null, 0],
    "Demo.Speed": [true, false, "Idle, low", null],
    "Root.Unknown": [0, 1, 2, 3]
  },
  "channel_sources": {
    "Root.Demo.Output": [null, "external", null, "computed"],
    "Demo.Speed": ["external", "held_external", "held", null]
  }
}"#;

#[test]
fn exact_ticks_survive_json_csv_and_dot() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::write(dir.join("run.json"), TRACE).unwrap();
    let trace = ["--overlay-trace", "run.json"];
    let model = graph(dir, &trace);
    let overlay = &model["overlay"];
    let node = &overlay["nodes"]["Root.Demo.Output"];
    assert_eq!(
        node["series"],
        json!([null, {"num":7.0}, null, {"num":0.0}])
    );
    assert_eq!(node["sources"], json!([null, "external", null, "computed"]));
    assert_eq!(
        overlay["external"],
        json!(["Root.Demo.Output", "Root.Demo.Speed"])
    );
    assert_eq!(overlay["nodes"].as_object().unwrap().len(), 2);
    cli(dir)
        .args(trace)
        .args(["--format", "csv"])
        .assert()
        .success();
    let csv = fs::read_to_string(dir.join("graph")).unwrap();
    assert_eq!(
        csv,
        "time,Root.Demo.Output,Root.Demo.Speed\n0,,true\n1,7,false\n2,,\"Idle, low\"\n3,0,\n"
    );
    fs::write(dir.join("run.csv"), csv).unwrap();
    let roundtrip = graph(dir, &["--overlay-trace", "run.csv"]);
    for name in ["Root.Demo.Speed", "Root.Demo.Output"] {
        assert_eq!(
            roundtrip["overlay"]["nodes"][name]["series"],
            overlay["nodes"][name]["series"]
        );
    }
    for (tick, value) in [("0", ""), ("1", "\\\\n7"), ("2", ""), ("3", "\\\\n0")] {
        cli(dir)
            .args(trace)
            .args(["--format", "dot", "--at-time", tick])
            .assert()
            .success();
        let dot = fs::read_to_string(dir.join("graph")).unwrap();
        assert!(dot.contains(&format!("label=\"Output{value}\"")), "{dot}");
    }
}

#[test]
fn only_a_recorded_log_holds_after_the_first_sample() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::write(
        dir.join("run.csv"),
        "time,Root.Demo.Speed,Root.Demo.Output\n0,10,\n1,20,50\n2,30,\n",
    )
    .unwrap();
    for (arg, expected) in [
        ("--overlay-trace", json!([null, {"num":50.0}, null])),
        ("--overlay-log", json!([null, {"num":50.0}, {"num":50.0}])),
    ] {
        let model = graph(dir, &[arg, "run.csv"]);
        assert_eq!(
            model["overlay"]["nodes"]["Root.Demo.Output"]["series"],
            expected
        );
    }
}

#[test]
fn invalid_or_ambiguous_input_keeps_the_previous_graph() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::write(dir.join("graph"), "prior").unwrap();
    for (file, contents) in [
        (
            "t.json",
            r#"{"time":[0],"channels":{"Demo.Output":[0],"Demo.Output":[1]}}"#,
        ),
        ("t.json", r#"{"time":[0,1],"channels":{"Demo.Output":[7]}}"#),
        (
            "t.json",
            r#"{"time":[1],"channels":{"Demo.Output":[7],"Root.Demo.Output":[8]}}"#,
        ),
        (
            "t.json",
            r#"{"time":[0],"channels":{"Demo.Output":[7]},"channel_sources":{"Demo.Output":[null]}}"#,
        ),
        (
            "t.json",
            r#"{"time":[0],"channels":{"Demo.Output":[7]},"trace_version":3}"#,
        ),
        ("t.csv", "time,Demo.Output,Demo.Output\n0,1,2\n"),
        ("t.csv", "time,Demo.Output\n0,1\n0,2\n"),
        ("t.csv", "time,Demo.Output\nNaN,1\n"),
        ("t.csv", "time,Unknown\n0,1\n"),
        ("t.csv", "time,Demo.Output\n0,1,2\n"),
    ] {
        fs::write(dir.join(file), contents).unwrap();
        cli(dir).args(["--overlay-trace", file]).assert().failure();
        assert_eq!(fs::read_to_string(dir.join("graph")).unwrap(), "prior");
    }
    fs::write(dir.join("t.json"), TRACE).unwrap();
    fs::remove_file(dir.join("graph")).unwrap();
    fs::hard_link(dir.join("t.json"), dir.join("graph")).unwrap();
    cli(dir)
        .args(["--overlay-trace", "t.json"])
        .assert()
        .failure();
    assert_eq!(fs::read_to_string(dir.join("t.json")).unwrap(), TRACE);
}
