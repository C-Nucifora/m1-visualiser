// SPDX-License-Identifier: GPL-3.0-or-later
//! `m1-visualiser` CLI: load a MoTeC M1 project, build its structural graph, and
//! write it out as Graphviz DOT, JSON, or a self-contained interactive HTML
//! file.

use clap::{Parser, ValueEnum};
use m1_visualiser::eval::{self, ScenarioFormat};
use m1_visualiser::model::Overlay;
use m1_visualiser::{dot, html, json, loader, review, trace};
use std::path::{Path, PathBuf};
use std::process;

mod output;

#[derive(Parser, Debug)]
#[command(
    name = "m1-visualiser",
    version,
    about = "Interactive structural graph/visualiser for MoTeC M1 projects"
)]
struct Args {
    /// Project.m1prj (defaults to nearest upward, or $M1_PROJECT).
    #[arg(long)]
    project: Option<PathBuf>,
    /// Parameters `.m1cfg` (table/parameter shape; drives table dimensions).
    /// When omitted, a single sibling `*.m1cfg` next to the project is used;
    /// ambiguity (zero or several) means none.
    #[arg(long)]
    config: Option<PathBuf>,
    /// Output file. Defaults to `m1-graph.<ext>` for the chosen format.
    #[arg(long)]
    out: Option<PathBuf>,
    /// Output format.
    #[arg(long, value_enum, default_value_t = Format::Html)]
    format: Format,
    /// Graph title (defaults to the project file's directory name).
    #[arg(long)]
    title: Option<String>,
    /// Mark the first failed check from a private m1-failure.json report.
    #[arg(long, value_name = "FILE")]
    failure: Option<PathBuf>,
    /// Show project edits and observed changes from m1-impact.json.
    #[arg(long, value_name = "FILE")]
    impact: Option<PathBuf>,
    #[command(flatten)]
    overlay: OverlayRequest,
}

#[derive(clap::Args, Debug)]
struct OverlayRequest {
    /// Evaluate a scenario (.toml or .json) and display the resulting values.
    #[arg(long, value_name = "FILE")]
    overlay_scenario: Option<PathBuf>,
    /// Replay a recorded log (.csv, or .ld with the ld feature).
    #[arg(long, value_name = "FILE")]
    overlay_log: Option<PathBuf>,
    /// Overlay an evaluator .json or .csv trace with one cell per tick.
    #[arg(long, value_name = "FILE")]
    overlay_trace: Option<PathBuf>,
    /// Compare against a reference evaluator trace (.json or .csv).
    #[arg(long, value_name = "FILE")]
    compare_trace: Option<PathBuf>,
    /// Rerun the same scenario with this reference calibration.
    #[arg(long, value_name = "FILE")]
    compare_config: Option<PathBuf>,
    /// Hold the nearest reference sample fixed while scrubbing this run.
    #[arg(long, value_name = "SECONDS", allow_negative_numbers = true)]
    compare_time: Option<f64>,
    /// Register a counterfactual override `CH=value-or-expr` (repeatable).
    /// Requires `--overlay-log`; switches it from a value overlay to a DIFF
    /// overlay of the override's downstream cone.
    #[arg(long = "override", value_name = "SPEC")]
    overrides: Vec<String>,
    /// The scrubber's initial time in seconds — the viewer opens on the nearest
    /// tick. Defaults to the last tick (the design's "last-tick value").
    #[arg(long, value_name = "SECONDS", allow_negative_numbers = true)]
    at_time: Option<f64>,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
enum Format {
    Dot,
    Json,
    Html,
    Csv,
}

impl Format {
    /// Default output file extension for this format.
    fn ext(self) -> &'static str {
        match self {
            Format::Dot => "dot",
            Format::Json => "json",
            Format::Html => "html",
            Format::Csv => "csv",
        }
    }
}

/// Resolve the project path: explicit `--project`, then `$M1_PROJECT`, then the
/// nearest `Project.m1prj` upward from the cwd.
fn resolve_project(arg: Option<PathBuf>) -> Option<PathBuf> {
    if let Some(p) = arg {
        return Some(p);
    }
    if let Ok(p) = std::env::var("M1_PROJECT") {
        return Some(PathBuf::from(p));
    }
    for dir in std::env::current_dir().ok()?.ancestors() {
        let mut candidate = None;
        for entry in std::fs::read_dir(dir).ok()? {
            let entry = entry.ok()?;
            let name = entry.file_name();
            if name.eq_ignore_ascii_case("Project.m1prj") && !entry.file_type().ok()?.is_dir() {
                let path = entry.path();
                if name == "Project.m1prj" {
                    return Some(path);
                }
                if candidate.as_ref().is_none_or(|best| &path < best) {
                    candidate = Some(path);
                }
            }
        }
        if candidate.is_some() {
            return candidate;
        }
    }
    None
}

