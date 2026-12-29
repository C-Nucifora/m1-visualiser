// SPDX-License-Identifier: GPL-3.0-or-later
//! Read evaluator traces and export aligned overlay CSV. A trace has one
//! position per tick. A blank in a recorded log has different semantics.

use crate::model::{GraphNode, NodeOverlay, Overlay, OverlayCell, OverlayKind, Source};
use serde::de::{Error, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[derive(Deserialize)]
#[serde(untagged)]
enum Sample {
    Number(f64),
    Bool(bool),
    Text(String),
    Missing,
}

impl From<Sample> for OverlayCell {
    fn from(sample: Sample) -> Self {
        match sample {
            Sample::Number(n) if n.is_finite() => Self::Num(n),
            Sample::Bool(b) => Self::Bool(b),
            Sample::Text(s) => Self::Str(s),
            Sample::Number(_) | Sample::Missing => Self::Missing,
        }
    }
}

#[derive(Default, Deserialize)]
struct Trace {
    trace_version: Option<u64>,
    time: Vec<f64>,
    #[serde(deserialize_with = "unique_columns")]
    channels: BTreeMap<String, Vec<Sample>>,
    #[serde(default)]
    external: BTreeSet<String>,
    #[serde(default, deserialize_with = "unique_columns")]
    channel_sources: BTreeMap<String, Vec<Option<Source>>>,
}

// A derived BTreeMap would silently replace a repeated JSON channel.
fn unique_columns<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, T>, D::Error> {
    struct Columns<T>(std::marker::PhantomData<T>);

    impl<'de, T: Deserialize<'de>> Visitor<'de> for Columns<T> {
        type Value = BTreeMap<String, T>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an object with unique channel names")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut input: A) -> Result<Self::Value, A::Error> {
            let mut columns = BTreeMap::new();
            while let Some((name, values)) = input.next_entry::<String, T>()? {
                if name.trim().is_empty() || columns.contains_key(&name) {
                    return Err(A::Error::custom(format!(
                        "empty or duplicate JSON column {name:?}"
                    )));
                }
                columns.insert(name, values);
            }
            Ok(columns)
        }
    }
    deserializer.deserialize_map(Columns(std::marker::PhantomData))
}

/// Read a time-first CSV or an evaluator JSON trace, joining canonical
/// channel paths to project nodes. Never infer a short column's start time.
pub fn load(path: &Path, nodes: &[GraphNode]) -> Result<Overlay, String> {
    let raw = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let extension = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let trace = match extension.to_ascii_lowercase().as_str() {
        "csv" => read_csv(&raw),
        "json" => serde_json::from_slice(&raw).map_err(|e| e.to_string()),
        _ => Err("expected a .json or .csv trace".into()),
    };
    trace
        .and_then(|trace| trace.overlay(nodes))
        .map_err(|e| format!("{}: {e}", path.display()))
}

impl Trace {
    fn overlay(mut self, nodes: &[GraphNode]) -> Result<Overlay, String> {
        if let Some(version) = self.trace_version
            && !matches!(version, 1 | 2)
        {
            return Err(format!("unsupported trace_version {version}"));
        }
        if self.time.is_empty()
            || self.time.iter().any(|t| !t.is_finite())
            || self.time.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err("trace time must be nonempty, finite and strictly increasing".into());
        }
        if let Some(name) = self
            .channel_sources
            .keys()
            .find(|key| !self.channels.contains_key(*key))
        {
            return Err(format!("channel_sources contains unknown channel {name}"));
        }
        let ids: BTreeSet<_> = nodes.iter().map(|node| node.id.as_str()).collect();
        let mut matched = BTreeMap::new();
        let mut external = BTreeSet::new();
        for (name, samples) in self.channels {
            if samples.len() != self.time.len() {
                return Err(format!(
                    "{name} has {} samples for {} ticks. Export an aligned trace with explicit gaps",
                    samples.len(),
                    self.time.len()
                ));
            }
            let sources = self.channel_sources.remove(&name);
            if let Some(sources) = &sources
                && (sources.len() != samples.len()
                    || sources.iter().zip(&samples).any(|(source, sample)| {
                        source.is_none() && !matches!(sample, Sample::Missing)
                    }))
            {
                return Err(format!("{name} has misaligned channel_sources"));
            }
            let Some(id) = ids
                .get(name.as_str())
                .or_else(|| ids.get(format!("Root.{name}").as_str()))
            else {
                continue;
            };
            if self.external.contains(&name)
                || sources.as_ref().is_some_and(|s| {
                    s.iter().any(|source| {
                        matches!(source, Some(Source::External | Source::HeldExternal))
                    })
                })
            {
                external.insert((*id).to_owned());
            }
            let mut node =
                NodeOverlay::values(samples.into_iter().map(OverlayCell::from).collect());
            node.sources = sources;
            if matched.insert((*id).to_owned(), node).is_some() {
                return Err(format!("multiple columns match {id}"));
            }
        }
        if matched.is_empty() {
            return Err("no trace channels matched the project's node paths".into());
        }
        Ok(Overlay {
            kind: OverlayKind::Value,
            time: self.time,
            nodes: matched,
            external,
            changed: Vec::new(),
            eps: None,
            reference_time: None,
            start_tick: None,
        })
    }
}

