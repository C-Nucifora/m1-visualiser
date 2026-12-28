// SPDX-License-Identifier: GPL-3.0-or-later
//! Builds a [`GraphModel`] from a loaded `m1-typecheck` project.
//!
//! This is the only module that touches `m1-typecheck` / `m1-core` types: it
//! translates the project's symbol table into the toolchain-agnostic
//! [`GraphModel`] that the DOT / JSON / HTML renderers consume. This mirrors
//! `m1-doc`'s `loader.rs`, which builds a `DocModel` the same way.
//!
//! What the structural-first v1 derives from the symbol table:
//!
//! - **Nodes** from every channel / parameter / constant / table / function /
//!   group symbol.
//! - **Hierarchy edges** from dotted-path containment (`Root.Engine.Speed` is a
//!   child of `Root.Engine`), with missing ancestor groups synthesized.
//! - **TableAxis edges** linking a table's auto-created members (its `.Value`
//!   output channel and axis channels nested under the table's path) to the
//!   table node, using `Symbol.table_meta` for dimensionality.
//! - **Schedule edges** linking a function/scheduled node to a synthetic clock
//!   node for its `call_rate_hz`.
//!
//! `load` also ingests the optional `.m1cfg` (for `table_meta`) and discovers
//! the project's `*.m1scr` scripts (parsed once via `parse_all`), threading them
//! into the model for the data-flow pass.
//!
//! - **DataFlow edges** from per-script read/write analysis ([`crate::dataflow`]):
//!   each script's reads point into its backing function, its writes point out —
//!   see `add_data_flow_edges`.

use crate::model::{EdgeKind, GraphEdge, GraphModel, GraphNode, NodeKind};
use m1_typecheck::Project;
use m1_typecheck::parsed::{ParsedScript, parse_all};
use m1_typecheck::symbols::{Symbol, SymbolKind};
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

/// Map an `m1-typecheck` symbol kind to a [`NodeKind`]. Returns `None` for kinds
/// the structural graph does not surface as nodes (references, opaque objects,
/// `Other`).
fn node_kind(kind: SymbolKind) -> Option<NodeKind> {
    match kind {
        SymbolKind::Channel => Some(NodeKind::Channel),
        SymbolKind::Parameter => Some(NodeKind::Parameter),
        SymbolKind::Constant => Some(NodeKind::Constant),
        SymbolKind::Table => Some(NodeKind::Table),
        SymbolKind::Function | SymbolKind::Method => Some(NodeKind::Function),
        SymbolKind::Group => Some(NodeKind::Group),
        // Objects, references and `Other` are not surfaced as their own nodes in
        // v1; their members still appear via their dotted paths.
        SymbolKind::Object | SymbolKind::Reference | SymbolKind::Other => None,
    }
}

/// The parent (containing) path of a dotted path: everything before the final
/// `.` segment. `None` when the path has no dot (a top-level node).
fn parent_path(path: &str) -> Option<&str> {
    path.rfind('.').map(|i| &path[..i])
}

/// Human-readable type label for a symbol: the declared type verbatim when
/// present, else the resolved value type's display string.
fn type_label(sym: &Symbol) -> String {
    sym.declared_type
        .clone()
        .unwrap_or_else(|| value_type_label(sym.value_type).to_string())
}

/// Render a `ValueType` as a short label. Mirrors the labels used elsewhere in
/// the toolchain (e.g. `m1-doc`).
fn value_type_label(vt: m1_typecheck::ValueType) -> &'static str {
    use m1_typecheck::ValueType;
    match vt {
        ValueType::Boolean => "bool",
        ValueType::Integer => "integer",
        ValueType::Unsigned => "unsigned",
        ValueType::Float => "float",
        ValueType::Enum(_) => "enum",
        ValueType::String => "string",
        ValueType::Unknown => "unknown",
    }
}

/// Build a [`GraphNode`] from a symbol of a known [`NodeKind`], filling in
/// optional structural metadata (unit, type, rate, table dims, parent).
fn build_node(sym: &Symbol, kind: NodeKind) -> GraphNode {
    let mut node = GraphNode::new(sym.path.clone(), kind);
    node.unit = sym.display_unit.clone().or_else(|| sym.unit.clone());
    node.type_label = Some(type_label(sym));
    node.rate_hz = sym.call_rate_hz.or(sym.log_rate_hz);
    node.table_dims = sym.table_meta.as_ref().map(|m| m.axes.len());
    node.parent = parent_path(&sym.path).map(str::to_string);
    node
}

/// Load a project file and build its graph model. Keeps all `m1-typecheck` I/O
/// inside the loader so the rest of the crate stays toolchain-agnostic.
///
/// `project_path` points at the `.m1prj`. `config_path`, when given, is loaded
/// into the project via [`Project::with_config`] so the `.m1cfg`'s table /
/// parameter **shape** (notably `table_meta`, which drives `table_dims`) reaches
/// the graph. Scripts are discovered by walking the project file's parent
/// directory recursively for `*.m1scr` and parsed once via `parse_all`; they are
/// threaded into the model to drive the data-flow pass.
pub fn load(
    project_path: &Path,
    config_path: Option<&Path>,
    title: Option<String>,
) -> Result<GraphModel, m1_typecheck::project::LoadError> {
    load_with_inputs(project_path, config_path, title).map(|(model, _)| model)
}

/// Load a graph and retain the input paths for an output-alias guard.
///
/// Includes discovered scripts and CAN sources, since scenario/diff evaluation
/// also reads CAN sources. Symlinked source files/directories are rejected so
/// the structural loader and evaluator cannot read different input sets.
pub fn load_with_inputs(
    project_path: &Path,
    config_path: Option<&Path>,
    title: Option<String>,
) -> Result<(GraphModel, Vec<PathBuf>), m1_typecheck::project::LoadError> {
    use m1_typecheck::project::LoadError;
    let mut inputs = project_sources(project_path, config_path).map_err(LoadError::Io)?;
    let mut project = Project::load(project_path)?;
    if let Some(cfg) = config_path {
        project = project.with_config(cfg)?;
    }
    let pairs =
        collect_scripts(&project, project_dir(project_path), &inputs).map_err(LoadError::Io)?;
    let scripts = parse_all(&pairs);
    inputs.push(project_path.to_path_buf());
    inputs.extend(config_path.map(Path::to_path_buf));
    Ok((build_model_with_scripts(&project, &scripts, title), inputs))
}

