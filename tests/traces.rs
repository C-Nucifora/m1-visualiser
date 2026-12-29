// SPDX-License-Identifier: GPL-3.0-or-later
//! End-to-end evaluator trace and recorded log tests on synthetic inputs.

mod support;

use serde_json::json;
use std::fs;
use support::{cli, graph};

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
    for (tick, value) in [("0", ""), ("1", "\\n7"), ("2", ""), ("3", "\\n0")] {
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

#[test]
fn comparisons_keep_signed_changes_gaps_and_one_sided_channels() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::write(
        dir.join("before.csv"),
        "time,Demo.Output,Demo.Speed\n0,,false\n1,20,true\n2,5,\n",
    )
    .unwrap();
    fs::write(
        dir.join("now.csv"),
        "time,Demo.Output,Demo.Gain\n0,0,2\n1,10,2\n2,,2\n",
    )
    .unwrap();
    let args = [
        "--overlay-trace",
        "now.csv",
        "--compare-trace",
        "before.csv",
    ];
    let model = graph(dir, &args);
    let overlay = &model["overlay"];
    assert_eq!(
        overlay["changed"],
        json!(["Root.Demo.Gain", "Root.Demo.Output", "Root.Demo.Speed"])
    );
    let output = &overlay["nodes"]["Root.Demo.Output"];
    assert_eq!(output["baseline"], json!([null, {"num":20.0}, {"num":5.0}]));
    assert_eq!(output["delta"], json!([null, -10.0, null]));
    assert_eq!(output["max_abs_delta"], 10.0);
    assert_eq!(
        overlay["nodes"]["Root.Demo.Speed"]["series"],
        json!([null, null, null])
    );
    assert_eq!(
        overlay["nodes"]["Root.Demo.Gain"]["baseline"],
        json!([null, null, null])
    );
    cli(dir)
        .args(args)
        .args(["--format", "csv"])
        .assert()
        .success();
    let csv = fs::read_to_string(dir.join("graph")).unwrap();
    assert!(csv.contains("Root.Demo.Output before,Root.Demo.Output after,Root.Demo.Output delta"));
    assert!(csv.contains("\n1,,2,,20,10,-10,true,,\n"), "{csv}");
    cli(dir)
        .args(args)
        .args(["--format", "dot", "--at-time", "1"])
        .assert()
        .success();
    let dot = fs::read_to_string(dir.join("graph")).unwrap();
    assert!(dot.contains("20 → 10 (Δ -10)"), "{dot}");
    assert!(dot.contains("true → —"), "{dot}");
    let same = graph(
        dir,
        &["--overlay-trace", "now.csv", "--compare-trace", "now.csv"],
    );
    assert_eq!(same["overlay"]["changed"], json!([]));
}

#[test]
fn fixed_time_uses_the_nearest_reference_tick_independently_of_start_time() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::write(dir.join("now.csv"), "time,Demo.Output\n0,7\n1,8\n2,9\n").unwrap();
    fs::write(dir.join("old.csv"), "time,Demo.Output\n0,100\n10,110\n").unwrap();
    let same = graph(
        dir,
        &[
            "--overlay-trace",
            "now.csv",
            "--compare-time",
            "0.5",
            "--at-time",
            "0.9",
        ],
    );
    assert_eq!(same["overlay"]["reference_time"], 0.0);
    assert_eq!(same["overlay"]["start_tick"], 1);
    assert_eq!(
        same["overlay"]["nodes"]["Root.Demo.Output"]["delta"],
        json!([0.0, 1.0, 2.0])
    );
    let args = ["--overlay-trace", "now.csv", "--compare-trace", "old.csv"];
    cli(dir).args(args).assert().failure();
    let model = graph(dir, &[&args[..], &["--compare-time", "9"]].concat());
    assert_eq!(model["overlay"]["reference_time"], 10.0);
    assert_eq!(
        model["overlay"]["nodes"]["Root.Demo.Output"]["delta"],
        json!([-103.0, -102.0, -101.0])
    );
    fs::remove_file(dir.join("graph")).unwrap();
    fs::hard_link(dir.join("old.csv"), dir.join("graph")).unwrap();
    cli(dir)
        .args(args)
        .args(["--compare-time", "9"])
        .assert()
        .failure();
}