fn read_csv(raw: &[u8]) -> Result<Trace, String> {
    let mut reader = csv::Reader::from_reader(raw);
    let header = reader.headers().map_err(|e| e.to_string())?;
    if header.len() < 2 || !header[0].trim().eq_ignore_ascii_case("time") {
        return Err("expected time followed by channel names".into());
    }
    let names: Vec<_> = header.iter().skip(1).map(|s| s.trim().to_owned()).collect();
    let mut columns = vec![];
    let mut seen = BTreeSet::new();
    for name in &names {
        if name.is_empty() || name.eq_ignore_ascii_case("time") || !seen.insert(name) {
            return Err(format!("empty, reserved or duplicate CSV column {name:?}"));
        }
        columns.push(Vec::new());
    }
    let mut time = Vec::new();
    for (i, row) in reader.records().enumerate() {
        let row = row.map_err(|e| e.to_string())?;
        time.push(
            row[0]
                .trim()
                .parse()
                .map_err(|_| format!("invalid time at row {}", i + 2))?,
        );
        for (column, value) in columns.iter_mut().zip(row.iter().skip(1)) {
            column.push(match value.trim() {
                "" => Sample::Missing,
                "true" => Sample::Bool(true),
                "false" => Sample::Bool(false),
                s => s
                    .parse()
                    .map(Sample::Number)
                    .unwrap_or_else(|_| Sample::Text(value.to_owned())),
            });
        }
    }
    Ok(Trace {
        time,
        channels: names.into_iter().zip(columns).collect(),
        ..Trace::default()
    })
}

fn csv_cell(cell: Option<&OverlayCell>) -> String {
    match cell {
        Some(OverlayCell::Num(n)) => n.to_string(),
        Some(OverlayCell::Bool(b)) => b.to_string(),
        Some(OverlayCell::Str(s)) => s.clone(),
        Some(OverlayCell::Missing) | None => String::new(),
    }
}

/// Export every tick, leaving unknown cells empty. Comparisons provide the
/// reference, current value and signed numeric change for each node.
pub fn render_csv(overlay: &Overlay) -> Result<String, csv::Error> {
    let mut out = csv::Writer::from_writer(Vec::new());
    let diff = overlay.kind == OverlayKind::Diff;
    let mut header = vec!["time".to_owned()];
    for name in overlay.nodes.keys() {
        if diff {
            header.extend(["before", "after", "delta"].map(|suffix| format!("{name} {suffix}")));
        } else {
            header.push(name.clone());
        }
    }
    out.write_record(header)?;
    for (i, time) in overlay.time.iter().enumerate() {
        let mut row = vec![time.to_string()];
        for node in overlay.nodes.values() {
            if diff {
                row.push(csv_cell(node.baseline.as_ref().and_then(|b| b.get(i))));
            }
            row.push(csv_cell(node.series.get(i)));
            if diff {
                row.push(
                    node.delta
                        .as_ref()
                        .and_then(|d| d.get(i))
                        .copied()
                        .flatten()
                        .map(|d| d.to_string())
                        .unwrap_or_default(),
                );
            }
        }
        out.write_record(row)?;
    }
    let bytes = out.into_inner().map_err(|e| e.into_error())?;
    Ok(String::from_utf8(bytes).expect("all fields were UTF-8"))
}
