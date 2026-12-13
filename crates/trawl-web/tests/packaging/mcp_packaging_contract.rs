// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The `[web.mcp]` settings are one contract across the config crate, the
//! chart and the operator docs (ADR-0072): the chart's defaults are the
//! crate's defaults, every documented example loads, and what the chart
//! renders is what trawl-web accepts.

use std::path::{Path, PathBuf};
use std::process::Command;

use trawl_config::{Config, WebMcpConfig};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the workspace root must exist relative to the crate")
}

fn read(relative: &str) -> String {
    let path = repo_root().join(relative);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// Loads a `[web.mcp]` table the way trawld does, so validation runs.
fn load(table: &str) -> WebMcpConfig {
    Config::from_toml(&format!("[server]\n[data]\npath = '/data'\n{table}"))
        .unwrap_or_else(|e| panic!("an unloadable [web.mcp] table:\n{table}\n{e}"))
        .web
        .mcp
}

/// The `web.mcp` block of `values.yaml`, as `key: value` pairs with
/// comments dropped. Deliberately not a YAML parse: the block is flat
/// scalars plus one list, and the workspace carries no YAML parser.
fn values_mcp_block(values: &str) -> Vec<(String, String)> {
    let mut lines = values.lines();
    lines
        .by_ref()
        .find(|l| *l == "web:")
        .expect("values.yaml must have a top-level web block");
    lines
        .by_ref()
        .find(|l| *l == "  mcp:")
        .expect("values.yaml must declare web.mcp");
    lines
        .take_while(|l| l.starts_with("    ") || l.trim().is_empty())
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .collect()
}

fn value<'a>(block: &'a [(String, String)], key: &str) -> &'a str {
    block.iter().find(|(k, _)| k == key).map_or_else(
        || panic!("values.yaml must state web.mcp.{key}"),
        |(_, v)| v.as_str(),
    )
}

/// Fenced `toml` blocks that declare `[web.mcp]`.
fn documented_mcp_tables(markdown: &str) -> Vec<String> {
    let mut tables = Vec::new();
    let mut current: Option<String> = None;
    for line in markdown.lines() {
        match current.as_mut() {
            None if line.trim() == "```toml" => current = Some(String::new()),
            None => {}
            Some(block) if line.trim() == "```" => {
                if block.lines().any(|l| l.trim() == "[web.mcp]") {
                    tables.push(std::mem::take(block));
                }
                current = None;
            }
            Some(block) => {
                block.push_str(line);
                block.push('\n');
            }
        }
    }
    tables
}

#[test]
fn chart_defaults_are_the_config_defaults() {
    let block = values_mcp_block(&read("chart/trawl/values.yaml"));
    let defaults = WebMcpConfig::default();
    assert_eq!(value(&block, "enabled"), defaults.enabled.to_string());
    assert_eq!(
        value(&block, "toolTimeoutSecs"),
        defaults.tool_timeout_secs.to_string()
    );
    assert_eq!(value(&block, "timezone"), defaults.timezone);
    assert_eq!(value(&block, "allowedHosts"), "[]");
    assert_eq!(value(&block, "exposeOnMainService"), "false");
    assert!(
        !block
            .iter()
            .any(|(k, _)| k.to_ascii_lowercase().contains("key")
                || k.to_ascii_lowercase().contains("token")),
        "the chart must hold no MCP key setting: {block:?}"
    );
}

#[test]
fn every_documented_web_mcp_table_loads() {
    let docs = read("docs/src/content/docs/reference/configuration.md");
    let tables = documented_mcp_tables(&docs);
    assert!(
        !tables.is_empty(),
        "the configuration reference must show a [web.mcp] example"
    );
    for table in tables {
        let mcp = load(&table);
        assert!(
            mcp.enabled,
            "a documented example should enable the listener"
        );
        mcp.validate().expect("documented example validates");
    }
}

#[test]
fn the_helm_guide_states_the_chart_defaults() {
    let guide = read("docs/src/content/docs/operate/deploy-kubernetes.md");
    let block = values_mcp_block(&read("chart/trawl/values.yaml"));
    for (key, row) in [
        ("enabled", "`web.mcp.enabled`"),
        ("port", "`web.mcp.port`"),
        ("toolTimeoutSecs", "`web.mcp.toolTimeoutSecs`"),
        ("timezone", "`web.mcp.timezone`"),
        ("exposeOnMainService", "`web.mcp.exposeOnMainService`"),
    ] {
        let line = guide
            .lines()
            .find(|l| l.starts_with(&format!("| {row} |")))
            .unwrap_or_else(|| panic!("the Helm guide must list {row}"));
        let expected = format!("| `{}` |", value(&block, key));
        assert!(
            line.contains(&expected),
            "{row}: expected {expected} in {line}"
        );
    }
}