fn path_error(path: &Path, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{}: {error}", path.display()))
}

fn project_dir(project: &Path) -> &Path {
    project
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn reject_link(path: &Path) -> io::Result<()> {
    if std::fs::symlink_metadata(path)
        .map_err(|e| path_error(path, e))?
        .is_symlink()
    {
        return Err(path_error(
            path,
            io::Error::other("symlinked project sources are unsupported"),
        ));
    }
    Ok(())
}

fn project_sources(project: &Path, config: Option<&Path>) -> io::Result<Vec<PathBuf>> {
    let dir = project_dir(project);
    reject_link(dir)?;
    reject_link(project)?;
    if let Some(path) = config {
        reject_link(path)?;
    }
    let mut paths = Vec::new();
    collect_files(dir, &mut paths)?;
    paths.sort();
    Ok(paths)
}

fn is_script(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("m1scr"))
}

fn collect_files(root: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    let mut pending = vec![root.to_path_buf()];
    'directories: while let Some(dir) = pending.pop() {
        let entries = std::fs::read_dir(&dir)
            .and_then(|entries| entries.collect::<Result<Vec<_>, _>>())
            .map_err(|e| path_error(&dir, e))?;
        // Check the whole directory before descending or reading any sources.
        if dir != root {
            for entry in &entries {
                if entry.file_name().eq_ignore_ascii_case("Project.m1prj")
                    && !entry
                        .file_type()
                        .map_err(|e| path_error(&entry.path(), e))?
                        .is_dir()
                {
                    continue 'directories;
                }
            }
        }
        for entry in entries {
            if entry.file_name().eq_ignore_ascii_case(".git") {
                continue;
            }
            let path = entry.path();
            let file_type = entry.file_type().map_err(|e| path_error(&path, e))?;
            let source = is_script(&path)
                || path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("m1dbc"));
            if file_type.is_symlink() {
                if source
                    || match std::fs::metadata(&path) {
                        Ok(metadata) => metadata.is_dir(),
                        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
                        Err(e) => return Err(path_error(&path, e)),
                    }
                {
                    reject_link(&path)?;
                }
            } else if file_type.is_dir() {
                pending.push(path);
            } else if file_type.is_file() && source {
                out.push(path);
            }
        }
    }
    Ok(())
}

/// The pinned evaluator walks the entire directory, including nested projects,
/// links and Git metadata. Give it only the sources the graph can read. Load
/// the calibration independently from the caller's explicit path.
pub(crate) fn evaluation_sources(
    project: &Path,
    cfg: Option<&Path>,
) -> io::Result<tempfile::TempDir> {
    let paths = project_sources(project, cfg)?;
    let root = project_dir(project);
    let model = Project::load(project).map_err(|error| io::Error::other(error.to_string()))?;
    let mut names = BTreeMap::new();
    for (name, path) in matched_scripts(&model, root, &paths)? {
        // The released evaluator accepts only bare names ending in .m1scr.
        if name.contains(['/', '\\']) || !name.ends_with(".m1scr") {
            return Err(io::Error::other(format!(
                "the bundled evaluator cannot bind {name}. Use --overlay-trace with a saved run"
            )));
        }
        if names.insert(path, name).is_some() {
            return Err(path_error(
                path,
                io::Error::other("conflicting script declarations"),
            ));
        }
    }
    let mut builder = tempfile::Builder::new();
    builder.prefix("m1-visualiser-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let dir = builder.tempdir()?;
    copy_source(project, &dir.path().join("Project.m1prj"))?;
    for path in &paths {
        let relative = path.strip_prefix(root).map_err(io::Error::other)?;
        let mut target = dir.path().join(relative);
        if let Some(name) = names.get(path.as_path()) {
            target.set_file_name(name);
        } else if is_script(path) {
            target.set_extension("m1scr");
        }
        std::fs::create_dir_all(target.parent().unwrap())?;
        copy_source(path, &target)?;
    }
    Ok(dir)
}

fn copy_source(source: &Path, target: &Path) -> io::Result<()> {
    let mut input = std::fs::File::open(source).map_err(|e| path_error(source, e))?;
    let mut output = std::fs::File::create_new(target).map_err(|e| path_error(source, e))?;
    io::copy(&mut input, &mut output).map_err(|e| path_error(source, e))?;
    Ok(())
}

/// Read sources without substituting empty text on failure. A project's explicit
/// relative Filename selects that exact path; a bare name must be unique.
fn collect_scripts(
    project: &Project,
    dir: &Path,
    paths: &[PathBuf],
) -> io::Result<Vec<(String, String)>> {
    matched_scripts(project, dir, paths)?
        .into_iter()
        .map(|(name, path)| {
            let bytes = std::fs::read(path).map_err(|e| path_error(path, e))?;
            Ok((name, String::from_utf8_lossy(&bytes).into_owned()))
        })
        .collect()
}

fn matched_scripts<'a>(
    project: &Project,
    dir: &Path,
    paths: &'a [PathBuf],
) -> io::Result<Vec<(String, &'a Path)>> {
    let sources: Vec<_> = paths
        .iter()
        .map(PathBuf::as_path)
        .filter(|path| is_script(path))
        .collect();
    let names: BTreeSet<String> = project
        .symbols()
        .iter()
        .filter(|sym| matches!(sym.kind, SymbolKind::Function | SymbolKind::Method))
        .filter_map(|sym| {
            sym.filename.clone().or_else(|| {
                sym.path
                    .strip_prefix("Root.")
                    .map(|stem| format!("{stem}.m1scr"))
            })
        })
        .collect();
    let mut pairs = Vec::new();
    for name in names {
        // Keep the project's key for group_for_script/function_symbol_for_script.
        if project.function_symbol_for_script(&name).is_none() {
            continue;
        }
        let relative = dir.join(name.replace('\\', "/"));
        let matches: Vec<_> = sources
            .iter()
            .copied()
            .filter(|path| {
                if name.contains(['/', '\\']) {
                    path.as_os_str().eq_ignore_ascii_case(relative.as_os_str())
                } else {
                    path.file_name()
                        .is_some_and(|n| n.eq_ignore_ascii_case(&name))
                }
            })
            .collect();
        if matches.len() > 1 {
            let mut paths: Vec<_> = matches
                .iter()
                .map(|path| path.display().to_string())
                .collect();
            paths.sort();
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("ambiguous script {name}: {}", paths.join(", ")),
            ));
        }
        if let Some(&source) = matches.first() {
            pairs.push((name, source));
        }
    }
    Ok(pairs)
}

