// SPDX-License-Identifier: GPL-3.0-or-later
//! Read the review fields of version 1 CI reports. A report supplies data
//! only. Embedded project, suite, scenario and calibration paths are ignored.

use crate::model::GraphModel;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Path;

/// The first failing check. CAN and suite-level failures may lack a channel
/// or a tick. Missing fields are distinct from explicit JSON nulls.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Failure {
    pub version: u64,
    pub kind: String,
    pub case: String,
    pub case_index: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tick: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub expected: Option<Value>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub actual: Option<Value>,
}

fn present<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(d).map(Some)
}

/// A project or calibration edit. Omit source locations and unrecognised
/// metadata from the generated graph.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Change {
    pub path: String,
    pub change: String,
    pub section: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    /// Zero-based X, Y and Z coordinates of a calibration table cell.
    #[serde(
        default,
        deserialize_with = "table_site",
        skip_serializing_if = "Option::is_none"
    )]
    pub site: Option<[usize; 3]>,
    #[serde(default)]
    pub before: Value,
    #[serde(default)]
    pub after: Value,
}

fn table_site<'de, D: Deserializer<'de>>(d: D) -> Result<Option<[usize; 3]>, D::Error> {
    let site = Value::deserialize(d)?;
    // A free-form site can contain a private source location. Keep only
    // coordinate triples and reject malformed arrays instead of truncating them.
    if !site.is_array() {
        return Ok(None);
    }
    serde_json::from_value(site).map_err(serde::de::Error::custom)
}

/// Paths identified through static dependencies.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Affected {
    pub channels: BTreeSet<String>,
    pub functions: BTreeSet<String>,
    pub groups: BTreeSet<String>,
}

/// The first differing tick, both samples and the total number of ticks
/// on which this channel differed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChannelChange {
    pub path: String,
    pub first_tick: usize,
    pub before: Value,
    pub after: Value,
    pub changed_ticks: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before_source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after_source: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Violation {
    pub rule: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tick: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Observed {
    pub channels: Vec<ChannelChange>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub same_time_grid: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<Violation>,
}

/// Static impact and optional run evidence from a historical comparison.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Impact {
    pub version: u64,
    pub changes: Vec<Change>,
    pub affected: Affected,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed: Option<Observed>,
}

impl Impact {
    pub(crate) fn affected_paths(&self) -> impl Iterator<Item = &String> {
        self.affected
            .channels
            .iter()
            .chain(&self.affected.functions)
            .chain(&self.affected.groups)
            .chain(self.changes.iter().map(|change| &change.path))
    }

    pub(crate) fn observations(&self) -> impl Iterator<Item = &ChannelChange> {
        self.observed.iter().flat_map(|observed| &observed.channels)
    }
}

fn read<T: DeserializeOwned>(path: &Path) -> Result<T, String> {
    let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    // Parser errors can include a raw value from the report.
    serde_json::from_slice(&data).map_err(|e| {
        format!(
            "{}: invalid review data at line {}, column {}",
            path.display(),
            e.line(),
            e.column()
        )
    })
}

/// Annotate the selected graph without loading any path named by a report.
/// A failure normally opens on its exact tick. An explicit selection wins.
pub fn attach(
    model: &mut GraphModel,
    failure: Option<&Path>,
    impact: Option<&Path>,
    explicit_time: bool,
) -> Result<(), String> {
    let ids: BTreeSet<_> = model.nodes.iter().map(|node| node.id.as_str()).collect();
    let resolve = |path: String| {
        if ids.contains(path.as_str()) || path.starts_with("Root.") {
            return path;
        }
        let full = format!("Root.{path}");
        if ids.contains(full.as_str()) {
            full
        } else {
            path
        }
    };
    if let Some(path) = failure {
        let mut report: Failure = read(path)?;
        if report.version != 1 {
            return Err(format!("unsupported failure version {}", report.version));
        }
        if report.kind.trim().is_empty() || report.case.trim().is_empty() {
            return Err("a failure needs a kind and case name".into());
        }
        report.channel = report.channel.map(resolve);
        if let (Some(tick), Some(overlay)) = (report.tick, &mut model.overlay) {
            if tick >= overlay.time.len() {
                return Err(format!("failure tick {tick} is outside the selected trace"));
            }
            if !explicit_time {
                overlay.start_tick = Some(tick);
            }
        }
        model.failure = Some(report);
    }
    if let Some(path) = impact {
        let mut report: Impact = read(path)?;
        if report.version != 1 {
            return Err(format!("unsupported impact version {}", report.version));
        }
        for paths in [
            &mut report.affected.channels,
            &mut report.affected.functions,
            &mut report.affected.groups,
        ] {
            *paths = std::mem::take(paths).into_iter().map(resolve).collect();
        }
        for change in &mut report.changes {
            change.path = resolve(std::mem::take(&mut change.path));
        }
        if let Some(observed) = &mut report.observed {
            for issue in &mut observed.violations {
                issue.path = issue.path.take().map(resolve);
            }
            for change in &mut observed.channels {
                change.path = resolve(std::mem::take(&mut change.path));
            }
        }
        model.impact = Some(report);
    }
    Ok(())
}