/// `None` means helm is not installed; the render assertions in
/// `chart/trawl/tests/render.sh` still run in CI.
fn render_configmap(extra: &[&str]) -> Option<std::process::Output> {
    let chart = repo_root().join("chart/trawl");
    let output = Command::new("helm")
        .args(["template", "trawl"])
        .arg(&chart)
        .args(["--show-only", "templates/configmap.yaml"])
        .args(["--set-string", "image.tag=source-render-test"])
        .args(["--set", "auth.database.existingSecret=test-fleet-dsn"])
        .args(["--set", "storage.database.existingSecret=test-trawl-dsn"])
        .args(["--set", "web.enabled=true"])
        .args([
            "--set-string",
            "web.publicOrigins[0]=https://trawl.example.com",
        ])
        .args(extra)
        .output();
    match output {
        Ok(out) => Some(out),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => panic!("could not run helm: {e}"),
    }
}

fn helm_configmap(extra: &[&str]) -> Option<String> {
    let out = render_configmap(extra)?;
    assert!(
        out.status.success(),
        "the chart must render: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Some(String::from_utf8(out.stdout).expect("helm output must be UTF-8"))
}

/// The rendered `[web.mcp]` table, up to the next table or the end of the
/// embedded file.
fn rendered_mcp_table(configmap: &str) -> Option<String> {
    let mut lines = configmap.lines().map(str::trim);
    lines.by_ref().find(|l| *l == "[web.mcp]")?;
    let body = lines
        .take_while(|l| !l.is_empty() && !l.starts_with('['))
        .collect::<Vec<_>>()
        .join("\n");
    Some(format!("[web.mcp]\n{body}\n"))
}

#[test]
fn the_chart_renders_a_table_trawl_web_accepts() {
    let Some(off) = helm_configmap(&[]) else {
        return;
    };
    assert_eq!(rendered_mcp_table(&off), None, "web.mcp is off by default");

    let on = helm_configmap(&[
        "--set",
        "web.mcp.enabled=true",
        "--set-string",
        "web.mcp.allowedHosts[0]=trawl-mcp.trawl.svc.cluster.local",
        "--set-string",
        "web.mcp.allowedHosts[1]=trawl.example.com:9191",
        "--set",
        "web.mcp.port=9191",
        "--set",
        "web.mcp.toolTimeoutSecs=30",
        "--set-string",
        "web.mcp.timezone=+02:00",
    ])
    .expect("helm ran once already");
    let table = rendered_mcp_table(&on).expect("an enabled chart renders [web.mcp]");
    let mcp = load(&table);
    assert_eq!(
        mcp,
        WebMcpConfig {
            enabled: true,
            bind_addr: Some("0.0.0.0:9191".to_owned()),
            allowed_hosts: vec![
                "trawl-mcp.trawl.svc.cluster.local".to_owned(),
                "trawl.example.com:9191".to_owned(),
            ],
            tool_timeout_secs: 30,
            timezone: "+02:00".to_owned(),
        }
    );
}

/// Keep the chart grammar in step with the startup parser. On success
/// compare the rendered values too, so a rejected input cannot be silently
/// replaced by a default.
#[test]
fn chart_checks_hosts_and_zones_against_startup_validation() {
    let hosts = [
        "mcp.example.com",
        "TRAWL_mcp:00080",
        "127.0.0.1:65535",
        "[::]",
        "[fd00::1]:8091",
        "[1:2:3:4:5:6:7:8]",
        "[::ffff:192.0.2.1]:1",
        "",
        "https://mcp.example.com",
        "host/path",
        "user@host",
        "*.example.com",
        "host:",
        "host:0",
        "host:65536",
        "host:99999999999999999999",
        "::1",
        "[::1",
        "[abc]",
        "[1::2::3]",
        "[:::1]",
        "[1:2:3:4:5:6:7::8]",
        "[::ffff:192.0.2.256]",
        "[::ffff:192.0.02.1]",
    ];
    let zones = [
        "UTC",
        " LoCaL ",
        "+05:30",
        "-23:59",
        "",
        "Europe/Warsaw",
        "+24:00",
        "+2:00",
        "-01:60",
    ];
    for (host, zone) in hosts
        .into_iter()
        .map(|host| (host, "UTC"))
        .chain(zones.into_iter().map(|zone| ("mcp.example.com", zone)))
    {
        let expected = WebMcpConfig {
            enabled: true,
            bind_addr: Some("0.0.0.0:8091".to_owned()),
            allowed_hosts: vec![host.to_owned()],
            timezone: zone.to_owned(),
            ..WebMcpConfig::default()
        };
        let Some(out) = render_configmap(&[
            "--set",
            "web.mcp.enabled=true",
            "--set-string",
            &format!("web.mcp.allowedHosts[0]={host}"),
            "--set-string",
            &format!("web.mcp.timezone={zone}"),
        ]) else {
            return;
        };
        let error = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.success(),
            expected.validate().is_ok(),
            "{host:?} {zone:?}: {error}"
        );
        if out.status.success() {
            let table = rendered_mcp_table(&String::from_utf8_lossy(&out.stdout)).unwrap();
            assert_eq!(load(&table), expected);
        } else {
            let setting = if zone == "UTC" {
                "web.mcp.allowedHosts[0]"
            } else {
                "web.mcp.timezone"
            };
            assert!(error.contains(setting), "{error}");
        }
    }
}