/// Build the structural graph model from an already-loaded project, with no
/// discovered scripts. Retained for callers/tests that only have a `Project`;
/// delegates to [`build_model_with_scripts`] with an empty slice.
pub fn build_model(project: &Project, title: Option<String>) -> GraphModel {
    build_model_with_scripts(project, &[], title)
}

/// Build the structural graph model from an already-loaded project and its
/// parsed scripts. The scripts feed the data-flow pass.
pub fn build_model_with_scripts(
    project: &Project,
    scripts: &[ParsedScript],
    title: Option<String>,
) -> GraphModel {
    let mut model = GraphModel::new(title);

    // 1. Nodes from symbols, plus the set of group paths we've seen explicitly.
    let mut node_ids: BTreeSet<String> = BTreeSet::new();
    let mut group_paths: BTreeSet<String> = BTreeSet::new();
    for sym in project.symbols().iter() {
        if let Some(kind) = node_kind(sym.kind) {
            if kind == NodeKind::Group {
                group_paths.insert(sym.path.clone());
            }
            node_ids.insert(sym.path.clone());
            model.nodes.push(build_node(sym, kind));
        }
    }

    // 2. Synthesize any ancestor groups implied by dotted paths that were not
    //    declared explicitly, so the hierarchy is connected up to the roots.
    synthesize_ancestor_groups(&mut model, &mut node_ids, &mut group_paths);

    // 3. Hierarchy edges from dotted-path containment (parent -> child), only
    //    where both endpoints exist as nodes.
    add_hierarchy_edges(&mut model, &node_ids);

    // 4. Table-axis edges: link a table's members (nested under its path) to the
    //    table node.
    add_table_axis_edges(project, &mut model);

    // 5. Schedule edges: connect rated functions/channels to a synthetic clock
    //    node for their rate.
    add_schedule_edges(&mut model);

    // 6. Data-flow edges from per-script read/write analysis (reads -> fn,
    //    fn -> writes).
    add_data_flow_edges(project, scripts, &mut model);

    sort_for_determinism(&mut model);
    model
}

/// Add `Group` nodes for any ancestor path implied by an existing node's dotted
/// path but not declared as its own symbol. Records them in `node_ids` /
/// `group_paths` so later edge passes can wire them up.
fn synthesize_ancestor_groups(
    model: &mut GraphModel,
    node_ids: &mut BTreeSet<String>,
    group_paths: &mut BTreeSet<String>,
) {
    // Collect every ancestor path of every current node id.
    let mut needed: BTreeSet<String> = BTreeSet::new();
    for id in node_ids.iter() {
        let mut p = id.as_str();
        while let Some(parent) = parent_path(p) {
            needed.insert(parent.to_string());
            p = parent;
        }
    }
    for path in needed {
        if node_ids.contains(&path) {
            continue;
        }
        let mut node = GraphNode::new(path.clone(), NodeKind::Group);
        node.parent = parent_path(&path).map(str::to_string);
        model.nodes.push(node);
        group_paths.insert(path.clone());
        node_ids.insert(path);
    }
}

/// Emit a [`EdgeKind::Hierarchy`] edge from each node's parent to the node,
/// where both endpoints are present in the graph.
fn add_hierarchy_edges(model: &mut GraphModel, node_ids: &BTreeSet<String>) {
    let mut edges = Vec::new();
    for node in &model.nodes {
        if let Some(parent) = &node.parent
            && node_ids.contains(parent)
        {
            edges.push(GraphEdge::new(
                parent.clone(),
                node.id.clone(),
                EdgeKind::Hierarchy,
            ));
        }
    }
    model.edges.extend(edges);
}

/// Emit [`EdgeKind::TableAxis`] edges linking a table's auto-created members
/// (any node whose path is nested directly or indirectly under the table's path,
/// e.g. its `.Value` output channel and axis channels) to the table node.
///
/// `Symbol.table_meta` carries the axis count/units; we use its presence to mark
/// the table and record dimensionality on the node (done in [`build_node`]). The
/// concrete axis *channels* live as members under the table path in the symbol
/// table, so containment gives us the links without needing the raw breakpoints.
fn add_table_axis_edges(project: &Project, model: &mut GraphModel) {
    // Paths of all table nodes.
    let table_paths: BTreeSet<String> = project
        .symbols()
        .iter()
        .filter(|s| matches!(s.kind, SymbolKind::Table))
        .map(|s| s.path.clone())
        .collect();
    if table_paths.is_empty() {
        return;
    }
    let node_ids: BTreeSet<String> = model.nodes.iter().map(|n| n.id.clone()).collect();
    let mut edges = Vec::new();
    for table in &table_paths {
        let prefix = format!("{table}.");
        for node in &model.nodes {
            // A member of this table (nested under it) that is itself a node.
            if node.id.starts_with(&prefix) && node.id != *table && node_ids.contains(&node.id) {
                edges.push(GraphEdge::new(
                    table.clone(),
                    node.id.clone(),
                    EdgeKind::TableAxis,
                ));
            }
        }
    }
    model.edges.extend(edges);
}

/// Emit [`EdgeKind::Schedule`] edges. For every node that carries a rate
/// (`rate_hz`), synthesize a clock node `Clock@<rate>Hz` and connect the clock
/// to the rated node. This models "this node runs at this rate".
fn add_schedule_edges(model: &mut GraphModel) {
    // Gather (clock_id, rate) for every rated node.
    let mut clocks: BTreeMap<String, f64> = BTreeMap::new();
    let mut links: Vec<(String, String)> = Vec::new();
    for node in &model.nodes {
        if let Some(rate) = node.rate_hz {
            let clock_id = format!("Clock@{}Hz", format_rate(rate));
            clocks.entry(clock_id.clone()).or_insert(rate);
            links.push((clock_id, node.id.clone()));
        }
    }
    // Add synthetic clock nodes.
    for (clock_id, rate) in clocks {
        let mut node = GraphNode::new(clock_id, NodeKind::Group);
        node.rate_hz = Some(rate);
        node.parent = None;
        model.nodes.push(node);
    }
    for (clock_id, target) in links {
        model
            .edges
            .push(GraphEdge::new(clock_id, target, EdgeKind::Schedule));
    }
}

