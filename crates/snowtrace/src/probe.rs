//! 求值探针层：驱动 `nix eval` 的三段式分块架构（M0 spike 验证，Rust 移植）。
//!
//! M0 spike 已验证的硬性约束（详见 tests/probe/README.md）：
//! - `--impure` 是必须的（真实配置 import 绝对路径是常态）
//! - probe 表达式必须完全内联（pure eval 禁止 --apply 引用外部文件）
//! - definitions 系列字段禁止触碰（强制会引发逃逸 tryEval 的错误）
//! - 进程是唯一能隔离毒 thunk 的边界，因此分块物化按批独立进程
//!
//! 三段式：
//! 1. pass 1 单次 eval 枚举叶子路径（便宜、安全，不物化任何元数据）
//! 2. pass 2 并行按批物化叶子元数据（每批独立 `nix eval` 进程）
//! 3. pass 3 失败的批递归二分到单叶子，毒叶子标记 eval_error 不扩散

use std::collections::BTreeMap;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use serde::Deserialize;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ProbeError {
    #[error("nix eval failed: {0}")]
    EvalFailed(String),
    #[error("nix eval output is not valid json: {0}")]
    InvalidJson(String),
    #[error("failed to spawn nix: {0}")]
    Spawn(#[from] std::io::Error),
}

/// probe 遍历 options 树时必须跳过的内部键。
/// 注意 definitions/definitionsWithLocations 在此列表中——
/// 强制它们的任何部分会引发逃逸 tryEval 边界的求值错误（M0 实测）。
const INTERNAL_KEYS: &[&str] = &[
    "_type",
    "loc",
    "files",
    "value",
    "default",
    "isDefined",
    "highestPrio",
    "type",
    "options",
    "declarations",
    "declarationPositions",
    "definitions",
    "definitionsWithLocations",
    "valueMeta",
    "__toString",
];

/// pass 1 的枚举表达式：递归 walk options 树只收集叶子路径。
/// 整体不物化任何 option 元数据，因此不会因毒 thunk 崩溃。
fn enumerate_expr() -> String {
    let internal = INTERNAL_KEYS
        .iter()
        .map(|k| format!("\"{k}\""))
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        r#"
hosts:
let
  internalKeys = [ {internal} ];
  walk = prefix: attrs:
    let keysR = builtins.tryEval (builtins.deepSeq (builtins.attrNames attrs) (builtins.attrNames attrs));
    in if !keysR.success then [ prefix ]
    else
      if (builtins.tryEval (attrs._type or null)).value or null == "option" then [ prefix ]
      else builtins.concatLists (builtins.map
        (k: let cR = builtins.tryEval attrs.${{k}}; in
          if !cR.success then [ (prefix + "." + k) ]
          else if builtins.isAttrs cR.value then walk (if prefix == "" then k else prefix + "." + k) cR.value
          else [])
        (builtins.filter (k: !builtins.elem k internalKeys) keysR.value));
in walk "" hosts.options
"#
    )
}

/// pass 2 的分块物化表达式。每叶子独立 tryEval 边界：
/// 毒叶子字段为 null 而不是炸掉整批。
/// 字段白名单是 M0 实测的安全集合；definitions 计数曾实测不稳定,
/// v0.1 不导出（default 由静态层从源码提取）。
fn chunk_expr(leaves: &[String]) -> String {
    let leaves_nix = leaves
        .iter()
        .map(|p| format!("\"{p}\""))
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        r#"
hosts:
let
  tryVal = v: let r = builtins.tryEval (builtins.deepSeq v v); in if r.success then r.value else null;
  nav = path:
    let
      parts = builtins.filter builtins.isString (builtins.split "\\." path);
      step = acc: k: if acc == null then null
                     else if !(builtins.isAttrs acc) then null
                     else (builtins.tryEval acc.${{k}}).value or null;
    in builtins.foldl' step hosts.options parts;
  extract = path:
    let opt = nav path;
    in {{
      name = path;
      value =
        if opt == null then {{ missing = true; }}
        else {{
          files = tryVal (opt.files or []);
          highestPrio = tryVal (opt.highestPrio or null);
          isDefined = tryVal (opt.isDefined or false);
          typeName = tryVal ((opt.type or {{}}).name or null);
          declPos = tryVal (map (p: if p == null then null else {{ file = p.file or "?"; line = p.line or 0; }}) (opt.declarationPositions or []));
        }};
    }};
in builtins.listToAttrs (map extract [ {leaves_nix} ])
"#
    )
}

