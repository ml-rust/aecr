//! Headless CLI entrypoint for `aecr`.

mod cli;
mod commands;
mod error;
mod project;

use std::io::Write as _;

use crate::commands::ExitCode;

fn main() -> std::process::ExitCode {
    match cli::parse_args(std::env::args().skip(1)).and_then(cli::run_command) {
        Ok(output) => {
            if !output.stdout.is_empty() {
                let mut stdout = std::io::stdout().lock();
                let _ = stdout.write_all(output.stdout.as_bytes());
                if !output.stdout.ends_with('\n') {
                    let _ = stdout.write_all(b"\n");
                }
            }
            std::process::ExitCode::from(output.exit_code)
        }
        Err(err) => {
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "error: {err}");
            std::process::ExitCode::from(ExitCode::Error.as_u8())
        }
    }
}