#[test]
fn calibration_comparison_reruns_the_same_scenario() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let old = include_str!("fixtures/overlay/parameters.m1cfg").replace("2.5", "1.25");
    fs::write(dir.join("old.m1cfg"), old).unwrap();
    fs::write(
        dir.join("run.toml"),
        r#"
mode = "function"
target = "Demo.Update"
duration_s = 0.03
base_rate_hz = 100.0
[[inputs]]
channel = "Root.Demo.Speed"
const = 20.0
"#,
    )
    .unwrap();
    let args = [
        "--overlay-scenario",
        "run.toml",
        "--compare-config",
        "old.m1cfg",
    ];
    let model = graph(dir, &args);
    assert_eq!(model["overlay"]["changed"], json!(["Root.Demo.Output"]));
    let node = &model["overlay"]["nodes"]["Root.Demo.Output"];
    assert_eq!(node["baseline"][0]["num"], 25.0);
    assert_eq!(node["series"][0]["num"], 50.0);
    assert_eq!(node["delta"], json!([25.0, 25.0, 25.0]));
    fs::remove_file(dir.join("graph")).unwrap();
    fs::hard_link(dir.join("old.m1cfg"), dir.join("graph")).unwrap();
    cli(dir).args(args).assert().failure();
}

#[test]
fn invalid_combinations_do_not_write_anything() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::write(dir.join("run.json"), TRACE).unwrap();
    fs::write(
        dir.join("run.csv"),
        "time,Root.Demo.Speed,Root.Demo.Output\n0,10,25\n1,20,50\n",
    )
    .unwrap();
    for args in [
        &["--compare-time", "0"][..],
        &["--compare-trace", "run.json"],
        &["--overlay-trace", "run.json", "--compare-time", "NaN"],
        &["--overlay-trace", "run.json", "--at-time", "inf"],
        &[
            "--overlay-trace",
            "run.json",
            "--compare-config",
            "run.json",
        ],
        &[
            "--overlay-log",
            "run.csv",
            "--override",
            "Root.Demo.Speed=20.0",
            "--compare-trace",
            "run.json",
        ],
        &["--overlay-log", "run.csv", "--overlay-trace", "run.json"],
        &["--format", "csv"],
    ] {
        cli(dir).args(args).assert().failure();
        assert!(!dir.join("graph").exists());
    }
}

#[test]
fn live_binary32_values_match_their_saved_decimal_representation() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::write(
        dir.join("run.toml"),
        include_str!("fixtures/overlay/scenario.toml").replace("const = 20.0", "const = 0.1"),
    )
    .unwrap();
    fs::write(
        dir.join("saved.json"),
        r#"{
        "time": [0,0.01,0.02],
        "channels": {
            "Root.Demo.Output": [0.25,0.25,0.25],
            "Root.Demo.Speed": [0.1,0.1,0.1],
            "Root.Demo.Gain": [2.5,2.5,2.5]
        }
    }"#,
    )
    .unwrap();
    let model = graph(
        dir,
        &[
            "--overlay-scenario",
            "run.toml",
            "--compare-trace",
            "saved.json",
        ],
    );
    assert_eq!(model["overlay"]["changed"], json!([]));
}

#[test]
fn the_bundled_evaluator_must_not_silently_drop_virtual_hardware() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    for (file, source) in [
        (
            "sensor.toml",
            r#"
mode = "function"
target = "Demo.Update"
duration_s = 0.02
base_rate_hz = 100.0
[[inputs]]
channel = "Root.Demo.Speed"
const = 20.0
[[simulation.sensors]]
channel = "Root.Demo.Speed"
bias = 10.0
"#,
        ),
        (
            "sensor.json",
            r#"{
            "mode":"function", "target":"Demo.Update", "base_rate_hz":100, "duration_s":0.02,
            "inputs":[{"channel":"Root.Demo.Speed","const":20.0}],
            "simulation":{"sensors":[{"channel":"Root.Demo.Speed","bias":10.0}]}
        }"#,
        ),
    ] {
        fs::write(dir.join(file), source).unwrap();
        let command = cli(dir)
            .args(["--overlay-scenario", file])
            .assert()
            .failure();
        assert!(String::from_utf8_lossy(&command.get_output().stderr).contains("--overlay-trace"));
        assert!(!dir.join("graph").exists());
    }
}
