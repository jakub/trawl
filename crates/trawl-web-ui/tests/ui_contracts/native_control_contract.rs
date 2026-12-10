// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Regression guard for ADR-0029: no element that acts on a
//! press is a `div`, `span`, `tr`, `th`, `td`, `li`, `p` or heading.

use std::fs;
use std::path::{Path, PathBuf};

const PSEUDO_BUTTON_TAGS: &[&str] = &[
    "div", "span", "tr", "th", "td", "li", "p", "h1", "h2", "h3", "h4", "h5", "h6",
];

/// `on:mousedown` is here because an author reaching for it to dodge
/// this guard would be writing the same defect one event earlier.
const PRESS_HANDLERS: &[&str] = &["on:click", "on:mousedown"];

struct Site {
    file: String,
    /// 1-based line of the tag's `<`.
    line: usize,
    tag: &'static str,
}

fn pseudo_button_sites(file: &str, src: &str) -> Vec<Site> {
    let src = comment_stripped(src);
    let bytes = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        let rest = &src[i + 1..];
        let Some(tag) = PSEUDO_BUTTON_TAGS.iter().copied().find(|tag| {
            rest.strip_prefix(tag).is_some_and(|after| {
                // `<div>`, `<div …`, `<div/>` — but never `<divider …`.
                after
                    .chars()
                    .next()
                    .is_some_and(|ch| ch.is_whitespace() || ch == '>' || ch == '/')
            })
        }) else {
            i += 1;
            continue;
        };
        let end = opening_tag_end(&src[i..]).map_or(src.len(), |len| i + len);
        let text = &src[i..end];
        if PRESS_HANDLERS.iter().any(|h| text.contains(h)) {
            out.push(Site {
                file: file.to_owned(),
                line: src[..i].matches('\n').count() + 1,
                tag,
            });
        }
        i = end.max(i + 1);
    }
    out
}

/// Byte length of the opening tag starting at `src[0] == '<'`, up to and
/// including its `>`.
///
/// Leptos attribute values are Rust expressions, so the scan tracks
/// nesting and string literals and only accepts a `>` outside both. It
/// also refuses the `>` of `=>`, `->`, `>=` and `>>`. A bare `a > b`
/// at depth zero would end the tag early and could hide a handler that
/// follows it.
fn opening_tag_end(src: &str) -> Option<usize> {
    let b = src.as_bytes();
    let mut depth = 0usize;
    let mut i = 1usize;
    while i < b.len() {
        match b[i] {
            b'"' => {
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
                i += 1;
            }
            b'(' | b'[' | b'{' => {
                depth += 1;
                i += 1;
            }
            b')' | b']' | b'}' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b'>' if depth == 0 => {
                let prev = b[i - 1];
                let next = b.get(i + 1).copied();
                if matches!(prev, b'=' | b'-' | b'>') || next == Some(b'=') || next == Some(b'>') {
                    i += 1;
                } else {
                    return Some(i + 1);
                }
            }
            _ => i += 1,
        }
    }
    None
}

fn comment_stripped(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut kept: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut depth = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"/*") {
            depth += 1;
            i += 2;
        } else if depth > 0 && bytes[i..].starts_with(b"*/") {
            depth -= 1;
            i += 2;
        } else {
            if depth == 0 {
                kept.push(bytes[i]);
            } else if bytes[i] == b'\n' {
                kept.push(b'\n');
            }
            i += 1;
        }
    }
    let out = String::from_utf8(kept).expect("dropping whole comment spans keeps the rest valid");
    out.lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn source_files() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut out = Vec::new();
    collect(&root, &mut out);
    out.sort();
    assert!(
        out.len() > 20,
        "only {} source files found under {} — the walk is looking in the wrong place",
        out.len(),
        root.display(),
    );
    out
}

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap_or_else(|e| panic!("read {}: {e}", dir.display())) {
        let path = entry.expect("a readable directory entry").path();
        if path.is_dir() {
            collect(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn no_app_pseudo_button_survives() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut offenders = Vec::new();
    for path in source_files() {
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .into_owned();
        let src = fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {rel}: {e}"));
        for site in pseudo_button_sites(&rel, &src) {
            offenders.push(format!("{}:{} <{}>", site.file, site.line, site.tag));
        }
    }

    assert!(
        offenders.is_empty(),
        "these elements act on a press but are not controls (ADR-0029): {}\n\
         Make each one a `<button type=\"button\">` or an `<a href>` with an \
         accessible name, and prove it in a spec under e2e/tests/.",
        offenders.join(", "),
    );
}
