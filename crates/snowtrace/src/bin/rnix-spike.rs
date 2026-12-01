//! rnix 容错率抽测工具（M0 spike 剩余项）。
//!
//! 用法: `cargo run --bin rnix-spike -- <dir>`
//! 递归解析目录下全部 .nix 文件，报告语法错误率统计。
//! 样本建议: nixpkgs 模块目录（store 路径或 checkout）。

use std::fs;
use std::path::Path;

fn main() {
    let dir = std::env::args().nth(1).unwrap_or_else(|| {
        eprintln!("usage: rnix-spike <directory>");
        std::process::exit(2);
    });

    let mut total = 0usize;
    let mut with_errors = 0usize;
    let mut error_nodes = 0usize;
    let mut unreadable = 0usize;
    let mut worst: Vec<(usize, String)> = Vec::new();

    for entry in walkdir::WalkDir::new(&dir).follow_links(true) {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("nix") {
            continue;
        }
        total += 1;
        let Ok(source) = fs::read_to_string(path) else {
            unreadable += 1;
            continue;
        };
        let parsed = snowtrace::parse::parse_file(&source);
        if parsed.error_count() > 0 {
            with_errors += 1;
            error_nodes += parsed.error_count();
            worst.push((parsed.error_count(), display_path(path)));
        }
    }

    worst.sort_by_key(|w| std::cmp::Reverse(w.0));
    worst.truncate(10);

    println!("total .nix files:  {total}");
    println!("unreadable:        {unreadable}");
    println!(
        "files with errors: {with_errors} ({:.2}%)",
        pct(with_errors, total)
    );
    println!("total error nodes: {error_nodes}");
    println!();
    println!("worst offenders:");
    for (count, path) in worst {
        println!("  {count:4} errors  {path}");
    }
}

fn display_path(path: &Path) -> String {
    path.display().to_string()
}

fn pct(part: usize, total: usize) -> f64 {
    if total == 0 {
        0.0
    } else {
        part as f64 / total as f64 * 100.0
    }
}
