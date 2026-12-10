// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Structural guard: fleet-auth reads no host or forwarding header
//! (ADR-0016).
//!
//! A unit test under `src` may not plant a `Host` or `X-Forwarded-*` header,
//! because a scanner cannot tell a planted header from a trusted one. Those
//! tests live in `tests/origin_guard_truth_table.rs`.
//!
//! # Threat model
//!
//! The scan catches an honest reintroduction, and that is all it is for.
//! It does not catch a contributor who wants the read to go unseen:
//! `DOCUMENTED_NON_GOALS` below lists evasions it misses by decision. What
//! holds the invariant against a hostile contributor is code review.

use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy)]
enum Rule {
    Identifier(&'static str),
    /// A substring, ASCII-case-insensitively. The needle is spelled
    /// lowercase.
    Text(&'static str),
}

const FORBIDDEN: &[(&str, Rule)] = &[
    ("HOST", Rule::Identifier("HOST")),
    ("forwarded", Rule::Text("forwarded")),
    ("\"host\"", Rule::Text("\"host\"")),
    ("\"x-forwarded", Rule::Text("\"x-forwarded")),
    // HTTP/2 spells the host as a pseudo-header, so a `Host` fallback can
    // be reintroduced without the word `host` appearing anywhere.
    (":authority", Rule::Text(":authority")),
];

/// One forbidden token, and the 1-based line it was found on.
#[derive(Debug, PartialEq, Eq)]
struct Finding {
    line: usize,
    token: &'static str,
}

fn matches(line: &str, lowercased: &str, rule: Rule) -> bool {
    match rule {
        Rule::Identifier(word) => line.match_indices(word).any(|(at, _)| {
            let is_ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
            let before = line[..at].chars().next_back();
            let after = line[at + word.len()..].chars().next();
            !before.is_some_and(is_ident) && !after.is_some_and(is_ident)
        }),
        Rule::Text(needle) => lowercased.contains(needle),
    }
}

fn scan_source(source: &str) -> Vec<Finding> {
    let mut findings = Vec::new();
    for (index, line) in source.lines().enumerate() {
        if line.trim_start().starts_with("//") {
            continue;
        }
        let lowercased = line.to_ascii_lowercase();
        for (token, rule) in FORBIDDEN {
            if matches(line, &lowercased, *rule) {
                findings.push(Finding {
                    line: index + 1,
                    token,
                });
            }
        }
    }
    findings
}

fn rust_sources(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let entries = fs::read_dir(&dir).unwrap_or_else(|e| panic!("read {}: {e}", dir.display()));
        for entry in entries {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

fn scan_tree(root: &Path) -> (usize, Vec<String>) {
    let files = rust_sources(root);
    let mut findings = Vec::new();
    for path in &files {
        let source =
            fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        let lines: Vec<&str> = source.lines().collect();
        for finding in scan_source(&source) {
            findings.push(format!(
                "{}:{}: reads {}: {}",
                path.display(),
                finding.line,
                finding.token,
                lines[finding.line - 1].trim()
            ));
        }
    }
    (files.len(), findings)
}

#[test]
fn no_source_file_reads_a_host_or_forwarding_header() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let (scanned, findings) = scan_tree(&src);

    assert!(
        scanned >= 5,
        "expected to scan the crate's sources, found {scanned} files, did the layout move?"
    );
    assert!(
        findings.is_empty(),
        "ADR-0016: the origin verdict is the configured allowlist and the browser's \
         Origin, nothing else. These lines read a header a client or proxy controls:\n{}",
        findings.join("\n")
    );
}
