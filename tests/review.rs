// SPDX-License-Identifier: GPL-3.0-or-later
//! Private CI reports annotate only the project explicitly selected by the user.

mod support;

use serde_json::json;
use std::fs;
use support::{cli, graph};

const FAILURE: &str = r#"{
  "version": 1, "kind": "regression", "case": "Limit </script><b>", "case_index": 1,
  "project": "private-marker/Project.m1prj", "scenario": "private-marker/test.toml",
  "config": "private-marker/parameters.m1cfg", "suite": "private-marker/suite.toml",
  "tick": 1, "channel": "Demo.Output", "expected": 40, "actual": 45,
  "details": "private-marker details", "future": {"extra": "private-marker"}
}"#;

const IMPACT: &str = r#"{
  "version": 1,
  "changes": [{
    "change": "modified", "section": "parameters", "path": "Demo.Gain",
    "site": "private-marker", "field": "value", "before": 2, "after": 2.25
  }],
  "affected": {
    "channels": ["Root.Demo.Output"], "functions": ["Demo.Update"], "groups": ["Demo"]
  },
  "observed": {
    "channels": [{
      "path": "Demo.Output", "first_tick": 1, "before": 40, "after": 45,
      "changed_ticks": 2, "other": "private-marker"
    }]
  },
  "debug": "private-marker"
}"#;

fn reports() -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::write(dir.join("failure.json"), FAILURE).unwrap();
    fs::write(dir.join("impact.json"), IMPACT).unwrap();
    fs::write(dir.join("run.csv"), "time,Demo.Output\n0,0\n1,45\n2,45\n").unwrap();
    temp
}

const REVIEW: &[&str] = &[
    "--overlay-trace",
    "run.csv",
    "--failure",
    "failure.json",
    "--impact",
    "impact.json",
];