/// Format a rate for a clock-node id without a trailing `.0` on whole numbers.
fn format_rate(rate: f64) -> String {
    if rate.fract() == 0.0 {
        format!("{}", rate as i64)
    } else {
        format!("{rate}")
    }
}

/// Add [`EdgeKind::DataFlow`] edges from per-script read/write analysis.
///
/// For each discovered `.m1scr`, resolve its enclosing group
/// ([`Project::group_for_script`]) and the function symbol it backs
/// ([`Project::function_symbol_for_script`]), then compute the script's read /
/// write sets via [`crate::dataflow::io_sets`]. Edges are oriented so reads point
/// **into** the function and writes point **out of** it:
///
/// - `read -> function` ([`EdgeKind::DataFlow`]) for every read, and
/// - `function -> write` ([`EdgeKind::DataFlow`]) for every write.
///
/// This makes "what feeds this channel" a pure upstream walk. An edge is emitted
/// **only when both endpoints exist as graph nodes**, so builtins and external
/// channels (which `io_sets` already drops, but defensively guarded here) and any
/// function whose symbol is not a surfaced node produce no edge.
fn add_data_flow_edges(project: &Project, scripts: &[ParsedScript], model: &mut GraphModel) {
    let node_ids: BTreeSet<String> = model.nodes.iter().map(|n| n.id.clone()).collect();
    let mut edges = Vec::new();
    for script in scripts {
        // The function node this script backs; without it there is nothing to
        // orient reads/writes around.
        let Some(func) = project.function_symbol_for_script(&script.name) else {
            continue;
        };
        if !node_ids.contains(&func) {
            continue;
        }
        let group = project.group_for_script(&script.name);
        let sets = crate::dataflow::io_sets(script, project, group.as_deref());

        // Reads point into the function; writes point out of it. Both endpoints
        // must be real graph nodes (guards builtins / external channels).
        for read in &sets.reads {
            if node_ids.contains(read) {
                edges.push(GraphEdge::new(
                    read.clone(),
                    func.clone(),
                    EdgeKind::DataFlow,
                ));
            }
        }
        for write in &sets.writes {
            if node_ids.contains(write) {
                edges.push(GraphEdge::new(
                    func.clone(),
                    write.clone(),
                    EdgeKind::DataFlow,
                ));
            }
        }
    }
    model.edges.extend(edges);
}

/// Sort nodes and edges into a deterministic order so DOT / JSON / HTML output
/// is stable across runs.
fn sort_for_determinism(model: &mut GraphModel) {
    model.nodes.sort_by(|a, b| a.id.cmp(&b.id));
    model
        .edges
        .sort_by(|a, b| (a.kind.tag(), &a.from, &a.to).cmp(&(b.kind.tag(), &b.from, &b.to)));
    model.edges.dedup();
}

#[cfg(test)]
mod tests {
    use super::*;

    // A small synthetic project: a group with a channel and a parameter, a
    // function (FuncUser), and a table.
    const PROJECT: &str = r#"<?xml version="1.0"?>
<MoTeCM1BuildSession>
 <Project Name="Demo" TargetHardware="ecu120">
  <ComponentStream><List>
   <Component Classname="BuiltIn.GroupCompound" Name="Root.Engine"/>
   <Component Classname="BuiltIn.Channel" Name="Root.Engine.Speed"><Props Type="f32"><Locale><Default Unit="rpm"/></Locale></Props></Component>
   <Component Classname="BuiltIn.Parameter" Name="Root.Engine.Gain.Value"><Props Type="u16" Security="Tune"/></Component>
   <Component Classname="BuiltIn.Constant" Name="Root.Engine.MaxRpm"><Props Type="u16"/></Component>
  </List></ComponentStream>
 </Project>
</MoTeCM1BuildSession>"#;

    #[test]
    fn parent_path_strips_final_segment() {
        assert_eq!(parent_path("Root.Engine.Speed"), Some("Root.Engine"));
        assert_eq!(parent_path("Root"), None);
    }

    #[test]
    fn builds_nodes_for_each_symbol_kind() {
        let project = Project::from_xml(PROJECT).unwrap();
        let model = build_model(&project, Some("Demo".into()));
        assert!(
            model.nodes.iter().any(|n| n.id == "Root.Engine.Speed"
                && n.kind == NodeKind::Channel
                && n.unit.as_deref() == Some("rpm")),
            "channel node with unit; got {:?}",
            model.nodes
        );
        assert!(
            model.nodes.iter().any(|n| n.kind == NodeKind::Constant),
            "constant node; got {:?}",
            model.nodes
        );
        // The Engine group node exists (declared).
        assert!(
            model
                .nodes
                .iter()
                .any(|n| n.id == "Root.Engine" && n.kind == NodeKind::Group),
            "engine group node; got {:?}",
            model.nodes
        );
    }

    #[test]
    fn synthesizes_root_ancestor_group() {
        // `Root` is never declared, but `Root.Engine` implies it — it should be
        // synthesized as a Group node.
        let project = Project::from_xml(PROJECT).unwrap();
        let model = build_model(&project, None);
        assert!(
            model
                .nodes
                .iter()
                .any(|n| n.id == "Root" && n.kind == NodeKind::Group),
            "synthesized Root group; got {:?}",
            model.nodes
        );
    }

    #[test]
    fn hierarchy_edges_connect_parent_to_child() {
        let project = Project::from_xml(PROJECT).unwrap();
        let model = build_model(&project, None);
        assert!(
            model.edges.iter().any(|e| e.from == "Root.Engine"
                && e.to == "Root.Engine.Speed"
                && e.kind == EdgeKind::Hierarchy),
            "Root.Engine -> Root.Engine.Speed hierarchy edge; got {:?}",
            model.edges
        );
        assert!(
            model.edges.iter().any(|e| e.from == "Root"
                && e.to == "Root.Engine"
                && e.kind == EdgeKind::Hierarchy),
            "Root -> Root.Engine hierarchy edge; got {:?}",
            model.edges
        );
    }

    #[test]
    fn nonempty_graph_has_nodes_and_edges() {
        let project = Project::from_xml(PROJECT).unwrap();
        let model = build_model(&project, None);
        assert!(model.nodes.len() > 1, "expected several nodes");
        assert!(
            model.edge_count(EdgeKind::Hierarchy) > 0,
            "expected hierarchy edges"
        );
    }

