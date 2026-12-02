use anyhow::Result;
use clap::{Parser, Subcommand};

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
        /// Restrict to a specific host
        #[arg(long)]
        host: Option<String>,
    },
    /// Show module/host dependency graph
    Graph {
        /// Restrict to a specific host
        host: Option<String>,
        /// Output as JSON
        #[arg(long)]
        json: bool,
        /// Output as Graphviz DOT
        #[arg(long)]
        dot: bool,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Analyze { path, no_eval } => {
            let (ir, diagnostics) = snowtrace::analyze_path(std::path::Path::new(&path))?;
            if !diagnostics.unresolved_imports.is_empty() {
                eprintln!(
                    "unresolved imports: {}",
                    diagnostics.unresolved_imports.len()
                );
            }
            if !diagnostics.missing_files.is_empty() {
                eprintln!("missing files: {}", diagnostics.missing_files.len());
            }
            let json = serde_json::to_string_pretty(&ir)?;
            println!("{json}");
            if !no_eval {
                match snowtrace::probe::enumerate_hosts(&path) {
                    Ok(hosts) => eprintln!("eval hosts: {}", hosts.join(", ")),
                    Err(e) => eprintln!("probe unavailable, static-only results ({e})"),
                }
            }
        }
        Commands::Why { option, .. } => {
            println!("provenance for {option}: not yet implemented (M2/M3)");
        }
        Commands::Graph { .. } => {
            println!("dependency graph: not yet implemented (M2)");
        }
    }
    Ok(())
}
