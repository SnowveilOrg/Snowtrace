//! snowtrace — Nix Configuration Intelligence 核心库。
//!
//! 库优先架构：CLI 与 HTML 报告均是本库的前端。
//! 公共 API 契约见仓库根 AGENTS.md，GraphIR schema 见 docs/design.md。

pub mod ir;
pub mod parse;
pub mod probe;