    // A project declaring a table symbol, plus a `.m1cfg` giving it a 2-D shape.
    // Real `.m1cfg` exports drop the implicit `Root.` prefix the symbol table
    // keys use, so the cfg names the table `Demo.Map` and m1-typecheck resolves
    // it back onto `Root.Demo.Map`.
    const TABLE_PROJECT: &str = r#"<?xml version="1.0"?>
<MoTeCM1BuildSession>
 <Project Name="Demo" TargetHardware="ecu120">
  <ComponentStream><List>
   <Component Classname="BuiltIn.GroupCompound" Name="Root.Demo"/>
   <Component Classname="BuiltIn.Table" Name="Root.Demo.Map"><Props Type="f32"/></Component>
  </List></ComponentStream>
 </Project>
</MoTeCM1BuildSession>"#;

    const TABLE_CONFIG: &str = r#"<?xml version="1.0"?>
<Configuration Locale="English_Australia.1252" DefaultLocale="C">
 <Group Name="">
  <Table Name="Demo.Map">
   <X><Cells Type="f32" Unit="rpm"><Cell>0</Cell><Cell>100</Cell></Cells></X>
   <Y><Cells Type="f32" Unit="%"><Cell>0</Cell><Cell>1</Cell></Cells></Y>
   <Body><Cells Type="f32"><Cell>10</Cell><Cell>20</Cell><Cell>30</Cell><Cell>40</Cell></Cells></Body>
  </Table>
 </Group>
</Configuration>"#;

    #[test]
    fn load_with_config_populates_table_meta() {
        // Write the project + cfg to a temp dir and load via the public `load`
        // entry point, which threads the cfg into the project's symbol table.
        let dir = tempfile::tempdir().expect("temp dir");
        let prj = dir.path().join("Project.m1prj");
        let cfg = dir.path().join("parameters.m1cfg");
        std::fs::write(&prj, TABLE_PROJECT).expect("write project");
        std::fs::write(&cfg, TABLE_CONFIG).expect("write config");

        let model = load(&prj, Some(&cfg), Some("Demo".into())).expect("project should load");

        let table = model
            .nodes
            .iter()
            .find(|n| n.id == "Root.Demo.Map")
            .expect("table node present");
        assert_eq!(
            table.kind,
            NodeKind::Table,
            "Root.Demo.Map should be a table node"
        );
        // The 2-D cfg shape (X + Y axes) must reach the node as table_dims == 2.
        assert_eq!(
            table.table_dims,
            Some(2),
            "2-D table from .m1cfg should give table_dims == Some(2); got {:?}",
            table.table_dims
        );
    }

    // A project declaring a 2-D table `Root.Demo.Map` together with its
    // auto-created members the real `.m1prj` exports carry: the `.Value`
    // interpolated-output channel and the axis breakpoint channels nested under
    // the table path. The `.m1cfg` (TABLE_CONFIG) supplies the 2-D shape. This is
    // the shape the M4 table-axis edges hang off — members are real symbols the
    // project declares, never synthesized by the cfg.
    const TABLE_WITH_MEMBERS_PROJECT: &str = r#"<?xml version="1.0"?>
<MoTeCM1BuildSession>
 <Project Name="Demo" TargetHardware="ecu120">
  <ComponentStream><List>
   <Component Classname="BuiltIn.GroupCompound" Name="Root.Demo"/>
   <Component Classname="BuiltIn.Table" Name="Root.Demo.Map"><Props Type="f32"/></Component>
   <Component Classname="BuiltIn.Channel" Name="Root.Demo.Map.Value" Caps="AutoCreated"><Props Type="f32"/></Component>
   <Component Classname="BuiltIn.Channel" Name="Root.Demo.Map.X" Caps="AutoCreated"><Props Type="f32"><Locale><Default Unit="rpm"/></Locale></Props></Component>
   <Component Classname="BuiltIn.Channel" Name="Root.Demo.Map.Y" Caps="AutoCreated"><Props Type="f32"><Locale><Default Unit="%"/></Locale></Props></Component>
  </List></ComponentStream>
 </Project>
</MoTeCM1BuildSession>"#;

    #[test]
    fn table_axis_links_members_and_marks_dims() {
        // With the 2-D `.m1cfg` shape applied, the table node must record
        // `table_dims == Some(2)`, and TableAxis edges must fan out from the
        // table (the hub) to each of its members — the `.Value` output channel
        // and the axis breakpoint channels nested under the table path.
        let dir = tempfile::tempdir().expect("temp dir");
        let prj = dir.path().join("Project.m1prj");
        let cfg = dir.path().join("parameters.m1cfg");
        std::fs::write(&prj, TABLE_WITH_MEMBERS_PROJECT).expect("write project");
        std::fs::write(&cfg, TABLE_CONFIG).expect("write config");

        let model = load(&prj, Some(&cfg), Some("Demo".into())).expect("project should load");

        let table = model
            .nodes
            .iter()
            .find(|n| n.id == "Root.Demo.Map")
            .expect("table node present");
        assert_eq!(table.kind, NodeKind::Table, "Root.Demo.Map is a table node");
        assert_eq!(
            table.table_dims,
            Some(2),
            "2-D table from .m1cfg should give table_dims == Some(2); got {:?}",
            table.table_dims
        );

        // Edges are oriented table -> member (the table is the hub).
        let axis_edge_to = |member: &str| {
            model.edges.iter().any(|e| {
                e.kind == EdgeKind::TableAxis && e.from == "Root.Demo.Map" && e.to == member
            })
        };
        assert!(
            axis_edge_to("Root.Demo.Map.Value"),
            "table -> .Value output channel edge present; edges = {:?}",
            model.edges
        );
        assert!(
            axis_edge_to("Root.Demo.Map.X"),
            "table -> X axis channel edge present; edges = {:?}",
            model.edges
        );
        assert!(
            axis_edge_to("Root.Demo.Map.Y"),
            "table -> Y axis channel edge present; edges = {:?}",
            model.edges
        );
        // No reverse-oriented (member -> table) TableAxis edge leaks in.
        assert!(
            !model
                .edges
                .iter()
                .any(|e| e.kind == EdgeKind::TableAxis && e.to == "Root.Demo.Map"),
            "no member -> table edge; edges = {:?}",
            model.edges
        );
        // Exactly the three members are linked.
        assert_eq!(
            model.edge_count(EdgeKind::TableAxis),
            3,
            "exactly one TableAxis edge per member; edges = {:?}",
            model.edges
        );
    }

