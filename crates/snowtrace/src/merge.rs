//! 合并层：probe 事实与静态推断的交叉验证与融合。
//!
//! 混合架构的核心价值在此闭环：
//! - probe 的 `highestPrio` 是模块系统 merge 后的求值事实，用于校验/修正
//!   静态层的赢家预测（静态预测基于 priority 表，无法感知同优先级 merge 语义）
//! - probe 的 `declPos`/`type_name`/`files` 补充静态层盲区
//!   （nixpkgs 声明位置、evaluated 类型、非仓库文件集合）
//! - 交叉验证失败的诊断绝不丢弃数据——按 design.md 原则，两路证据都保留，
//!   confidence 字段表明各自来源
//!
//! 可信度升级规则（v0.1）：
//! - option 节点在任一宿主被 probe 命中即升级 confidence = evaluated
//!   （同一 option 在不同宿主的定义集可能不同，但节点级置信度是粗粒度的）

use std::collections::BTreeMap;

use crate::ir::{Confidence, EdgeKind, GraphIr, Span};
use crate::probe::HostProbe;

/// 一次合并的诊断产出。
#[derive(Debug, Default)]
pub struct MergeDiagnostics {
    /// 静态预测赢家与 probe highestPrio 不一致的 option（数量）
    pub winner_mismatches: Vec<WinnerMismatch>,
    /// probe 枚举出但静态层完全没见过的 option
    /// （定义在非仓库模块，如 nixpkgs 内或 inline 模块）
    pub probe_only: Vec<String>,
    /// 毒叶子（透传）
    pub poisoned: Vec<String>,
}

#[derive(Debug)]
pub struct WinnerMismatch {
    pub option: String,
    pub probe_highest_prio: i64,
    pub static_winning_prio: u32,
}

/// 把一个宿主的 probe 结果合并进 IR。
/// host_modules 是该宿主机 includes 的模块集合（仓库相对路径）。
pub fn merge_probe(
    ir: &mut GraphIr,
    _host: &str,
    probe: &HostProbe,
    host_modules: &std::collections::BTreeSet<String>,
) -> MergeDiagnostics {
    let mut diag = MergeDiagnostics {
        poisoned: probe.poisoned.clone(),
        ..Default::default()
    };

    // 宿主闭包内 defines 边索引: option 路径 → 边下标列表
    let mut defines_idx: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, edge) in ir.edges.iter().enumerate() {
        if edge.kind != EdgeKind::Defines {
            continue;
        }
        if host_modules.contains(&edge.from) {
            defines_idx.entry(edge.to.clone()).or_default().push(i);
        }
    }

    for (leaf_path, leaf) in &probe.leaves {
        // 跳过导航失败的叶子
        if leaf.missing == Some(true) {
            continue;
        }

        let edge_indices = defines_idx.get(leaf_path);

        match edge_indices {
            None => {
                diag.probe_only.push(leaf_path.clone());
            }
            Some(indices) => {
                // 交叉验证赢家:probe highestPrio 是 merge 后的事实
                if let Some(hp) = leaf.highest_prio {
                    let defined = leaf.is_defined.unwrap_or(false);
                    if defined {
                        reconcile_winner(ir, indices, hp, leaf_path, &mut diag);
                    }
                }
                // 命中即升级 confidence:这些边的归属被 evaluated 事实支持
                for &i in indices {
                    ir.edges[i].confidence = Some(Confidence::Evaluated);
                }
                // option 节点升级 + probe 增量字段
                let node = ir.nodes.options.entry(leaf_path.clone()).or_default();
                node.confidence = Some(Confidence::Evaluated);
                if node.type_name.is_none() {
                    node.type_name = leaf.type_name.clone().filter(|t| !t.is_empty());
                }
                if let Some(decl_positions) = &leaf.decl_pos {
                    for dp in decl_positions.iter().flatten() {
                        let span = Span {
                            file: dp.file.clone().unwrap_or_else(|| "?".to_string()),
                            line: dp.line.unwrap_or(0),
                            col: 1,
                        };
                        if !node.declared_in.contains(&span) {
                            node.declared_in.push(span);
                        }
                    }
                }
            }
        }
    }

    diag
}

