mod i18n;

use anyhow::Result;
use clap::{Parser, Subcommand};
use i18n::t;

#[derive(Parser)]
#[command(name = "snowtrace", version, about = "Nix Configuration Intelligence")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Build the configuration dependency model (GraphIR)
    Analyze {
        /// Path to the flake directory
        #[arg(default_value = ".")]
        path: String,
        /// Skip evaluation probe, static analysis only
        #[arg(long)]
        no_eval: bool,
    },
    /// Explain why an option has its value (provenance chain)
    Why {
        /// Option path, e.g. services.nginx.enable
        option: String,
        /// Path to the flake directory
        #[arg(long, default_value = ".")]
        path: String,
        /// Include evaluation probe (slower, evaluated confidence)
        #[arg(long)]
        eval: bool,
    },
    /// Generate a self-contained single-file HTML report
    Report {
        /// Path to the flake directory
        #[arg(long, default_value = ".")]
        path: String,
        /// Output file (default: snowtrace-report.html)
        #[arg(short, long, default_value = "snowtrace-report.html")]
        output: String,
        /// Include evaluation probe (slower, evaluated confidence)
        #[arg(long)]
        eval: bool,
    },
    /// Show module/host dependency graph
    Graph {
        /// Path to the flake directory
        #[arg(long, default_value = ".")]
        path: String,
        /// Output as Graphviz DOT
        #[arg(long)]
        dot: bool,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Analyze { path, no_eval } => {
            let (ir, diagnostics) =
                snowtrace::analyze_path_with_opts(std::path::Path::new(&path), !no_eval)?;
            if !diagnostics.unresolved_imports.is_empty() {
                eprintln!(
                    "{}",
                    t(
                        "analyze.unresolved_imports",
                        &[("count", &diagnostics.unresolved_imports.len().to_string())],
                    )
                );
            }
            if !diagnostics.missing_files.is_empty() {
                eprintln!(
                    "{}",
                    t(
                        "analyze.missing_files",
                        &[("count", &diagnostics.missing_files.len().to_string())],
                    )
                );
            }
            for line in &diagnostics.probe_stats {
                eprintln!("{}", t("analyze.probe_stats", &[("msg", line)]));
            }
            for line in &diagnostics.probe_warnings {
                eprintln!("{}", t("analyze.probe_warning", &[("msg", line)]));
            }
            let json = serde_json::to_string_pretty(&ir)?;
            println!("{json}");
        }
        Commands::Why { option, path, eval } => {
            let (ir, _) = snowtrace::analyze_path_with_opts(std::path::Path::new(&path), eval)?;
            let prov = snowtrace::provenance(&ir, &option);
            print_provenance(&prov);
        }
        Commands::Report { path, output, eval } => {
            let (ir, diagnostics) =
                snowtrace::analyze_path_with_opts(std::path::Path::new(&path), eval)?;
            let display_path = std::fs::canonicalize(&path)
                .map(|p| p.display().to_string())
                .unwrap_or_else(|_| path.clone());
            let html = snowtrace::report::render_report(&ir, &diagnostics, &display_path);
            std::fs::write(&output, html)?;
            eprintln!("report written to {output}");
        }
        Commands::Graph { path, dot } => {
            let (ir, _) = snowtrace::analyze_path(std::path::Path::new(&path))?;
            if dot {
                print_dot(&ir);
            } else {
                print_graph_text(&ir);
            }
        }
    }
    Ok(())
}

fn print_provenance(prov: &snowtrace::Provenance) {
    println!("{}", t("why.title", &[("option", &prov.option)]));

    if let Some(node) = &prov.node {
        let mut meta = Vec::new();
        if let Some(ty) = &node.type_name {
            meta.push(format!("type: {ty}"));
        }
        if let Some(def) = &node.default_expr {
            meta.push(format!("default: {def}"));
        }
        if !meta.is_empty() {
            println!("  {}", meta.join(", "));
        }
    }

    if prov.definitions.is_empty() {
        println!("  {}", t("why.no_definitions", &[("option", &prov.option)]));
    } else {
        println!("{}", t("why.definitions", &[]));
        for def in &prov.definitions {
            let status = match def.winner {
                Some(true) => t("why.winner", &[]),
                Some(false) => t("why.loser", &[]),
                None => t("why.unknown", &[]),
            };
            let prio = def
                .priority
                .map(|p| format!("prio={p}"))
                .unwrap_or_default();
            let loc = def
                .span
                .as_ref()
                .map(|s| format!("{}:{}", s.file, s.line))
                .unwrap_or_default();
            let cond = def
                .condition
                .as_ref()
                .map(|c| format!(" [{}: {c}]", t("why.condition", &[])))
                .unwrap_or_default();
            let conf = match def.confidence {
                Some(snowtrace::ir::Confidence::Evaluated) => " ✓eval",
                _ => "",
            };
            println!(
                "  {status:22} {prio:9} {module}{cond}{conf}",
                module = if loc.is_empty() {
                    def.module.clone()
                } else {
                    format!(
                        "{}:{}",
                        def.module,
                        def.span.as_ref().map(|s| s.line).unwrap_or(0)
                    )
                },
            );
        }
        println!("  ({})", t("why.priority_note", &[]));
    }

    if !prov.declarations.is_empty() {
        println!("{}", t("why.declarations", &[]));
        for (module, span) in &prov.declarations {
            match span {
                Some(s) => println!("  {}:{}:{}", module, s.line, s.col),
                None => println!("  {module}"),
            }
        }
    }
    if let Some(node) = &prov.node {
        for span in &node.declared_in {
            if span.file.starts_with("/nix/store") {
                println!("  {}:{} (nixpkgs)", span.file, span.line);
            }
        }
    }

    if !prov.referenced_by.is_empty() {
        println!("{}", t("why.referenced_by", &[]));
        for module in &prov.referenced_by {
            println!("  {module}");
        }
    }
}

fn print_graph_text(ir: &snowtrace::ir::GraphIr) {
    println!(
        "{}: {} {}, {} {}, {} {}",
        t("graph.title", &[]),
        ir.nodes.hosts.len(),
        t("graph.hosts", &[]),
        ir.nodes.modules.len(),
        t("graph.modules", &[]),
        ir.edges.len(),
        t("graph.edges", &[]),
    );
    for host in ir.nodes.hosts.keys() {
        println!("\n{host}:");
        let mut modules: Vec<&str> = ir
            .edges
            .iter()
            .filter(|e| e.kind == snowtrace::ir::EdgeKind::Includes && e.from == *host)
            .map(|e| e.to.as_str())
            .collect();
        modules.sort();
        for m in modules {
            println!("  {m}");
        }
    }
}

fn print_dot(ir: &snowtrace::ir::GraphIr) {
    println!("digraph snowtrace {{");
    println!("  rankdir=LR;");
    println!("  node [shape=box];");
    for edge in &ir.edges {
        match edge.kind {
            snowtrace::ir::EdgeKind::Includes | snowtrace::ir::EdgeKind::Imports => {
                let style = if edge.conditional == Some(true) {
                    " [style=dashed]"
                } else {
                    ""
                };
                println!("  \"{}\" -> \"{}\"{};", edge.from, edge.to, style);
            }
            _ => {}
        }
    }
    println!("}}");
}