/// Resolve the config path: explicit `--config` wins. Otherwise discover a
/// single sibling `*.m1cfg` next to the project; if zero or several exist the
/// result is `None` (conservative — ambiguity never guesses).
fn resolve_config(
    arg: Option<PathBuf>,
    project_path: &std::path::Path,
) -> std::io::Result<Option<PathBuf>> {
    if let Some(p) = arg {
        return Ok(Some(p));
    }
    let dir = project_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut found: Option<PathBuf> = None;
    for entry in std::fs::read_dir(dir)
        .map_err(|e| std::io::Error::new(e.kind(), format!("{}: {e}", dir.display())))?
    {
        let path = entry
            .map_err(|e| std::io::Error::new(e.kind(), format!("{}: {e}", dir.display())))?
            .path();
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("m1cfg"))
            && !path.symlink_metadata()?.is_dir()
        {
            if found.is_some() {
                // More than one sibling cfg: ambiguous, so use none.
                return Ok(None);
            }
            found = Some(path);
        }
    }
    Ok(found)
}

impl OverlayRequest {
    /// Resolve one source and, optionally, one reference run.
    fn build(
        &self,
        project: &Path,
        cfg: Option<&Path>,
        model: &m1_visualiser::model::GraphModel,
    ) -> Result<Option<Overlay>, String> {
        // Mutually-exclusive sources.
        if self.overlay_scenario.is_some() && self.overlay_log.is_some() {
            return Err(
                "--overlay-scenario and --overlay-log are mutually exclusive (pick one)".into(),
            );
        }
        if self.overlay_trace.is_some()
            && (self.overlay_scenario.is_some() || self.overlay_log.is_some())
        {
            return Err(
                "--overlay-trace conflicts with --overlay-scenario and --overlay-log".into(),
            );
        }
        if self.at_time.is_some_and(|time| !time.is_finite()) {
            return Err("--at-time must be finite".into());
        }
        // An override only makes sense against a log (the counterfactual ground
        // truth); without one it is a usage error, never a silent value overlay.
        if !self.overrides.is_empty() && self.overlay_log.is_none() {
            return Err("--override requires --overlay-log".into());
        }

        let compare = self.compare_config.is_some()
            || self.compare_trace.is_some()
            || self.compare_time.is_some();
        if compare && !self.overrides.is_empty() {
            return Err(
                "--override already compares to a log and cannot take another reference".into(),
            );
        }
        if self.compare_config.is_some() {
            if self.overlay_scenario.is_none() || cfg.is_none() {
                return Err("--compare-config requires --overlay-scenario and a current calibration (--config)".into());
            }
            if self.compare_trace.is_some() {
                return Err("choose one of --compare-trace and --compare-config".into());
            }
        }
        let nodes = &model.nodes;
        let mut reference = None;
        let mut overlay = if let Some(scenario_path) = &self.overlay_scenario {
            let src = std::fs::read_to_string(scenario_path)
                .map_err(|e| format!("{}: {e}", scenario_path.display()))?;
            let format = scenario_format(scenario_path)?;
            let run = |config| {
                eval::run_value_scenario(project, config, &src, format, nodes)
                    .map_err(|e| e.to_string())
            };
            let current = run(cfg)?;
            if let Some(path) = &self.compare_config {
                reference = Some(run(Some(path)).map_err(|e| format!("{}: {e}", path.display()))?);
            }
            current
        } else if let Some(log_path) = &self.overlay_log {
            if self.overrides.is_empty() {
                eval::run_value_log(project, cfg, log_path, nodes).map_err(|e| e.to_string())?
            } else {
                eval::run_diff(project, cfg, log_path, &self.overrides, nodes)
                    .map_err(|e| e.to_string())?
            }
        } else if let Some(path) = &self.overlay_trace {
            trace::load(path, nodes)?
        } else if compare || self.at_time.is_some() {
            return Err(
                "choose an overlay with --overlay-trace, --overlay-log or --overlay-scenario"
                    .into(),
            );
        } else {
            return Ok(None);
        };

        if let Some(path) = &self.compare_trace {
            reference = Some(trace::load(path, nodes)?);
        }
        if compare {
            overlay = overlay.compare(reference, self.compare_time)?;
        }
        Ok(Some(self.apply_start_tick(overlay)))
    }