/// 用 probe 的 highestPrio 修正赢家标记。
/// 规则:NixOS merge 事实 = priority 最小的定义赢,数值即 highestPrio。
/// 若静态预测与事实一致,仅打 confidence;不一致则修正 winner 并记录诊断。
fn reconcile_winner(
    ir: &mut GraphIr,
    indices: &[usize],
    highest_prio: i64,
    leaf_path: &str,
    diag: &mut MergeDiagnostics,
) {
    // 找静态 priority 等于 highestPrio 的边——evaluated 赢家
    let mut any_winner = false;
    let mut static_winning_prio = u32::MAX;
    for &i in indices {
        let edge = &mut ir.edges[i];
        let matches = edge.priority.map(|p| p as i64) == Some(highest_prio);
        edge.winner = Some(matches);
        if matches {
            any_winner = true;
        }
        if let Some(p) = edge.priority {
            static_winning_prio = static_winning_prio.min(p);
        }
    }
    // 同优先级平局或多个定义同 priority 时多个 winner=true 是合法的
    // (NixOS 对可 merge 类型合并,对标量报错——probe 存活即说明 merge 成功)
    if !any_winner && static_winning_prio != u32::MAX {
        diag.winner_mismatches.push(WinnerMismatch {
            option: leaf_path.to_string(),
            probe_highest_prio: highest_prio,
            static_winning_prio,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Edge, GraphIr};
    use crate::probe::ProbeLeaf;
    use std::collections::{BTreeMap, BTreeSet};

    fn ir_with_defines() -> GraphIr {
        let mut ir = GraphIr::default();
        // services.x.port:host mkForce(50) / module bare(100) / defaults mkDefault(1000)
        for (from, prio) in [("host.nix", 50u32), ("mod.nix", 100), ("def.nix", 1000)] {
            ir.edges.push(Edge {
                kind: EdgeKind::Defines,
                from: from.to_string(),
                to: "services.x.port".to_string(),
                span: None,
                priority: Some(prio),
                condition_raw: None,
                winner: Some(prio == 50), // 静态预测:mkForce 赢
                confidence: None,
                conditional: None,
            });
        }
        ir
    }

    fn probe_leaf(prio: i64) -> ProbeLeaf {
        ProbeLeaf {
            files: None,
            highest_prio: Some(prio),
            is_defined: Some(true),
            type_name: Some("port".to_string()),
            decl_pos: None,
            missing: None,
        }
    }

    fn host_modules() -> BTreeSet<String> {
        ["host.nix", "mod.nix", "def.nix"]
            .iter()
            .map(|s| s.to_string())
            .collect()
    }

    #[test]
    fn probe_confirms_static_winner() {
        let mut ir = ir_with_defines();
        let mut leaves = BTreeMap::new();
        leaves.insert("services.x.port".to_string(), probe_leaf(50));
        let probe = HostProbe {
            leaves,
            poisoned: vec![],
            total_enumerated: 1,
            enumerate_secs: 0.0,
            materialize_secs: 0.0,
        };
        let diag = merge_probe(&mut ir, "h", &probe, &host_modules());
        assert!(diag.winner_mismatches.is_empty());
        let winners: Vec<bool> = ir.edges.iter().map(|e| e.winner.unwrap()).collect();
        assert_eq!(winners, vec![true, false, false]);
        // confidence 升级为 evaluated
        assert!(ir
            .edges
            .iter()
            .all(|e| e.confidence == Some(Confidence::Evaluated)));
    }

    #[test]
    fn probe_corrects_wrong_static_prediction() {
        // 场景:静态 winner 表正确但有人 mkOverride 90——
        // 静态表内 priority 90 静态预测正确时 probe 只是确认;
        // 真正的修正在于静态完全没看到的外部定义(nixpkgs 侧)。
        // 这里测试 mismatch 诊断路径:静态最小 priority=50 但 probe 说 winner=75
        // (例如静态漏掉了一个 mkOverride 75 的 import)
        let mut ir = ir_with_defines();
        let mut leaves = BTreeMap::new();
        leaves.insert("services.x.port".to_string(), probe_leaf(75));
        let probe = HostProbe {
            leaves,
            poisoned: vec![],
            total_enumerated: 1,
            enumerate_secs: 0.0,
            materialize_secs: 0.0,
        };
        let diag = merge_probe(&mut ir, "h", &probe, &host_modules());
        assert_eq!(diag.winner_mismatches.len(), 1);
        assert_eq!(diag.winner_mismatches[0].probe_highest_prio, 75);
        // 所有 defines 边 winner 修正为 false(都不是 evaluated 赢家)
        assert!(ir.edges.iter().all(|e| e.winner == Some(false)));
    }

    #[test]
    fn probe_only_options_noted_not_dropped() {
        let mut ir = ir_with_defines();
        let mut leaves = BTreeMap::new();
        leaves.insert("nixpkgs.only.option".to_string(), probe_leaf(100));
        let probe = HostProbe {
            leaves,
            poisoned: vec!["bad.leaf".to_string()],
            total_enumerated: 2,
            enumerate_secs: 0.0,
            materialize_secs: 0.0,
        };
        let diag = merge_probe(&mut ir, "h", &probe, &host_modules());
        assert_eq!(diag.probe_only, vec!["nixpkgs.only.option"]);
        assert_eq!(diag.poisoned, vec!["bad.leaf"]);
    }

    #[test]
    fn edges_outside_host_closure_not_touched() {
        let mut ir = ir_with_defines();
        let mut leaves = BTreeMap::new();
        leaves.insert("services.x.port".to_string(), probe_leaf(50));
        let probe = HostProbe {
            leaves,
            poisoned: vec![],
            total_enumerated: 1,
            enumerate_secs: 0.0,
            materialize_secs: 0.0,
        };
        // 空闭包:host 不含这些模块
        let diag = merge_probe(&mut ir, "h", &probe, &BTreeSet::new());
        assert_eq!(diag.probe_only, vec!["services.x.port"]);
        assert!(ir.edges.iter().all(|e| e.confidence.is_none()));
    }
}