/// 执行一次 `nix eval --impure --json --apply <expr>` 并返回原始 JSON 文本。
pub fn nix_eval_apply(flake_ref: &str, apply_expr: &str) -> Result<String, ProbeError> {
    let output = Command::new("nix")
        .args([
            "eval", "--impure", flake_ref, "--json", "--apply", apply_expr,
        ])
        .output()?;
    if !output.status.success() {
        return Err(ProbeError::EvalFailed(
            String::from_utf8_lossy(&output.stderr).trim().to_string(),
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// 枚举 flake 中的主机名（pass 0，成本约 0.4s，已实测）。
pub fn enumerate_hosts(flake_path: &str) -> Result<Vec<String>, ProbeError> {
    let raw = nix_eval_apply(
        &format!("{flake_path}#nixosConfigurations"),
        "builtins.attrNames",
    )?;
    serde_json::from_str(&raw).map_err(|e| ProbeError::InvalidJson(e.to_string()))
}

/// 单个叶子的 probe 结果。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeLeaf {
    /// 定义此 option 的模块文件（evaluated 事实）
    #[serde(default)]
    pub files: Option<Vec<String>>,
    /// 模块系统 merge 后的最高优先级数值（越小越优先）
    #[serde(default)]
    pub highest_prio: Option<i64>,
    /// 是否有定义（false 表示只声明未定义）
    #[serde(default)]
    pub is_defined: Option<bool>,
    /// option 类型名
    #[serde(default)]
    pub type_name: Option<String>,
    /// 声明位置（nixpkgs 侧声明的精确位置——静态层看不到的价值增量）
    #[serde(default)]
    pub decl_pos: Option<Vec<Option<DeclPos>>>,
    /// pass 1 枚举出但 pass 2 导航不到（动态 key 等边角）
    #[serde(default)]
    pub missing: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DeclPos {
    /// nix 侧 file/line 都可能为 null——`p.line or 0` 只在属性缺失时生效,
    /// null 值原样通过(M3 实测踩坑:Python json 无类型校验掩盖了这一点)。
    #[serde(default)]
    pub file: Option<String>,
    #[serde(default)]
    pub line: Option<u32>,
}

/// 一个主机的完整 probe 结果。
#[derive(Debug)]
pub struct HostProbe {
    /// 叶子路径 → 元数据。毒叶子不在此 map 而在 poisoned 列表。
    pub leaves: BTreeMap<String, ProbeLeaf>,
    /// 求值彻底失败的毒叶子（批二分到单叶子仍失败）
    pub poisoned: Vec<String>,
    /// pass 1 枚举出的叶子总数
    pub total_enumerated: usize,
    pub enumerate_secs: f64,
    pub materialize_secs: f64,
}

/// 轻量 eval 预热 flake 缓存(忽略结果与错误——真正的错误在正式 pass 报告)。
fn prefetch_flake(flake_ref: &str) {
    let _ = nix_eval_apply(flake_ref, "_: true");
}

/// pass 1：枚举叶子路径。
pub fn enumerate_leaves(flake_ref: &str) -> Result<Vec<String>, ProbeError> {
    let raw = nix_eval_apply(flake_ref, &enumerate_expr())?;
    serde_json::from_str(&raw).map_err(|e| ProbeError::InvalidJson(e.to_string()))
}

/// 物化单批叶子。整批失败（进程级错误）返回 Err——调用方负责二分。
fn materialize_chunk(
    flake_ref: &str,
    paths: &[String],
) -> Result<BTreeMap<String, ProbeLeaf>, ProbeError> {
    let expr = chunk_expr(paths);
    // 偶发的基础设施失败(如并发 fetch 竞争)重试一次;
    // 真毒 thunk 是确定性的,重试无成本以外的损失
    match nix_eval_apply(flake_ref, &expr) {
        Ok(raw) => serde_json::from_str(&raw).map_err(|e| ProbeError::InvalidJson(e.to_string())),
        Err(first_err) => {
            let raw = nix_eval_apply(flake_ref, &expr).map_err(|_| first_err)?;
            serde_json::from_str(&raw).map_err(|e| ProbeError::InvalidJson(e.to_string()))
        }
    }
}

/// pass 2+3：并行批量物化，失败批迭代细化到单叶子。
///
/// 进程隔离是唯一能隔离毒 thunk 的边界（M0 结论）——单批一个进程。
/// 默认 6 并发 / 批 200 叶子,与 spike 实测参数一致。
///
/// 细化策略:串行递归二分在毒批上会吃掉 ~30s/批(M0 实测)。
/// 这里改为迭代式——失败的批对半切开后重新投入并行队列,
/// 毒批的细化与其他批的物化并行进行,墙钟时间不再被单个毒批主导。
pub fn materialize_all(flake_ref: &str, paths: &[String], batch_size: usize) -> ProbeOutcome {
    let mut leaves = BTreeMap::new();
    let mut poisoned = Vec::new();

    // 待处理批队列:首轮整批,失败批对半切后回炉
    let mut pending: Vec<Vec<String>> = paths.chunks(batch_size).map(<[String]>::to_vec).collect();

    // 单叶子失败即毒叶子,终止细化
    while !pending.is_empty() {
        let debug = std::env::var_os("SNOWTRACE_DEBUG").is_some();
        let results = parallel_map(&pending, |batch| {
            let r = materialize_chunk(flake_ref, batch);
            if debug {
                if let Err(e) = &r {
                    eprintln!(
                        "[probe] batch of {} failed (first={}): {}",
                        batch.len(),
                        batch.first().map(String::as_str).unwrap_or(""),
                        e.to_string().chars().take(300).collect::<String>()
                    );
                }
            }
            r
        });
        let mut next_round = Vec::new();
        for (batch, result) in pending.iter().zip(results) {
            match result {
                Ok(data) => leaves.extend(data),
                Err(_) if batch.len() == 1 => poisoned.push(batch[0].clone()),
                Err(_) => {
                    let mid = batch.len() / 2;
                    next_round.push(batch[..mid].to_vec());
                    next_round.push(batch[mid..].to_vec());
                }
            }
        }
        pending = next_round;
    }

    ProbeOutcome { leaves, poisoned }
}

pub struct ProbeOutcome {
    pub leaves: BTreeMap<String, ProbeLeaf>,
    pub poisoned: Vec<String>,
}

/// std-only 的并行 map:固定 6 工作线程,索引游标取任务。
fn parallel_map<T, R, F>(items: &[T], f: F) -> Vec<R>
where
    T: Sync,
    R: Send,
    F: Fn(&T) -> R + Sync,
{
    if items.is_empty() {
        return Vec::new();
    }
    let results: Vec<Mutex<Option<R>>> = (0..items.len()).map(|_| Mutex::new(None)).collect();
    let cursor = AtomicUsize::new(0);
    let workers = 6.min(items.len());
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let i = cursor.fetch_add(1, Ordering::Relaxed);
                if i >= items.len() {
                    break;
                }
                let r = f(&items[i]);
                *results[i].lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
            });
        }
    });
    results
        .into_iter()
        .map(|m| {
            m.into_inner()
                .unwrap_or_default()
                .expect("all tasks completed")
        })
        .collect()
}

/// 完整 probe 一个主机（pass 1 + pass 2/3）。
pub fn probe_host(flake_path: &str, host: &str) -> Result<HostProbe, ProbeError> {
    let flake_ref = format!("{flake_path}#nixosConfigurations.{host}");

    // 预取:轻量 eval 让 nix 先把 flake 的 git input 拉入缓存。
    // 否则 pass 2 的并行批会同时 fetch 同一 input,锁竞争导致整批
    // "fetching git input" 偶发失败(M3 实测)——这不是叶子问题。
    prefetch_flake(&flake_ref);

    let t0 = Instant::now();
    let paths = enumerate_leaves(&flake_ref)?;
    let t1 = Instant::now();

    let outcome = materialize_all(&flake_ref, &paths, 200);
    let t2 = Instant::now();

    Ok(HostProbe {
        total_enumerated: paths.len(),
        leaves: outcome.leaves,
        poisoned: outcome.poisoned,
        enumerate_secs: t1.duration_since(t0).as_secs_f64(),
        materialize_secs: t2.duration_since(t1).as_secs_f64(),
    })
}