    #[test]
    fn table_with_no_members_has_no_axis_edges() {
        // A table whose members are absent (only the bare table symbol exists)
        // must emit no spurious TableAxis edges and must not panic. TABLE_PROJECT
        // declares `Root.Demo.Map` with no `.Value` / axis children.
        let dir = tempfile::tempdir().expect("temp dir");
        let prj = dir.path().join("Project.m1prj");
        let cfg = dir.path().join("parameters.m1cfg");
        std::fs::write(&prj, TABLE_PROJECT).expect("write project");
        std::fs::write(&cfg, TABLE_CONFIG).expect("write config");

        let model = load(&prj, Some(&cfg), Some("Demo".into())).expect("project should load");

        // The table node still exists and still records its dimensionality from
        // the cfg, even with no member nodes to link.
        assert!(
            model
                .nodes
                .iter()
                .any(|n| n.id == "Root.Demo.Map" && n.table_dims == Some(2)),
            "table node present with dims; nodes = {:?}",
            model.nodes
        );
        // But no TableAxis edge is emitted for it (no member nodes exist).
        assert_eq!(
            model.edge_count(EdgeKind::TableAxis),
            0,
            "no table-axis edges without members; edges = {:?}",
            model.edges
        );
    }

    // A project shaped like the smoke fixture: an Engine group with Speed +
    // Limited channels, a MaxSpeed parameter, and a Limiter function backed by
    // `Limiter.m1scr`. Used to exercise real data-flow edges.
    const DATAFLOW_PROJECT: &str = r#"<?xml version="1.0"?>
<MoTeCM1BuildSession>
 <Project Name="Synthetic" TargetHardware="ecu120">
  <ComponentStream><List>
   <Component Classname="BuiltIn.GroupCompound" Name="Root.Engine"/>
   <Component Classname="BuiltIn.Channel" Name="Root.Engine.Speed"><Props Type="f32"><Locale><Default Unit="rpm"/></Locale></Props></Component>
   <Component Classname="BuiltIn.Channel" Name="Root.Engine.Limited"><Props Type="f32"><Locale><Default Unit="rpm"/></Locale></Props></Component>
   <Component Classname="BuiltIn.Parameter" Name="Root.Engine.MaxSpeed.Value"><Props Type="u16" Security="Tune"/></Component>
   <Component Classname="BuiltIn.FuncUser" Filename="Limiter.m1scr" Name="Root.Engine.Limiter"/>
  </List></ComponentStream>
 </Project>
</MoTeCM1BuildSession>"#;

    /// Parse a synthetic script body under the given `.m1scr` file name.
    fn script_named(file_name: &str, src: &str) -> ParsedScript {
        let pairs = vec![(file_name.to_string(), src.to_string())];
        parse_all(&pairs).into_iter().next().unwrap()
    }

    #[test]
    fn data_flow_edges_orient_reads_in_writes_out() {
        // The Limiter reads Speed + MaxSpeed.Value and writes Limited. Reads
        // point *into* the function; writes point *out of* it.
        let project = Project::from_xml(DATAFLOW_PROJECT).unwrap();
        let script = script_named(
            "Limiter.m1scr",
            "local s = Root.Engine.Speed;\n\
             local m = Root.Engine.MaxSpeed.Value;\n\
             Root.Engine.Limited = s > m ? m : s;\n",
        );
        let model = build_model_with_scripts(&project, std::slice::from_ref(&script), None);

        let has = |from: &str, to: &str| {
            model
                .edges
                .iter()
                .any(|e| e.from == from && e.to == to && e.kind == EdgeKind::DataFlow)
        };
        assert!(
            has("Root.Engine.Speed", "Root.Engine.Limiter"),
            "read Speed -> Limiter; edges = {:?}",
            model.edges
        );
        assert!(
            has("Root.Engine.MaxSpeed.Value", "Root.Engine.Limiter"),
            "read MaxSpeed.Value -> Limiter; edges = {:?}",
            model.edges
        );
        assert!(
            has("Root.Engine.Limiter", "Root.Engine.Limited"),
            "Limiter -> write Limited; edges = {:?}",
            model.edges
        );
        assert!(
            model.edge_count(EdgeKind::DataFlow) >= 3,
            "expected at least the three data-flow edges; got {}",
            model.edge_count(EdgeKind::DataFlow)
        );
    }

    #[test]
    fn return_call_chains_and_cycles_preserve_the_upstream_cone() {
        let extra = r#"
   <Component Classname="BuiltIn.FuncUserParam" Filename="Helper.m1scr" Name="Root.Engine.Helper"><Signature ReturnType="f32"><Params/></Signature></Component>
   <Component Classname="BuiltIn.FuncUserParam" Filename="Leaf.m1scr" Name="Root.Engine.Leaf"><Signature ReturnType="f32"><Params/></Signature></Component>
"#;
        let project =
            Project::from_xml(&DATAFLOW_PROJECT.replace("</List>", &format!("{extra}</List>")))
                .unwrap();
        for recursive in [false, true] {
            let scripts = vec![
                script_named("Limiter.m1scr", "Limited = Calculate.Max(Helper(), 1);"),
                script_named("Helper.m1scr", "Out = Leaf();"),
                script_named(
                    "Leaf.m1scr",
                    if recursive {
                        "Out = Speed + Helper();"
                    } else {
                        "Out = Speed;"
                    },
                ),
            ];
            let model = build_model_with_scripts(&project, &scripts, None);
            let mut seen = BTreeSet::new();
            let mut pending = vec!["Root.Engine.Limited".to_string()];
            while let Some(id) = pending.pop() {
                if seen.insert(id.clone()) {
                    pending.extend(
                        model
                            .edges
                            .iter()
                            .filter(|e| e.kind == EdgeKind::DataFlow && e.to == id)
                            .map(|e| e.from.clone()),
                    );
                }
                assert!(seen.len() <= model.nodes.len());
            }
            for name in ["Speed", "Leaf", "Helper", "Limiter", "Limited"] {
                assert!(seen.contains(&format!("Root.Engine.{name}")), "{seen:?}");
            }
            assert!(!model.edges.iter().any(|e| e.from.contains("Calculate")));
            assert_eq!(model, build_model_with_scripts(&project, &scripts, None));
        }
    }

