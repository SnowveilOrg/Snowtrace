use std::time::Instant;
fn main() {
    let host = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "live-image".to_string());
    let n: usize = std::env::args()
        .nth(2)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let flake_ref = format!("/home/rhencloud/athena-nix#nixosConfigurations.{host}");
    let t0 = Instant::now();
    let paths = match snowtrace::probe::enumerate_leaves(&flake_ref) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("[dbg] enumerate failed: {e}");
            return;
        }
    };
    eprintln!("[dbg] pass 1: {} leaves in {:?}", paths.len(), t0.elapsed());
    let subset: Vec<String> = if n == 0 {
        paths.clone()
    } else {
        paths.iter().take(n).cloned().collect()
    };
    let t1 = Instant::now();
    let outcome = snowtrace::probe::materialize_all(&flake_ref, &subset, 200);
    eprintln!(
        "[dbg] materialize {} leaves in {:?}, {} poisoned",
        outcome.leaves.len(),
        t1.elapsed(),
        outcome.poisoned.len()
    );
    for p in outcome.poisoned.iter().take(12) {
        eprintln!("[dbg] poisoned: {p}");
    }
}
