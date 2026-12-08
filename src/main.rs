#![forbid(unsafe_code)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! sigmaos-kdiag — kernel ring-buffer diagnostics.
//!
//! Usage:
//!   sigmaos-kdiag scan [--source dmesg|journal] [--min warning|error|critical]
//!   sigmaos-kdiag errors [--source dmesg|journal]
//!
//! Backends: `dmesg` (default) or `journalctl -k`. Env SIGMAOS_DMESG /
//! SIGMAOS_JOURNALCTL override the binaries.

use kernel_diagnostics as lib;
use std::process::Command;

fn usage() -> ! {
    eprintln!("usage: sigmaos-kdiag <scan|errors> [--source dmesg|journal] [--min LEVEL]");
    std::process::exit(2);
}

fn fetch(source: &str) -> Result<String, String> {
    match source {
        "journal" => {
            let prog = std::env::var("SIGMAOS_JOURNALCTL").unwrap_or_else(|_| "journalctl".into());
            let out = Command::new(&prog)
                .args(["-k", "--no-pager", "-o", "short-monotonic"])
                .output()
                .map_err(|e| format!("{prog}: {e}"))?;
            if !out.status.success() {
                return Err(format!(
                    "journalctl failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        }
        _ => {
            let prog = std::env::var("SIGMAOS_DMESG").unwrap_or_else(|_| "dmesg".into());
            let out = Command::new(&prog)
                .output()
                .map_err(|e| format!("{prog}: {e}"))?;
            if !out.status.success() {
                return Err(format!(
                    "dmesg failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        }
    }
}

fn parse_min(s: &str) -> Option<lib::Severity> {
    match s {
        "debug" => Some(lib::Severity::Debug),
        "info" => Some(lib::Severity::Info),
        "notice" => Some(lib::Severity::Notice),
        "warning" | "warn" => Some(lib::Severity::Warning),
        "error" => Some(lib::Severity::Error),
        "critical" => Some(lib::Severity::Critical),
        "alert" => Some(lib::Severity::Alert),
        "emergency" => Some(lib::Severity::Emergency),
        _ => None,
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        usage();
    }
    let cmd = args[1].as_str();
    let mut source = "dmesg".to_string();
    let mut min = lib::Severity::Info;
    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--source" if i + 1 < args.len() => {
                source = args[i + 1].clone();
                i += 2;
            }
            "--min" if i + 1 < args.len() => {
                min = parse_min(&args[i + 1]).unwrap_or_else(|| {
                    eprintln!("bad --min level");
                    usage();
                });
                i += 2;
            }
            other => {
                eprintln!("unknown option: {other}");
                usage();
            }
        }
    }

    let raw = match fetch(&source) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    };
    let report = lib::analyze(&raw);

    match cmd {
        "scan" => {
            println!("messages: {}", report.messages.len());
            println!("\nseverity counts:");
            for (sev, n) in &report.by_severity {
                if *sev >= min {
                    println!("  {:<10} {}", sev.label(), n);
                }
            }
            if !report.findings.is_empty() {
                println!("\nfindings:");
                for f in &report.findings {
                    println!("  {:<10} x{:<5} {}", f.severity.label(), f.count, f.example);
                }
            }
            println!("\ntop repeated:");
            for (stem, n) in report.top_messages.iter().take(5) {
                println!("  x{n:<5} {}", &stem[..stem.len().min(90)]);
            }
        }
        "errors" => {
            let mut shown = 0;
            for m in &report.messages {
                if m.severity >= lib::Severity::Warning {
                    let ts = m
                        .timestamp
                        .map(|t| format!("[{t:>10.6}] "))
                        .unwrap_or_default();
                    println!("{}{}", ts, m.text);
                    shown += 1;
                }
            }
            eprintln!("{shown} message(s) at warning or above");
        }
        _ => usage(),
    }
}