    #[test]
    fn data_flow_edges_skip_unknown_endpoints() {
        // A read whose canonical path is a builtin (`Calculate.Max`) and a write
        // to a channel that is not a graph node must produce no data-flow edge:
        // an edge is only emitted when BOTH endpoints exist as nodes.
        let project = Project::from_xml(DATAFLOW_PROJECT).unwrap();
        let script = script_named(
            "Limiter.m1scr",
            // Builtin call (no Calculate node), and a write to a non-existent
            // channel `Root.Engine.Phantom` (not declared in the project).
            "Root.Engine.Phantom = Calculate.Max(Root.Engine.Speed, 1);\n",
        );
        let model = build_model_with_scripts(&project, std::slice::from_ref(&script), None);

        // No edge touches the builtin object or the phantom (non-node) channel.
        assert!(
            !model.edges.iter().any(|e| e.kind == EdgeKind::DataFlow
                && (e.from.starts_with("Calculate")
                    || e.to.starts_with("Calculate")
                    || e.from == "Root.Engine.Phantom"
                    || e.to == "Root.Engine.Phantom")),
            "no edge to a builtin or absent node; edges = {:?}",
            model.edges
        );
        // The real read (Speed) still wires to the function — both endpoints exist.
        assert!(
            model.edges.iter().any(|e| e.from == "Root.Engine.Speed"
                && e.to == "Root.Engine.Limiter"
                && e.kind == EdgeKind::DataFlow),
            "Speed -> Limiter still present; edges = {:?}",
            model.edges
        );
    }

    #[test]
    fn collect_scripts_finds_used_m1scr_and_allows_empty_source() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Project.m1prj"), DATAFLOW_PROJECT).unwrap();
        std::fs::write(dir.path().join("Limiter.m1scr"), "").unwrap();
        let mut paths = Vec::new();
        collect_files(dir.path(), &mut paths).unwrap();
        let project = Project::from_xml(DATAFLOW_PROJECT).unwrap();
        let pairs = collect_scripts(&project, dir.path(), &paths).unwrap();
        assert_eq!(pairs, vec![("Limiter.m1scr".into(), "".into())]);
        assert!(load(&dir.path().join("Project.m1prj"), None, None).is_ok());
    }

    #[test]
    fn discovery_and_read_errors_keep_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");
        let error = collect_files(&missing, &mut Vec::new()).unwrap_err();
        assert!(error.to_string().contains(&missing.display().to_string()));
        let script = dir.path().join("Limiter.m1scr");
        // A file disappearing after enumeration is a deterministic read failure.
        let project = Project::from_xml(DATAFLOW_PROJECT).unwrap();
        let error =
            collect_scripts(&project, dir.path(), std::slice::from_ref(&script)).unwrap_err();
        assert!(error.to_string().contains(&script.display().to_string()));
    }

    #[test]
    fn duplicate_used_basenames_fail_deterministically() {
        let dir = tempfile::tempdir().unwrap();
        let project = Project::from_xml(DATAFLOW_PROJECT).unwrap();
        let mut paths = Vec::new();
        for sub in ["scripts", "backup"] {
            std::fs::create_dir(dir.path().join(sub)).unwrap();
            let path = dir.path().join(sub).join("Limiter.m1scr");
            std::fs::write(
                &path,
                if sub == "backup" {
                    "Speed = Limited;"
                } else {
                    "Limited = Speed;"
                },
            )
            .unwrap();
            paths.push(path);
        }
        let first = collect_scripts(&project, dir.path(), &paths)
            .unwrap_err()
            .to_string();
        paths.reverse();
        let second = collect_scripts(&project, dir.path(), &paths)
            .unwrap_err()
            .to_string();
        assert_eq!(first, second);
        assert!(first.contains("ambiguous script Limiter.m1scr"));
        assert!(first.contains("backup"));
        assert!(first.contains("scripts"));
    }

    #[test]
    fn explicit_relative_filename_selects_its_source() {
        let dir = tempfile::tempdir().unwrap();
        let xml = DATAFLOW_PROJECT.replace(
            "Filename=\"Limiter.m1scr\"",
            "Filename=\"scripts/Limiter.m1scr\"",
        );
        let project = Project::from_xml(&xml).unwrap();
        let mut paths = Vec::new();
        for sub in ["scripts", "backup"] {
            std::fs::create_dir(dir.path().join(sub)).unwrap();
            let path = dir.path().join(sub).join("Limiter.m1scr");
            std::fs::write(&path, sub).unwrap();
            paths.push(path);
        }
        assert_eq!(
            collect_scripts(&project, dir.path(), &paths).unwrap(),
            vec![("scripts/Limiter.m1scr".into(), "scripts".into())]
        );
    }

    // --- M5: schedule edges + function-rate grouping ---------------------------
    //
    // A project with rated functions. `Ctrl` and `Aux` are both triggered at
    // 100 Hz via `<Props SelectedTrigger="…Events.On 100Hz">` (which the symbol
    // table parses into `call_rate_hz == 100.0`); `Slow` runs at 50 Hz. `Both`
    // carries BOTH a 200 Hz call rate and a 1 Hz default log rate so the
    // `call_rate_hz`-over-`log_rate_hz` preference can be asserted. `Init` has no
    // resolvable rate (`On Startup`) and so must not get a schedule edge.
    const SCHEDULE_PROJECT: &str = r#"<?xml version="1.0"?>
<MoTeCM1BuildSession>
 <Project Name="Demo" TargetHardware="ecu120">
  <ComponentStream><List>
   <Component Classname="BuiltIn.GroupCompound" Name="Root.Engine"/>
   <Component Classname="BuiltIn.FuncUser" Filename="Ctrl.m1scr" Name="Root.Engine.Ctrl"><Props SelectedTrigger="Parent.Parent.Events.On 100Hz"/></Component>
   <Component Classname="BuiltIn.FuncUser" Filename="Aux.m1scr" Name="Root.Engine.Aux"><Props SelectedTrigger="Parent.Parent.Events.On 100Hz"/></Component>
   <Component Classname="BuiltIn.FuncUser" Filename="Slow.m1scr" Name="Root.Engine.Slow"><Props SelectedTrigger="Parent.Parent.Events.On 50Hz"/></Component>
   <Component Classname="BuiltIn.FuncUser" Filename="Both.m1scr" Name="Root.Engine.Both"><Props SelectedTrigger="Parent.Parent.Events.On 200Hz" DefaultLogRate="1S"/></Component>
   <Component Classname="BuiltIn.FuncUser" Filename="Init.m1scr" Name="Root.Engine.Init"><Props SelectedTrigger="Parent.Parent.Events.On Startup"/></Component>
  </List></ComponentStream>
 </Project>
