#![forbid(unsafe_code)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! SigmaOS-kernel-diagnostics: kernel ring-buffer analysis.
//!
//! Parses `dmesg` output (or `journalctl -k`), classifies messages by
//! severity using kernel-log conventions, detects hardware/driver
//! failure signatures (MCE, I/O errors, hung tasks, OOM), and ranks
//! repeated faults — the analysis layer behind `dmesg | grep -i error`.

use std::collections::BTreeMap;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Debug,
    Info,
    Notice,
    Warning,
    Error,
    Critical,
    Alert,
    Emergency,
}

impl Severity {
    pub fn label(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Notice => "notice",
            Self::Warning => "warning",
            Self::Error => "error",
            Self::Critical => "critical",
            Self::Alert => "alert",
            Self::Emergency => "emergency",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    /// Seconds since boot (`[  123.456789]`), when present.
    pub timestamp: Option<f64>,
    /// Message text with the timestamp prefix stripped.
    pub text: String,
    pub severity: Severity,
    /// Subsystem tag like `drm`, `usb 1-2`, `pcieport` extracted from
    /// common kernel prefixes.
    pub subsystem: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub pattern: &'static str,
    pub severity: Severity,
    pub count: usize,
    pub example: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    pub messages: Vec<Message>,
    pub by_severity: BTreeMap<Severity, usize>,
    pub findings: Vec<Finding>,
    /// Most frequent normalized message stems (top 10).
    pub top_messages: Vec<(String, usize)>,
}

/// Failure signatures scanned in message text (lowercase match).
const PATTERNS: &[(&str, Severity)] = &[
    ("mce", Severity::Critical),
    ("machine check", Severity::Critical),
    ("hardware error", Severity::Critical),
    ("kernel panic", Severity::Emergency),
    ("oops", Severity::Critical),
    ("general protection fault", Severity::Critical),
    ("unable to handle kernel", Severity::Critical),
    ("call trace", Severity::Critical),
    ("hung task", Severity::Error),
    ("blocked for more than", Severity::Warning),
    ("i/o error", Severity::Error),
    ("ata error", Severity::Error),
    ("ext4-fs error", Severity::Error),
    ("btrfs error", Severity::Error),
    ("nvme.*error", Severity::Error),
    ("oom", Severity::Critical),
    ("out of memory", Severity::Critical),
    ("segfault", Severity::Error),
    ("failed to", Severity::Warning),
    ("failed command", Severity::Error),
    ("error", Severity::Error),
    ("warn", Severity::Warning),
    ("fallback", Severity::Notice),
    ("deprecated", Severity::Notice),
];

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "io error: {e}"),
        }
    }
}

impl std::error::Error for Error {}

/// Classify a message body by severity keywords. When multiple
/// patterns match, the most severe wins.
pub fn classify(text: &str) -> Severity {
    let lower = text.to_lowercase();
    let mut best = Severity::Info;
    for (pat, sev) in PATTERNS {
        if matches_pattern(pat, &lower) && *sev > best {
            best = *sev;
        }
    }
    best
}

fn matches_pattern(pat: &str, lower: &str) -> bool {
    if pat.contains(".*") {
        // Simple wildcard: `nvme.*error` → contains "nvme" before "error"
        let parts: Vec<&str> = pat.split(".*").collect();
        if parts.len() == 2 {
            return lower.contains(parts[0]) && lower.contains(parts[1]);
        }
        return false;
    }
    lower.contains(pat)
}

/// Extract subsystem tag from common kernel prefixes:
/// `[drm]`, `[drm:intel]`, `usb 1-2:`, `pcieport`, `ACPI:`, `snd_hda`.
pub fn subsystem_of(text: &str) -> Option<String> {
    let t = text.trim_start();
    if let Some(rest) = t.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            let tag = &rest[..end];
            if !tag.is_empty() && tag.len() <= 24 {
                return Some(tag.to_string());
            }
        }
    }
    // `usb 1-2:` / `ata1:` style
    if let Some((head, _)) = t.split_once(':') {
        let head = head.trim();
        if !head.is_empty()
            && head.len() <= 20
            && head
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.'))
            && head.contains(|c: char| c.is_ascii_alphabetic())
        {
            return Some(head.to_string());
        }
    }
    None
}

/// Parse one dmesg line. Format: `[seconds.useconds] message` or bare
/// `message` (journalctl -k output has no bracket timestamp).
pub fn parse_line(line: &str) -> Option<Message> {
    let line = line.trim_end();
    if line.is_empty() {
        return None;
    }
    let (timestamp, text) = if let Some(rest) = line.strip_prefix('[') {
        match rest.find(']') {
            Some(end) => {
                let ts = rest[..end].trim().parse::<f64>().ok();
                (ts, rest[end + 1..].trim().to_string())
            }
            None => (None, line.to_string()),
        }
    } else {
        (None, line.to_string())
    };
    if text.is_empty() {
        return None;
    }
    let severity = classify(&text);
    let subsystem = subsystem_of(&text);
    Some(Message {
        timestamp,
        text,
        severity,
        subsystem,
    })
}

