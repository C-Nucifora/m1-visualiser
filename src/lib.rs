// SPDX-License-Identifier: GPL-3.0-or-later
//! `m1-visualiser` — an interactive structural graph/visualiser for MoTeC M1
//! projects.
//!
//! Architecture mirrors `m1-doc`: a [`loader`] turns a loaded `m1-typecheck`
//! project into a toolchain-agnostic [`model::GraphModel`], which the renderers
//! ([`dot`], [`json`], [`html`]) consume. Only [`loader`] touches `m1-typecheck`
//! / `m1-core` types; symmetrically, only [`eval`] touches `m1-eval` — it is the
//! airlock that turns an `m1-eval` trace into a model-side [`model::Overlay`].
//!
//! v1 is structural-first and covers all four edge types — data-flow,
//! table-axis, hierarchy and schedule (see [`model::EdgeKind`]) — plus the
//! interactive viewer (search, per-edge-kind filters, collapse/expand,
//! dependency-cone highlight). Optional overlays show evaluator and recorded
//! values on the same structural graph.

pub mod dataflow;
pub mod dot;
pub mod eval;
pub mod html;
pub mod json;
pub mod loader;
pub mod model;
pub mod review;
pub mod trace;
