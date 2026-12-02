//! 单文件自包含 HTML 报告渲染。
//!
//! 设计约束：最简风格——无装饰、无主题色、系统字体、语义化排版。
//! 报告内容静态预渲染,客户端仅有纯文本过滤器,无重型框架。
//! 库级 API:CLI/HTML 消费者共用,不允许 CLI 私藏渲染逻辑。

use crate::analyze::Diagnostics;
use crate::ir::{Confidence, EdgeKind, GraphIr};

const STYLE: &str = r"
body { font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
       font-size: 13px; line-height: 1.5; color: #222; background: #fff;
       max-width: 1100px; margin: 0 auto; padding: 2rem 1.5rem; }
h1 { font-size: 1.25rem; margin: 0 0 .25rem; }
h2 { font-size: 1rem; margin: 2rem 0 .5rem; border-bottom: 1px solid #ccc; padding-bottom: .25rem; }
.meta { color: #555; font-size: .85rem; margin-bottom: 1.5rem; }
table { border-collapse: collapse; width: 100%; }
th, td { text-align: left; padding: .2rem .6rem .2rem 0; vertical-align: top; }
th { border-bottom: 1px solid #999; font-weight: 600; }
td { border-bottom: 1px solid #eee; }
tr[data-eval='no'] td:first-child { color: #777; }
input#filter { width: 100%; padding: .3rem .5rem; margin: .5rem 0;
               font: inherit; border: 1px solid #999; box-sizing: border-box; }
details { margin: 0; }
summary { cursor: pointer; }
.winner { font-weight: 600; }
.loser { color: #777; }
.conflict { background: #f6f6f6; border-left: 3px solid #999;
            padding: .5rem .8rem; margin: .4rem 0; white-space: pre-wrap; }
.small { color: #555; font-size: .85rem; }
ul.flat { list-style: none; padding-left: 0; }
ul.flat li { padding-left: 1.2em; text-indent: -1.2em; }
";

const SCRIPT: &str = r"
const input = document.getElementById('filter');
if (input) {
  input.addEventListener('input', () => {
    const q = input.value.toLowerCase();
    document.querySelectorAll('#options tbody tr.opt').forEach(tr => {
      tr.style.display = tr.dataset.path.includes(q) ? '' : 'none';
    });
  });
}
";

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// 渲染自包含 HTML 报告(单文件,无外部资源)。
pub fn render_report(ir: &GraphIr, diagnostics: &Diagnostics, flake_path: &str) -> String {
    let mut out = String::with_capacity(64 * 1024);
    out.push_str("<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n");
    out.push_str("<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n");
    out.push_str(&format!(
        "<title>snowtrace report — {}</title>\n<style>{STYLE}</style>\n</head>\n<body>\n",
        esc(flake_path)
    ));

    render_header(&mut out, ir, flake_path);
    render_conflicts(&mut out, ir);
    render_options(&mut out, ir);
    render_hosts(&mut out, ir);
    render_diagnostics(&mut out, diagnostics);

    out.push_str(&format!("<script>{SCRIPT}</script>\n</body>\n</html>\n"));
    out
}

fn render_header(out: &mut String, ir: &GraphIr, flake_path: &str) {
    let n_options = ir.nodes.options.len();
    let n_modules = ir.nodes.modules.len();
    let n_hosts = ir.nodes.hosts.len();
    let n_evaluated = ir
        .nodes
        .options
        .values()
        .filter(|o| o.confidence == Some(Confidence::Evaluated))
        .count();
    out.push_str(&format!(
        "<h1>snowtrace report</h1>\n<div class=\"meta\">flake: {} · schema v{} · {} options ({} evaluated-confirmed) · {} modules · {} hosts · {} edges</div>\n",
        esc(flake_path),
        ir.schema_version,
        n_options,
        n_evaluated,
        n_modules,
        n_hosts,
        ir.edges.len()
    ));
}

/// 同 priority 多赢家是求值期致命冲突或同优先级并列——报告单列一节。
fn render_conflicts(out: &mut String, ir: &GraphIr) {
    use std::collections::BTreeMap;
    let mut by_option: BTreeMap<&str, Vec<&crate::ir::Edge>> = BTreeMap::new();
    for e in ir.edges.iter().filter(|e| e.kind == EdgeKind::Defines) {
        by_option.entry(e.to.as_str()).or_default().push(e);
    }
    let conflicts: Vec<(&str, &Vec<&crate::ir::Edge>)> = by_option
        .iter()
        .filter(|(_, defs)| {
            let winners = defs.iter().filter(|d| d.winner == Some(true)).count();
            winners > 1
        })
        .map(|(k, v)| (*k, v))
        .collect();
    if conflicts.is_empty() {
        return;
    }
    out.push_str(&format!(
        "<h2>Multiple same-priority winners ({})</h2>\n",
        conflicts.len()
    ));
    // 语义准确性:同优先级多赢家不一定是冲突——
    // 带 mkIf 条件且互斥时只有一者生效(合法模式);
    // 无条件时才是真冲突候选:可合并类型合并,不可合并类型求值报错。
    // v0.1 不做条件互斥性判断(属于 v0.2 conflict analysis),此处如实标注。
    out.push_str("<p class=\"small\">Tied definitions are all winners. Conditional ones ([if …]) usually materialize exclusively; unconditional ties merge for mergeable types and fail evaluation otherwise.</p>\n");
    for (opt, defs) in &conflicts {
        out.push_str("<div class=\"conflict\">");
        out.push_str(&format!("{}\n", esc(opt)));
        for d in defs.iter().filter(|d| d.winner == Some(true)) {
            let loc = d
                .span
                .as_ref()
                .map(|s| format!("{}:{}", s.file, s.line))
                .unwrap_or_else(|| d.from.clone());
            let cond = d
                .condition_raw
                .as_ref()
                .map(|c| format!("  [if {}]", esc(c)))
                .unwrap_or_default();
            out.push_str(&format!(
                "  priority {}  {}{}\n",
                d.priority.map(|p| p.to_string()).unwrap_or_default(),
                esc(&loc),
                cond
            ));
        }
        out.push_str("</div>\n");
    }
}

fn render_options(out: &mut String, ir: &GraphIr) {
    use std::collections::BTreeMap;
    let mut defines_by_option: BTreeMap<&str, Vec<&crate::ir::Edge>> = BTreeMap::new();
    for e in ir.edges.iter().filter(|e| e.kind == EdgeKind::Defines) {
        defines_by_option.entry(e.to.as_str()).or_default().push(e);
    }
    let mut declares_by_option: BTreeMap<&str, Vec<&crate::ir::Edge>> = BTreeMap::new();
    for e in ir.edges.iter().filter(|e| e.kind == EdgeKind::Declares) {
        declares_by_option.entry(e.to.as_str()).or_default().push(e);
    }

    out.push_str(&format!(
        "<h2>Options ({})</h2>\n<input id=\"filter\" type=\"text\" placeholder=\"filter options…\" autofocus>\n",
        ir.nodes.options.len()
    ));
    out.push_str("<table id=\"options\"><thead><tr><th>option</th><th>type</th><th>definitions</th></tr></thead><tbody>\n");

    let mut paths: Vec<&String> = ir.nodes.options.keys().collect();
    paths.sort();
    for path in paths {
        let node = &ir.nodes.options[path];
        let evaluated = node.confidence == Some(Confidence::Evaluated);
        let ty = node.type_name.as_deref().unwrap_or("");
        let defs = defines_by_option
            .get(path.as_str())
            .cloned()
            .unwrap_or_default();

        out.push_str(&format!(
            "<tr class=\"opt\" data-path=\"{}\" data-eval=\"{}\"><td>",
            esc(&path.to_lowercase()),
            if evaluated { "yes" } else { "no" }
        ));
        if defs.is_empty() {
            out.push_str(&esc(path));
        } else {
            out.push_str("<details><summary>");
            out.push_str(&esc(path));
            out.push_str("</summary>");
            render_def_list(out, &defs);
            if let Some(decls) = declares_by_option.get(path.as_str()) {
                out.push_str("<div class=\"small\">declared: ");
                let locs: Vec<String> = decls
                    .iter()
                    .map(|d| {
                        d.span
                            .as_ref()
                            .map(|s| format!("{}:{}:{}", esc(&d.from), s.line, s.col))
                            .unwrap_or_else(|| esc(&d.from))
                    })
                    .collect();
                out.push_str(&locs.join(", "));
                out.push_str("</div>");
            }
            for span in &node.declared_in {
                if span.file.starts_with("/nix/store") {
                    out.push_str(&format!(
                        "<div class=\"small\">nixpkgs: {}:{}</div>",
                        esc(&span.file),
                        span.line
                    ));
                }
            }
            out.push_str("</details>");
        }
        out.push_str(&format!(
            "</td><td class=\"small\">{}</td><td class=\"small\">{}</td></tr>\n",
            esc(ty),
            defs.len()
        ));
    }
    out.push_str("</tbody></table>\n");
}

fn render_def_list(out: &mut String, defs: &[&crate::ir::Edge]) {
    let mut sorted: Vec<&&crate::ir::Edge> = defs.iter().collect();
    sorted.sort_by_key(|d| std::cmp::Reverse(d.priority.unwrap_or(100)));
    out.push_str("<ul class=\"flat\">");
    for d in sorted {
        let cls = if d.winner == Some(true) {
            "winner"
        } else {
            "loser"
        };
        let mark = if d.winner == Some(true) { "✓" } else { "✗" };
        let loc = d
            .span
            .as_ref()
            .map(|s| format!("{}:{}", esc(&d.from), s.line))
            .unwrap_or_else(|| esc(&d.from));
        let cond = d
            .condition_raw
            .as_ref()
            .map(|c| format!(" [if {}]", esc(c)))
            .unwrap_or_default();
        out.push_str(&format!(
            "<li class=\"{cls}\">{mark} priority {} {}{}</li>",
            d.priority.map(|p| p.to_string()).unwrap_or_default(),
            loc,
            cond
        ));
    }
    out.push_str("</ul>");
}

fn render_hosts(out: &mut String, ir: &GraphIr) {
    if ir.nodes.hosts.is_empty() {
        return;
    }
    out.push_str(&format!("<h2>Hosts ({})</h2>\n", ir.nodes.hosts.len()));
    for host in ir.nodes.hosts.keys() {
        let mut modules: Vec<&str> = ir
            .edges
            .iter()
            .filter(|e| e.kind == EdgeKind::Includes && e.from == *host)
            .map(|e| e.to.as_str())
            .collect();
        modules.sort();
        out.push_str(&format!(
            "<details><summary>{} ({} modules)</summary><ul class=\"flat\">",
            esc(host),
            modules.len()
        ));
        for m in modules {
            out.push_str(&format!("<li>{}</li>", esc(m)));
        }
        out.push_str("</ul></details>\n");
    }
}

fn render_diagnostics(out: &mut String, diag: &Diagnostics) {
    if diag.unresolved_imports.is_empty()
        && diag.missing_files.is_empty()
        && diag.probe_warnings.is_empty()
    {
        return;
    }
    out.push_str("<h2>Diagnostics</h2>\n");
    if !diag.unresolved_imports.is_empty() {
        out.push_str(&format!(
            "<h3 class=\"small\">Unresolved imports ({})</h3><ul class=\"flat\">",
            diag.unresolved_imports.len()
        ));
        for (module, text) in &diag.unresolved_imports {
            out.push_str(&format!("<li>{}: {}</li>", esc(module), esc(text)));
        }
        out.push_str("</ul>");
    }
    if !diag.missing_files.is_empty() {
        out.push_str(&format!(
            "<h3 class=\"small\">Missing files ({})</h3><ul class=\"flat\">",
            diag.missing_files.len()
        ));
        for path in &diag.missing_files {
            out.push_str(&format!("<li>{}</li>", esc(path)));
        }
        out.push_str("</ul>");
    }
    if !diag.probe_warnings.is_empty() {
        out.push_str(&format!(
            "<h3 class=\"small\">Probe warnings ({})</h3><ul class=\"flat\">",
            diag.probe_warnings.len()
        ));
        for w in &diag.probe_warnings {
            out.push_str(&format!("<li>{}</li>", esc(w)));
        }
        out.push_str("</ul>");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Edge, EdgeKind, Span};

    fn fixture_ir() -> GraphIr {
        let mut ir = GraphIr::default();
        ir.nodes.options.insert(
            "services.x.port".to_string(),
            crate::ir::OptionNode {
                type_name: Some("port".to_string()),
                ..Default::default()
            },
        );
        ir.nodes.hosts.insert("h".to_string(), Default::default());
        ir.nodes
            .modules
            .insert("m.nix".to_string(), Default::default());
        ir.edges.push(Edge {
            kind: EdgeKind::Defines,
            from: "m.nix".to_string(),
            to: "services.x.port".to_string(),
            span: Some(Span {
                file: "m.nix".to_string(),
                line: 3,
                col: 5,
            }),
            priority: Some(100),
            condition_raw: None,
            winner: Some(true),
            confidence: None,
            conditional: None,
        });
        ir.edges.push(Edge {
            kind: EdgeKind::Includes,
            from: "h".to_string(),
            to: "m.nix".to_string(),
            span: None,
            priority: None,
            condition_raw: None,
            winner: None,
            confidence: None,
            conditional: None,
        });
        ir
    }

    #[test]
    fn report_is_self_contained_and_escapes() {
        let ir = fixture_ir();
        let diag = Diagnostics::default();
        let html = render_report(&ir, &diag, "test<flake>");
        assert!(html.starts_with("<!doctype html>"));
        assert!(!html.contains("test<flake>")); // 已转义
        assert!(html.contains("test&lt;flake&gt;"));
        assert!(html.contains("services.x.port"));
        assert!(html.contains("<style>"));
        assert!(!html.contains("http://") && !html.contains("https://cdn"));
    }
}
