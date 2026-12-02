//! snowtrace — Nix Configuration Intelligence 核心库。
//!
//! 库优先架构：CLI 与 HTML 报告均是本库的前端。
//! 公共 API 契约见仓库根 AGENTS.md，GraphIR schema 见 docs/design.md。

pub mod analyze;
pub mod ir;
pub mod merge;
pub mod module;
pub mod parse;
pub mod probe;
pub mod report;

pub use analyze::{
    analyze_path, analyze_path_with_opts, extract_flake_hosts, provenance, Provenance,
};