#[test]
fn only_review_fields_survive_and_the_failure_sets_the_initial_tick() {
    let temp = reports();
    let dir = temp.path();
    let model = graph(dir, REVIEW);
    let failure = &model["failure"];
    assert_eq!(failure["channel"], "Root.Demo.Output");
    assert_eq!(failure["expected"], 40);
    assert_eq!(failure["actual"], 45);
    assert_eq!(model["overlay"]["start_tick"], 1);
    assert_eq!(model["impact"]["changes"][0]["path"], "Root.Demo.Gain");
    assert_eq!(
        model["impact"]["affected"]["functions"],
        json!(["Root.Demo.Update"])
    );
    assert_eq!(model["impact"]["observed"]["channels"][0]["first_tick"], 1);
    assert!(
        !fs::read_to_string(dir.join("graph"))
            .unwrap()
            .contains("private-marker")
    );
    let explicit = graph(dir, &[REVIEW, &["--at-time", "0"]].concat());
    assert_eq!(explicit["overlay"]["start_tick"], 0);
    cli(dir).args(REVIEW).assert().success();
    let html = fs::read_to_string(dir.join("graph")).unwrap();
    assert!(!html.contains("private-marker"));
    assert!(!html.contains("Limit </script>"));
    assert!(html.contains(r#"Limit \u003c/script\u003e"#));
}

#[test]
fn impact_sites_accept_missing_coordinates_and_keep_private_metadata_out() {
    let temp = reports();
    let dir = temp.path();
    let mut impact: serde_json::Value = serde_json::from_str(IMPACT).unwrap();
    impact["changes"] = json!([
        {"change": "changed", "section": "project", "path": "Project"},
        {"change": "changed", "section": "calibration", "path": "Demo.Gain", "site": null},
        {"change": "changed", "section": "calibration", "path": "Demo.Map",
            "field": "Body.Value", "site": [0, 1, 2], "after": "</script><b>&"}
    ]);
    fs::write(dir.join("impact.json"), impact.to_string()).unwrap();
    let args = ["--impact", "impact.json"];
    let model = graph(dir, &args);
    let edits = &model["impact"]["changes"];
    assert!(edits[0].get("site").is_none());
    assert!(edits[1].get("site").is_none());
    assert_eq!(edits[2]["site"], json!([0, 1, 2]));
    cli(dir).args(args).assert().success();
    let html = fs::read_to_string(dir.join("graph")).unwrap();
    assert!(!html.contains("</script><b>&"));
    assert!(html.contains(r#"\u003c/script\u003e\u003cb\u003e\u0026"#));
    for invalid in [
        json!([1, 2]),
        json!([-1, 0, 0]),
        json!(["private-marker", 0, 0]),
    ] {
        impact["changes"][2]["site"] = invalid;
        fs::write(dir.join("impact.json"), impact.to_string()).unwrap();
        let failure = cli(dir).args(args).assert().failure();
        assert!(!String::from_utf8_lossy(&failure.get_output().stderr).contains("private-marker"));
    }
    assert_eq!(fs::read_to_string(dir.join("graph")).unwrap(), html);
}

#[test]
fn dot_calls_out_failed_and_affected_nodes_and_observed_samples() {
    let temp = reports();
    let dir = temp.path();
    cli(dir)
        .args(REVIEW)
        .args(["--format", "dot"])
        .assert()
        .success();
    let dot = fs::read_to_string(dir.join("graph")).unwrap();
    assert!(dot.contains("tick 1 · expected 40 · got 45"));
    assert!(
        dot.contains(r#"label="Output\n45\nFailed", shape=ellipse, color=firebrick, penwidth=3"#)
    );
    assert!(dot.contains(r#"label="Update\nAffected", shape=component, color=darkorange3"#));
    assert!(dot.contains("color=darkorange3; penwidth=3;"));
    assert!(!dot.contains("private-marker"));
    cli(dir)
        .args(["--impact", "impact.json", "--format", "dot"])
        .assert()
        .success();
    let impact = fs::read_to_string(dir.join("graph")).unwrap();
    assert!(impact.contains(r#"label="Output\nTick 1 · 40 → 45"#));
    assert!(impact.contains("color=purple, penwidth=3"));
}

#[test]
fn channel_less_failures_and_static_impacts_work_without_a_trace() {
    let temp = reports();
    let dir = temp.path();
    fs::write(
        dir.join("can.json"),
        r#"{
        "version":1,"kind":"can","case_index":1,"case":"Byte mismatch",
        "expected":[1,0],"actual":null
    }"#,
    )
    .unwrap();
    let mut impact: serde_json::Value = serde_json::from_str(IMPACT).unwrap();
    impact.as_object_mut().unwrap().remove("observed");
    fs::write(dir.join("impact.json"), impact.to_string()).unwrap();
    let model = graph(dir, &["--failure", "can.json", "--impact", "impact.json"]);
    assert!(model.get("overlay").is_none());
    assert_eq!(model["failure"]["expected"], json!([1, 0]));
    assert!(model["failure"].get("actual").unwrap().is_null());
    assert!(model["failure"].get("tick").is_none());
    assert!(model["impact"].get("observed").is_none());
}

#[test]
fn aliases_bad_versions_and_unavailable_ticks_do_not_replace_output() {
    for file in ["failure.json", "impact.json"] {
        let temp = reports();
        let dir = temp.path();
        let prior = fs::read(dir.join(file)).unwrap();
        fs::hard_link(dir.join(file), dir.join("graph")).unwrap();
        cli(dir).args(REVIEW).assert().failure();
        assert_eq!(fs::read(dir.join("graph")).unwrap(), prior);
    }
    let temp = reports();
    let dir = temp.path();
    fs::write(dir.join("graph"), "prior").unwrap();
    cli(dir)
        .args(REVIEW)
        .args(["--format", "csv"])
        .assert()
        .failure();
    for invalid in [
        FAILURE.replace(r#""tick": 1"#, r#""tick": 3"#),
        FAILURE.replace(r#""version": 1"#, r#""version": 2"#),
        FAILURE.replace(r#""tick": 1"#, r#""tick": -1"#),
    ] {
        fs::write(dir.join("failure.json"), invalid).unwrap();
        cli(dir).args(REVIEW).assert().failure();
    }
    fs::write(dir.join("failure.json"), FAILURE).unwrap();
    fs::write(
        dir.join("impact.json"),
        IMPACT.replace(r#""version": 1"#, r#""version": 2"#),
    )
    .unwrap();
    cli(dir).args(REVIEW).assert().failure();
    assert_eq!(fs::read_to_string(dir.join("graph")).unwrap(), "prior");
}

#[cfg(unix)]
#[test]
fn annotated_output_is_owner_only_even_when_replacing_shared_files() {
    use std::os::unix::fs::PermissionsExt;
    let temp = reports();
    let dir = temp.path();
    let output = dir.join("graph");
    for existing in [false, true] {
        if existing {
            fs::set_permissions(&output, fs::Permissions::from_mode(0o664)).unwrap();
        }
        cli(dir).args(REVIEW).assert().success();
        assert_eq!(
            fs::metadata(&output).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[test]
fn report_limits_mark_the_channel_even_without_a_separate_failure_report() {
    let temp = reports();
    let dir = temp.path();
    let mut impact: serde_json::Value = serde_json::from_str(IMPACT).unwrap();
    impact["observed"]["violations"] = json!([
        {"path":"Demo.Output","tick":1,"rule":"max_abs_delta","extra":"private-marker"}
    ]);
    fs::write(dir.join("impact.json"), impact.to_string()).unwrap();
    cli(dir)
        .args(["--impact", "impact.json", "--format", "dot"])
        .assert()
        .success();
    let dot = fs::read_to_string(dir.join("graph")).unwrap();
    assert!(dot.contains(
        r#"label="Output\nFailed max_abs_delta · tick 1", shape=ellipse, color=firebrick"#
    ));
    assert!(!dot.contains("private-marker"));
}