/// Normalize a message for frequency counting: strip hex addresses,
/// numbers, and quoted strings.
fn normalize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '0'..='9' => out.push('#'),
            _ => out.push(c.to_ascii_lowercase()),
        }
    }
    // Collapse whitespace runs.
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Analyze a whole dmesg/journal buffer.
pub fn analyze(input: &str) -> Report {
    let mut messages = Vec::new();
    let mut by_severity: BTreeMap<Severity, usize> = BTreeMap::new();
    let mut freq: BTreeMap<String, (usize, String)> = BTreeMap::new();

    for line in input.lines() {
        let Some(m) = parse_line(line) else {
            continue;
        };
        *by_severity.entry(m.severity).or_insert(0) += 1;
        let norm = normalize(&m.text);
        let e = freq.entry(norm).or_insert((0, m.text.clone()));
        e.0 += 1;
        messages.push(m);
    }

    // Findings: group by pattern.
    let mut findings: Vec<Finding> = Vec::new();
    for (pat, sev) in PATTERNS {
        let hits: Vec<&Message> = messages
            .iter()
            .filter(|m| matches_pattern(pat, &m.text.to_lowercase()))
            .collect();
        if hits.is_empty() {
            continue;
        }
        // Avoid double counting: a message matching "error" also matched
        // "i/o error" — keep only the most specific (longest pattern).
        findings.push(Finding {
            pattern: pat,
            severity: *sev,
            count: hits.len(),
            example: hits[0].text.chars().take(120).collect(),
        });
    }
    // Drop generic findings fully subsumed by a more specific one:
    // precompute examples claimed by non-generic patterns.
    let specific_examples: std::collections::BTreeSet<String> = findings
        .iter()
        .filter(|f| f.pattern != "error" && f.pattern != "warn")
        .map(|f| f.example.clone())
        .collect();
    findings.retain(|f| {
        !(f.pattern == "error" || f.pattern == "warn") || !specific_examples.contains(&f.example)
    });
    findings.sort_by_key(|f| std::cmp::Reverse(f.count));

    let mut top: Vec<(String, usize)> = freq.into_iter().map(|(k, (n, _))| (k, n)).collect();
    top.sort_by_key(|e| std::cmp::Reverse(e.1));
    top.truncate(10);

    Report {
        messages,
        by_severity,
        findings,
        top_messages: top,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_timestamped_line() {
        let m = parse_line("[    1.234567] ACPI: PM-Timer IO Port: 0x408").unwrap();
        assert_eq!(m.timestamp, Some(1.234567));
        assert!(m.text.starts_with("ACPI:"));
    }

    #[test]
    fn parse_bare_line() {
        let m = parse_line("Linux version 6.1.0 generic").unwrap();
        assert_eq!(m.timestamp, None);
    }

    #[test]
    fn classify_severity_order() {
        assert_eq!(classify("kernel panic - not syncing"), Severity::Emergency);
        assert_eq!(classify("mce: CPU0: Machine Check"), Severity::Critical);
        assert_eq!(classify("ata1.00: failed command"), Severity::Error);
        assert_eq!(classify("device is using deprecated API"), Severity::Notice);
        assert_eq!(classify("random info line"), Severity::Info);
    }

    #[test]
    fn subsystem_extraction() {
        assert_eq!(
            subsystem_of("[drm] Loading firmware"),
            Some("drm".to_string())
        );
        assert_eq!(
            subsystem_of("usb 1-2: new high-speed device"),
            Some("usb 1-2".to_string())
        );
    }

    #[test]
    fn analyze_finds_patterns() {
        let input = "[    0.1] Linux version 6.1\n\
                     [    1.0] ata1.00: failed command: READ DMA\n\
                     [    2.0] ata1.00: failed command: READ DMA EXT\n\
                     [    3.0] i/o error, dev sda\n";
        let r = analyze(input);
        assert_eq!(r.messages.len(), 4);
        assert!(r.findings.iter().any(|f| f.pattern == "ata error"
            || f.pattern == "i/o error"
            || f.pattern == "failed to"));
        assert!(r.by_severity.contains_key(&Severity::Error));
    }

    #[test]
    fn empty_input() {
        let r = analyze("");
        assert!(r.messages.is_empty());
        assert!(r.findings.is_empty());
    }
}
