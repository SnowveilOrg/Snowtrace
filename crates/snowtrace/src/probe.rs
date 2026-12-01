//! 求值探针层：驱动 `nix eval` 的三段式分块架构。
//!
//! M0 spike 已验证的硬性约束（详见 tests/probe/README.md）：
//! - `--impure` 是必须的（真实配置 import 绝对路径是常态）
//! - probe 表达式必须完全内联（pure eval 禁止 --apply 引用外部文件）
//! - definitions 系列字段禁止触碰（强制会引发逃逸 tryEval 的错误）
//! - 进程是唯一能隔离毒 thunk 的边界，因此分块物化按批独立进程
//!
//! M3 在此实现完整逻辑；当前提供主机枚举与表达式构造骨架。

use std::process::Command;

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

/// 执行一次 `nix eval --impure --json --apply <expr>` 并返回原始 JSON 文本。
pub fn nix_eval_apply(flake_ref: &str, apply_expr: &str) -> Result<String, ProbeError> {
    let output = Command::new("nix")
        .args([
            "eval",
            "--impure",
            flake_ref,
            "--json",
            "--apply",
            apply_expr,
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