</MoTeCM1BuildSession>"#;

    #[test]
    fn function_rate_drives_schedule_edge() {
        // A FuncUser whose `SelectedTrigger` resolves to a 100 Hz clock
        // (`call_rate_hz == 100.0`) must be wired to a single `Clock@100Hz` node
        // via a Schedule edge, oriented clock -> function ("this fn runs at this
        // rate"). The clock id strips the trailing `.0` (100, not 100.0).
        let project = Project::from_xml(SCHEDULE_PROJECT).unwrap();
        let model = build_model(&project, None);

        // The function node carries the call rate.
        let ctrl = model
            .nodes
            .iter()
            .find(|n| n.id == "Root.Engine.Ctrl")
            .expect("Ctrl function node present");
        assert_eq!(ctrl.kind, NodeKind::Function, "Ctrl is a function node");
        assert_eq!(
            ctrl.rate_hz,
            Some(100.0),
            "Ctrl's call_rate_hz reaches the node; got {:?}",
            ctrl.rate_hz
        );

        // The synthetic clock node exists exactly once, with a stable id.
        let clock_count = model.nodes.iter().filter(|n| n.id == "Clock@100Hz").count();
        assert_eq!(
            clock_count, 1,
            "exactly one Clock@100Hz node; nodes = {:?}",
            model.nodes
        );

        // The Schedule edge runs clock -> function.
        assert!(
            model.edges.iter().any(|e| e.from == "Clock@100Hz"
                && e.to == "Root.Engine.Ctrl"
                && e.kind == EdgeKind::Schedule),
            "Clock@100Hz -> Root.Engine.Ctrl Schedule edge; edges = {:?}",
            model.edges
        );
    }

    #[test]
    fn function_rate_prefers_call_rate_over_log_rate() {
        // `Both` carries call_rate_hz == 200 and log_rate_hz == 1. `build_node`
        // does `call_rate_hz.or(log_rate_hz)`, so the node's rate — and thus its
        // clock — must be 200 Hz, never 1 Hz.
        let project = Project::from_xml(SCHEDULE_PROJECT).unwrap();
        let model = build_model(&project, None);

        let both = model
            .nodes
            .iter()
            .find(|n| n.id == "Root.Engine.Both")
            .expect("Both function node present");
        assert_eq!(
            both.rate_hz,
            Some(200.0),
            "call_rate_hz (200) preferred over log_rate_hz (1); got {:?}",
            both.rate_hz
        );

        // It is scheduled by the 200 Hz clock and never by a 1 Hz clock.
        assert!(
            model.edges.iter().any(|e| e.from == "Clock@200Hz"
                && e.to == "Root.Engine.Both"
                && e.kind == EdgeKind::Schedule),
            "Clock@200Hz -> Both Schedule edge; edges = {:?}",
            model.edges
        );
        assert!(
            !model.edges.iter().any(|e| e.to == "Root.Engine.Both"
                && e.from == "Clock@1Hz"
                && e.kind == EdgeKind::Schedule),
            "no 1 Hz clock edge to Both; edges = {:?}",
            model.edges
        );
        assert!(
            !model.nodes.iter().any(|n| n.id == "Clock@1Hz"),
            "no spurious Clock@1Hz node; nodes = {:?}",
            model.nodes
        );
    }

    #[test]
    fn two_nodes_same_rate_share_one_clock() {
        // `Ctrl` and `Aux` both run at 100 Hz: they must share a single
        // `Clock@100Hz` node (the clock is deduped by rate), each with its own
        // Schedule edge from that one clock.
        let project = Project::from_xml(SCHEDULE_PROJECT).unwrap();
        let model = build_model(&project, None);

        let clock_count = model.nodes.iter().filter(|n| n.id == "Clock@100Hz").count();
        assert_eq!(
            clock_count, 1,
            "two 100 Hz nodes share ONE Clock@100Hz node; nodes = {:?}",
            model.nodes
        );

        let from_100hz = |to: &str| {
            model
                .edges
                .iter()
                .any(|e| e.from == "Clock@100Hz" && e.to == to && e.kind == EdgeKind::Schedule)
        };
        assert!(
            from_100hz("Root.Engine.Ctrl"),
            "Clock@100Hz -> Ctrl; edges = {:?}",
            model.edges
        );
        assert!(
            from_100hz("Root.Engine.Aux"),
            "Clock@100Hz -> Aux; edges = {:?}",
            model.edges
        );

        // Both edges hang off the single shared clock: exactly two Schedule edges
        // originate from Clock@100Hz.
        let edges_from_100hz = model
            .edges
            .iter()
            .filter(|e| e.from == "Clock@100Hz" && e.kind == EdgeKind::Schedule)
            .count();
        assert_eq!(
            edges_from_100hz, 2,
            "both 100 Hz functions wire to the one clock; edges = {:?}",
            model.edges
        );
    }

    #[test]
    fn unrated_nodes_have_no_schedule_edge() {
        // `Init` triggers `On Startup`, which has no resolvable rate
        // (`call_rate_hz == None`), and the bare Engine group has no rate either.
        // Neither may receive a Schedule edge, and no clock exists for them.
        let project = Project::from_xml(SCHEDULE_PROJECT).unwrap();
        let model = build_model(&project, None);

        // The Init node exists but carries no rate.
        let init = model
            .nodes
            .iter()
            .find(|n| n.id == "Root.Engine.Init")
            .expect("Init function node present");
        assert_eq!(
            init.rate_hz, None,
            "On Startup has no resolvable rate; got {:?}",
            init.rate_hz
        );

        // No Schedule edge targets the unrated Init function or the Engine group.
        assert!(
            !model.edges.iter().any(|e| e.kind == EdgeKind::Schedule
                && (e.to == "Root.Engine.Init" || e.to == "Root.Engine")),
            "no schedule edge to unrated nodes; edges = {:?}",
            model.edges
        );

        // Every Schedule edge points at a node that actually carries a rate.
        for edge in model.edges.iter().filter(|e| e.kind == EdgeKind::Schedule) {
            let target = model
                .nodes
                .iter()
                .find(|n| n.id == edge.to)
                .expect("schedule edge target is a real node");
            assert!(
                target.rate_hz.is_some(),
                "schedule edge {:?} targets an unrated node",
                edge
            );
        }
    }
}
