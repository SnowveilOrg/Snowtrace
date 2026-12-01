//! GraphIR —— 核心数据契约（schema v1）。
//!
//! 本模块的类型即对外公共接口，破坏性变更必须升 `SCHEMA_VERSION`，
//! 演进只允许向后兼容（新增 `Option` 字段）。详见 docs/design.md 第 3.3 节。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// 当前 GraphIR schema 版本。
pub const SCHEMA_VERSION: u32 = 1;

/// provenance 记录的可信度：求值探针确认 vs 纯静态推断。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Confidence {
    Evaluated,
    Static,
}

/// 源码位置，精确到行列——provenance 的命根子。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    pub file: String,
    pub line: u32,
    pub col: u32,
}

/// option 声明节点（扁平路径 key 对应的值）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OptionNode {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub declared_in: Vec<Span>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub type_name: Option<String>,
    /// default 提取在 spike 中证实不稳定，v0.1 由静态层从源码提取表达式原文。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_expr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<Confidence>,
}

/// 模块节点（通常对应一个 .nix 文件）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModuleNode {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<String>,
}

/// 主机节点。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HostNode {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    /// host 来源：eval 枚举 or 静态推断。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Confidence>,
}

/// 五类边，schema 契约固定，不得新增种类而不升版本。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EdgeKind {
    /// module 给 option 赋值
    Defines,
    /// module 声明 option（mkOption）
    Declares,
    /// module import 另一 module
    Imports,
    /// module 读取 config.x（引用）
    References,
    /// host 包含 module
    Includes,
}

/// priority 重建规则（与 NixOS 模块系统语义一致，数值越小越优先）。
pub mod priority {
    pub const MK_FORCE: u32 = 50;
    pub const BARE: u32 = 100;
    pub const MK_DEFAULT: u32 = 1000;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Edge {
    pub kind: EdgeKind,
    pub from: String,
    pub to: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<Span>,
    /// defines 边专用：priority（mkForce=50/裸赋值=100/mkDefault=1000/mkOverride N=N）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<u32>,
    /// mkIf 条件原文表达式字符串，v0.1 不求值
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition_raw: Option<String>,
    /// 求值层确认的赢家；败者为 false。静态层无法确定时为 None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub winner: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<Confidence>,
    /// imports 边专用：是否为条件 import（lib.optional 等）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conditional: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Nodes {
    #[serde(default)]
    pub options: BTreeMap<String, OptionNode>,
    #[serde(default)]
    pub modules: BTreeMap<String, ModuleNode>,
    #[serde(default)]
    pub hosts: BTreeMap<String, HostNode>,
    // packages 节点类型已在 schema 预留，v0.1 不填充
    #[serde(default)]
    pub packages: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphIr {
    pub schema_version: u32,
    #[serde(default)]
    pub nodes: Nodes,
    #[serde(default)]
    pub edges: Vec<Edge>,
}

impl Default for GraphIr {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            nodes: Nodes::default(),
            edges: Vec::new(),
        }
    }
}
