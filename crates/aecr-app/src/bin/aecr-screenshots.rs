//! Headless screenshot capture CLI for `AECR Studio`.

use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    let out_dir = std::env::args_os()
        .nth(1)
        .map_or_else(|| PathBuf::from("screenshots"), PathBuf::from);

    match aecr_app::screenshots::capture_all_shots(&out_dir) {
        Ok(paths) => {
            for path in &paths {
                let bytes = std::fs::metadata(path).map_or(0, |meta| meta.len());
                println!("captured {} ({bytes} bytes)", path.display());
            }
            println!(
                "captured {} screenshots into {}",
                paths.len(),
                out_dir.display()
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("aecr-screenshots error: {err}");
            ExitCode::FAILURE
        }
    }
}
