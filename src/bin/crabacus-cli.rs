//! Command line front end. Usage: crabacus-cli [path ...]

use crabacus::drive::detect;
use crabacus::{commas, human, scan, Progress};
use std::path::PathBuf;
use std::time::Instant;

fn main() {
    let mut paths: Vec<PathBuf> = Vec::new();
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("Usage: crabacus-cli [path ...]");
                return;
            }
            _ => paths.push(arg.into()),
        }
    }
    if paths.is_empty() {
        paths.push(".".into());
    }
    let mut failed = false;
    for path in paths {
        if !path.is_dir() {
            eprintln!("crabacus-cli: not a directory: {}", path.display());
            failed = true;
            continue;
        }
        let start = Instant::now();
        let kind = detect(&path);
        let Some(node) = scan(&path, kind.threads(), &Progress::default()) else { continue };
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        println!("Path:     {}", path.display());
        println!("Files:    {}", commas(node.files));
        println!("Subdirs:  {}", commas(node.dirs));
        println!("Size:     {} ({} bytes)", human(node.bytes), node.bytes);
        if node.errors > 0 {
            println!("Skipped:  {} unreadable entries", node.errors);
        }
        println!("Drive:    {} ({} threads)", kind.label(), kind.threads());
        println!("Elapsed:  {ms:.2} ms");
    }
    if failed {
        std::process::exit(1);
    }
}
