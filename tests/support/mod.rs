// SPDX-License-Identifier: GPL-3.0-or-later
use assert_cmd::Command;
use m1_visualiser::model::GraphModel;
use serde_json::Value;
use std::fs;
use std::path::Path;

pub fn cli(dir: &Path) -> Command {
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

pub fn graph(dir: &Path, args: &[&str]) -> Value {
    cli(dir)
        .args(args)
        .args(["--format", "json"])
        .assert()
        .success();
    let bytes = fs::read(dir.join("graph")).unwrap();
    let model: GraphModel = serde_json::from_slice(&bytes).unwrap();
    serde_json::to_value(model).unwrap()
}
