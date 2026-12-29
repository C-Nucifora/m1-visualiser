# m1-visualiser

Interactive structural graph/visualiser for MoTeC M1 Build projects.

`m1-visualiser` turns a loaded M1 project into a graph an engineer can *see* —
how channels, parameters, constants, tables, and functions relate — rather than
reading it out of XML. The primary output is a single **self-contained
interactive HTML file** (vendored offline Cytoscape; no server, no network);
Graphviz **DOT** and a **JSON** graph are also produced for pipelines, diffing,
and other renderers.

It is a sibling tool to [`m1-doc`](https://github.com/C-Nucifora/m1-doc)
(project documentation) and [`m1-eval`](https://github.com/C-Nucifora/m1-eval)
(the evaluator), built on the same toolchain
([`m1-core`](https://github.com/C-Nucifora/m1-core) /
[`m1-typecheck`](https://github.com/C-Nucifora/m1-typecheck)).

## Install

Prebuilt binaries for Linux/macOS/Windows are attached to each
[release](../../releases) (with `SHA256SUMS` and GitHub build provenance), or
build from source:

```sh
cargo install --git https://github.com/C-Nucifora/m1-visualiser --tag vX.Y.Z
```

## Quick start

```sh
# From anywhere inside a project (nearest Project.m1prj upward, or $M1_PROJECT):
m1-visualiser                          # writes m1-graph.html
m1-visualiser --format dot             # Graphviz DOT
m1-visualiser --format json            # JSON graph
m1-visualiser --project path/to/Project.m1prj --out graph.html
```

The structural graph models four edge kinds: **data-flow** (a function reads
one symbol, writes another), **table-axis** (a table's input axes and output
`.Value`), **hierarchy** (group containment — collapsible compound nodes in the
HTML viewer), and **schedule** (which event clock triggers which function).

## Value and diff overlays (experimental)

Numeric overlays run the project through `m1-eval` and paint computed values
(or counterfactual diffs) onto the graph:

```sh
m1-visualiser --overlay-scenario run.toml            # values from a scenario
m1-visualiser --overlay-log run.csv                  # values from a recorded log
m1-visualiser --overlay-log run.csv \
  --override "Root.Engine.Sensor=95.0"               # diff of the override's cone
m1-visualiser --overlay-log run.ld ...               # .ld needs --features ld
```

`--at-time SECONDS` opens the viewer's scrubber at a given tick (default: the
last tick).

### Inspect a saved trace

Run these commands against the same project that produced the trace.

```sh
m1-visualiser --overlay-trace run.json --out trace.html
m1-visualiser --overlay-trace run.csv --at-time 0.25 --format dot
m1-visualiser --overlay-trace run.json --format csv --out channels.csv
```

`--overlay-trace` accepts evaluator JSON with a `time` array and a `channels`
object or a CSV whose first column is `time`. Times must increase strictly.
Each channel needs one cell per tick. JSON `null` and empty CSV cells leave a
gap, including before the first write. For a sparse run, use an evaluator
that supports `--trace-format aligned`. Its version 2 JSON also records which
samples came from external inputs. Short columns in older compact JSON lack
tick positions and are rejected. Use JSON to preserve the distinction
between strings, numbers and booleans.

For scenarios with a `simulation` table, run `m1-eval` with
`--trace-format aligned` and open the result with `--overlay-trace`.
The evaluator bundled with this visualiser predates the virtual hardware
models. For two calibrations, save a trace for each and use `--compare-trace`.

Recorded logs use a different rule. `--overlay-log` starts a channel at its
first sample, then holds that value until the next sample. CSV export writes
every tick and leaves missing values blank. Keep graphs and CSVs private if
they contain project data.

### Compare runs, times or calibrations

```sh
m1-visualiser --overlay-trace current.json --compare-trace previous.json
m1-visualiser --overlay-trace run.json --compare-time 0.1 --at-time 0.2
m1-visualiser --overlay-scenario run.toml --config current.m1cfg \
  --compare-config previous.m1cfg --format csv --out changes.csv
```

The viewer highlights every node that changed during the run. Click a node
to see its reference and current value at the selected tick. The signed
delta is current minus reference. A missing sample on one side still counts
as a change. Only pairs of numbers have a delta.

`--compare-trace` compares matching ticks and requires identical time axes.
`--compare-time` fixes the reference at its nearest tick, with ties going to
the earlier tick. Use it alone to inspect two times in one run, or alongside
a second trace to compare runs with different sampling rates.
`--compare-config` runs the same scenario with both calibrations. Leave the
parameters under test out of the scenario inputs so the evaluator reads
their calibrated values. CSV columns are grouped by node as `before`,
`after` and `delta`.

### Inspect a failed check or historical change

```sh
m1-visualiser --failure m1-failure.json --overlay-trace run.json --out failure.html
m1-visualiser --impact m1-impact.json --out impact.html
```

Use the same project and run that produced the reports. Both flags accept
version 1 JSON and work with HTML, JSON and DOT. The viewer marks failures
in red. **Go to failure** reveals the channel and jumps to the failed tick.
The viewer opens there by default unless you supply `--at-time`. Checks
without a channel, such as a missing CAN frame, still show a summary.

**Next change** steps through edits and observed channel differences.
Table edits show the zero-based X, Y and Z coordinates after the field
name, such as `Body.Value[0,1,0]`. JSON exports keep those coordinates in `site`.
A dashed orange border marks potential impact. A purple border marks an
observed change. Failed channel limits appear in red. Select a node to
see the values and the first differing tick. You can supply either report
without a trace for a structural review.

The visualiser never opens paths named in a report. It omits replay paths
and diagnostic details from the graph. The graph still contains case names,
project symbols and values. Keep it private. On Unix, report annotations
restrict the output file to its owner, including when replacing a shared file.

**Numeric overlays inherit the evaluator's limitations and should be treated as
experimental.** `m1-eval` models the project's *schedule*, not the ECU itself
(no execution budgets, stalls, preemption, or watchdogs), and its offline
whole-project runs are only as good as the scenario driving them — see
[m1-eval's README](https://github.com/C-Nucifora/m1-eval#readme) for the
fail-loud contract and the `allow_default_inputs` opt-in. Do not use overlay
numbers for calibration, safety, or behavioural validation. The structural
graph carries no such caveat — it reflects the project as parsed.

## Scope and limitations

- **Read-only.** The visualiser never modifies a project. Structured edits
  belong to [`m1-project`](https://github.com/nedlane/m1-project). Output writes
  replace a generated file atomically and reject symlinks or aliases of loaded
  inputs, including hardlinks.
- **Structure from the symbol table.** Nodes/edges come from `m1-typecheck`'s
  symbol model plus per-script CST analysis; anything that model cannot resolve
  (e.g. `$(…)`-parameterised triggers) is absent from the graph rather than
  guessed. Discovery/read errors and ambiguous used script basenames fail the
  export. An explicit relative script filename selects its exact source.
  The graph and live overlays skip Git metadata and directories belonging
  to a nested `Project.m1prj`. They reject symlinked project files, scripts,
  databases, calibrations and source directories. For live overlays, the
  visualiser copies the project file and its scripts and CAN databases to
  a private temporary directory and removes it as soon as the evaluator
  finishes loading. It reads the calibration in place. The bundled
  evaluator needs bare script names with a lowercase `.m1scr` suffix in
  the project XML. Use `--overlay-trace` for other declarations.
- **User calls.** A project function/method whose result is used contributes a
  dependency into its caller. Builtin callees stay excluded. Side-effect-only
  calls do not have an activation or ordering model in this graph.
- **Self-contained HTML.** The viewer embeds a vendored Cytoscape and escapes
  all project-derived strings; it makes no network requests.

## Build and test

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --all -- --check
node tests/viewer.cjs
```

## License

GPL-3.0 — see [LICENSE](LICENSE).

## Trademark

Independent, community-built open-source tooling for the MoTeC® M1 script
language. Not affiliated with, authorised, or endorsed by MoTeC Pty Ltd.
"MoTeC" and "M1" are trademarks of MoTeC Pty Ltd.
