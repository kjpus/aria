use std::io::{self, BufRead, Write};
use std::path::PathBuf;

use aria_mcp::{default_aria_db_path, AriaMcpServer};

fn parse_db_path() -> Result<PathBuf, String> {
    let mut args = std::env::args().skip(1);
    if let Some(arg) = args.next() {
        match arg.as_str() {
            "--db" | "-d" => {
                let value = args
                    .next()
                    .ok_or_else(|| "Expected a file path after --db".to_string())?;
                return Ok(PathBuf::from(value));
            }
            "--help" | "-h" => {
                eprintln!(
                    "aria-mcp {}\n\
                     Read-only Model Context Protocol (MCP) stdio server for Aria.\n\n\
                     USAGE:\n\
                       aria-mcp [--db <PATH_TO_ARIA_SQLITE3>]\n\n\
                     ENVIRONMENT:\n\
                       ARIA_DB_PATH   Optional path to aria.sqlite3 (defaults to Aria's local app data path).",
                    env!("CARGO_PKG_VERSION")
                );
                std::process::exit(0);
            }
            other => {
                return Err(format!("Unknown argument: {other}. Use --help for usage."));
            }
        }
    }

    if let Ok(env_path) = std::env::var("ARIA_DB_PATH") {
        let trimmed = env_path.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }

    Ok(default_aria_db_path())
}

fn main() {
    let db_path = match parse_db_path() {
        Ok(path) => path,
        Err(err) => {
            eprintln!("[aria-mcp] {err}");
            std::process::exit(2);
        }
    };

    let server = AriaMcpServer::new(db_path);
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();

    for line_res in stdin.lock().lines() {
        let Ok(line) = line_res else {
            break;
        };
        if let Some(response) = server.handle_message(&line) {
            if let Ok(serialized) = serde_json::to_string(&response) {
                if writeln!(out, "{serialized}").is_err() || out.flush().is_err() {
                    break;
                }
            }
        }
    }
}