    /// Record the scrubber's initial tick on `overlay`: the nearest tick to
    /// `--at-time`, or the last tick by default. An empty time axis leaves the
    /// hint unset (the viewer falls back to its own default).
    fn apply_start_tick(&self, overlay: Overlay) -> Overlay {
        let tick = match self.at_time {
            Some(t) => overlay.nearest_tick(t),
            None => overlay.time.len().checked_sub(1),
        };
        match tick {
            Some(i) => overlay.with_start_tick(i),
            None => overlay,
        }
    }
}

/// Pick the scenario constructor from a scenario file's extension: `.toml` or
/// `.json`. Any other (or missing) extension is a fail-loud usage error rather
/// than a guess at the bytes.
fn scenario_format(path: &Path) -> Result<ScenarioFormat, String> {
    match path.extension().and_then(|e| e.to_str()) {
        Some("toml") => Ok(ScenarioFormat::Toml),
        Some("json") => Ok(ScenarioFormat::Json),
        _ => Err(format!(
            "--overlay-scenario must be a .toml or .json file: {}",
            path.display()
        )),
    }
}

fn main() {
    let args = Args::parse();

    let Some(project_path) = resolve_project(args.project) else {
        eprintln!("m1-visualiser: no Project.m1prj found (pass --project or set $M1_PROJECT)");
        process::exit(2);
    };

    let config_path = match resolve_config(args.config, &project_path) {
        Ok(path) => path,
        Err(error) => {
            eprintln!("m1-visualiser: {error}");
            process::exit(1);
        }
    };

    let title = args.title.or_else(|| {
        project_path
            .parent()
            .and_then(|d| d.file_name())
            .map(|n| n.to_string_lossy().into_owned())
    });

    let (model, mut inputs) =
        match loader::load_with_inputs(&project_path, config_path.as_deref(), title) {
            Ok(loaded) => loaded,
            Err(e) => {
                eprintln!("m1-visualiser: {}: {e}", project_path.display());
                process::exit(1);
            }
        };

    let mut model = match args
        .overlay
        .build(&project_path, config_path.as_deref(), &model)
    {
        Ok(Some(overlay)) => model.with_overlay(overlay),
        Ok(None) => model,
        Err(e) => {
            eprintln!("m1-visualiser: {}: {e}", project_path.display());
            process::exit(1);
        }
    };

    let annotated = args.failure.is_some() || args.impact.is_some();
    if annotated {
        if args.format == Format::Csv {
            eprintln!("m1-visualiser: --failure and --impact require HTML, JSON or DOT output");
            process::exit(1);
        }
        if let Err(e) = review::attach(
            &mut model,
            args.failure.as_deref(),
            args.impact.as_deref(),
            args.overlay.at_time.is_some(),
        ) {
            eprintln!("m1-visualiser: {e}");
            process::exit(1);
        }
    }

    let rendered = match args.format {
        Format::Dot => dot::render(&model),
        Format::Json => json::render(&model),
        Format::Html => html::render(&model),
        Format::Csv => {
            let Some(overlay) = &model.overlay else {
                eprintln!("m1-visualiser: --format csv requires an overlay");
                process::exit(1);
            };
            trace::render_csv(overlay).unwrap_or_else(|e| {
                eprintln!("m1-visualiser: cannot render CSV: {e}");
                process::exit(1);
            })
        }
    };

    let out = args
        .out
        .unwrap_or_else(|| PathBuf::from(format!("m1-graph.{}", args.format.ext())));

    inputs.extend(args.overlay.overlay_scenario);
    inputs.extend(args.overlay.overlay_log);
    inputs.extend(args.overlay.overlay_trace);
    inputs.extend(args.overlay.compare_trace);
    inputs.extend(args.overlay.compare_config);
    inputs.extend(args.failure);
    inputs.extend(args.impact);
    if let Err(e) = output::write(&out, rendered.as_bytes(), &inputs, annotated) {
        eprintln!("m1-visualiser: {}: {e}", out.display());
        process::exit(1);
    }

    eprintln!(
        "m1-visualiser: wrote {} ({} nodes, {} edges)",
        out.display(),
        model.nodes.len(),
        model.edges.len()
    );
}
