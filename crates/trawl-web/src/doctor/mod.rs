// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `trawl-web --doctor` (ADR-0047).
//!
//! Every row is built from [`output`]'s constructors, which accept no
//! free-form text, so no error text, origin, upstream URL, certificate
//! name or key reaches the report.

use std::io::{self, Write};
use std::net::ToSocketAddrs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use trawl_api::doctor::{Outcome, Report, Target, Vantage, reason};

use crate::config::{
    ConfigError, CookieSettings, KeySource, Origins, PinnedRoots, RuntimeParts, SettingSource,
    Sources, UpstreamPlan,
};

pub mod output;
pub mod read;
mod settings;
mod upstream;

pub use output::Format;
use output::{Row, SelectedPath, Selection, Text, UserName};

/// `proxy.upstream.health.<key>` rows are part of
/// [`WebCheck::UpstreamHealth`] and share its prerequisite.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebCheck {
    /// The `--config` file reads and parses as the whole schema, and the
    /// enabled listen addresses resolve, as at startup.
    Config,
    /// The effective user and uid the doctor ran as.
    Identity,
    /// A non-empty, valid browser-origin allowlist resolves.
    PublicOrigins,
    /// The session cookie's domain, path, Secure flag and lifetime resolve.
    CookieSettings,
    /// A persistent cookie key source is selected and usable.
    CookieKey,
    /// The upstream URL is https without userinfo, and its trust resolves.
    UpstreamTrust,
    /// trawld's health endpoint answers through the production client, one
    /// row per reported check.
    UpstreamHealth,
}

impl WebCheck {
    pub const ALL: [Self; 7] = [
        Self::Config,
        Self::Identity,
        Self::PublicOrigins,
        Self::CookieSettings,
        Self::CookieKey,
        Self::UpstreamTrust,
        Self::UpstreamHealth,
    ];

    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Config => "proxy.config",
            Self::Identity => "proxy.identity",
            Self::PublicOrigins => "proxy.public_origins",
            Self::CookieSettings => "proxy.cookie_settings",
            Self::CookieKey => "proxy.cookie_key",
            Self::UpstreamTrust => "proxy.upstream.trust",
            Self::UpstreamHealth => "proxy.upstream.health",
        }
    }

    /// The checks that must be satisfied before this one looks: `complete`
    /// with any reason, or `not_sampled` with reason `ran_as_root`.
    ///
    /// Every component comes from the parsed file. The Secure rule judges
    /// the effective origins, so the cookie settings wait on them, and
    /// health is asked only through a trust that resolved.
    #[must_use]
    pub const fn prerequisites(self) -> &'static [Self] {
        match self {
            Self::Config | Self::Identity => &[],
            Self::PublicOrigins | Self::CookieKey | Self::UpstreamTrust => &[Self::Config],
            Self::CookieSettings => &[Self::Config, Self::PublicOrigins],
            Self::UpstreamHealth => &[Self::UpstreamTrust],
        }
    }

    /// Only the cookie key may assert access, and only its row for a
    /// `cookie_secret_path` file carries [`Row::access`]; a root run reports
    /// that row's `complete` as `not_sampled`, reason `ran_as_root`.
    #[must_use]
    pub const fn is_access(self) -> bool {
        matches!(self, Self::CookieKey)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunAs {
    pub uid: Option<u32>,
    pub root: bool,
}

impl RunAs {
    #[must_use]
    pub fn current() -> Self {
        #[cfg(unix)]
        {
            let uid = rustix::process::geteuid().as_raw();
            Self {
                uid: Some(uid),
                root: uid == 0,
            }
        }
        #[cfg(not(unix))]
        {
            Self {
                uid: None,
                root: false,
            }
        }
    }
}

/// Each component slot holds its component's selection and source, or the
/// error that component failed with, which only that component's row
/// reports. No group reads another's slots.
pub(crate) struct Ctx {
    pub(crate) config_path: SelectedPath,
    pub(crate) run_as: RunAs,
    pub(crate) public_origins: Result<Origins, ConfigError>,
    pub(crate) cookie_settings: Result<CookieSettings, ConfigError>,
    pub(crate) cookie_key: Result<KeySource, ConfigError>,
    pub(crate) upstream: Result<UpstreamPlan, ConfigError>,
    /// Filled by `proxy.upstream.trust` when the trust source is a pinned
    /// CA file and it read and parsed: the roots the probe trusts, so the
    /// file is read once. `None` under the platform roots, and whenever
    /// the trust check did not complete, which blocks the probe.
    pub(crate) pinned_roots: Option<PinnedRoots>,
}

/// The component slots carry configured values and errors whose text can
/// quote them, so `Ctx`'s `Debug` shows only the path, the user and the
/// slots' own value-free `Debug`.
impl std::fmt::Debug for Ctx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fn slot<T: std::fmt::Debug>(result: &Result<T, ConfigError>) -> String {
            match result {
                Ok(value) => format!("{value:?}"),
                Err(_) => "Err(<config error>)".to_owned(),
            }
        }
        f.debug_struct("Ctx")
            .field("config_path", &self.config_path)
            .field("run_as", &self.run_as)
            .field("public_origins", &slot(&self.public_origins))
            .field("cookie_settings", &slot(&self.cookie_settings))
            .field("cookie_key", &slot(&self.cookie_key))
            .field("upstream", &slot(&self.upstream))
            .field("pinned_roots", &self.pinned_roots.is_some())
            .finish()
    }
}

#[derive(Debug)]
#[must_use = "a gated check must record its row"]
pub(crate) struct Gate {
    check: WebCheck,
}

impl Gate {
    pub(crate) const fn check(&self) -> WebCheck {
        self.check
    }
}

#[derive(Debug)]
pub(crate) struct Runner {
    root: bool,
    /// Each check's own row, in order: what prerequisites are judged on.
    outcomes: Vec<(WebCheck, Outcome, Option<&'static str>)>,
    open: Option<WebCheck>,
    rows: Vec<Row>,
    notes: Vec<String>,
}

impl Runner {
    pub(crate) fn new(run_as: RunAs) -> Self {
        Self {
            root: run_as.root,
            outcomes: Vec::new(),
            open: None,
            rows: Vec::new(),
            notes: Vec::new(),
        }
    }

    /// # Panics
    /// When `check` is not the next check, or the last gate was not
    /// recorded. Both are bugs in a group, never input.
    pub(crate) fn gate(&mut self, check: WebCheck) -> Option<Gate> {
        assert!(self.open.is_none(), "a gated check was not recorded");
        assert_eq!(
            WebCheck::ALL.get(self.outcomes.len()),
            Some(&check),
            "checks run once each, in WebCheck::ALL order"
        );
        if let Some(by) = check
            .prerequisites()
            .iter()
            .find(|pre| !self.satisfied(**pre))
        {
            self.push(Row::blocked(check, *by));
            return None;
        }
        self.open = Some(check);
        Some(Gate { check })
    }

    pub(crate) fn record(&mut self, gate: Gate, row: Row) {
        self.record_with(gate, row, Vec::new());
    }

    /// Record the row of a gated check and its per-key rows, such as
    /// `proxy.upstream.health` and its `proxy.upstream.health.<key>` rows.
    /// The check's own row is what its dependents are judged on.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "taking the gate by value spends it: one row per gate"
    )]
    pub(crate) fn record_with(&mut self, gate: Gate, row: Row, keyed: Vec<Row>) {
        let Gate { check } = gate;
        assert_eq!(self.open.take(), Some(check), "record follows gate");
        assert!(
            row.check() == check && !row.is_keyed(),
            "the check's own row"
        );
        assert!(
            !row.is_access() || check.is_access(),
            "only an access check's row asserts access"
        );
        assert!(
            keyed
                .iter()
                .all(|sub| sub.check() == check && sub.is_keyed() && !sub.is_access()),
            "keyed rows of the gated check"
        );
        let row = if self.root { row.into_root_run() } else { row };
        self.push(row);
        self.rows.extend(keyed);
    }

    pub(crate) fn outcome(&self, check: WebCheck) -> Option<(Outcome, Option<&'static str>)> {
        self.outcomes
            .iter()
            .find(|(recorded, ..)| *recorded == check)
            .map(|(_, outcome, reason)| (*outcome, *reason))
    }

    /// Add a report-level note, which never changes an outcome.
    #[expect(dead_code, reason = "a group may add a note; none does yet")]
    pub(crate) fn note(&mut self, note: Text) {
        self.notes.push(note.into_string());
    }

    fn satisfied(&self, check: WebCheck) -> bool {
        match self.outcome(check) {
            Some((Outcome::Complete, _)) => true,
            Some((Outcome::NotSampled, Some(why))) => why == reason::RAN_AS_ROOT,
            _ => false,
        }
    }

    fn push(&mut self, row: Row) {
        self.outcomes
            .push((row.check(), row.outcome(), row.reason()));
        self.rows.push(row);
    }

    fn finish(self, target: Target) -> Report {
        assert_eq!(
            self.outcomes.len(),
            WebCheck::ALL.len(),
            "every check records one row"
        );
        let checks = self.rows.into_iter().map(Row::into_check).collect();
        Report::new(Vantage::Web, target, checks, self.notes)
    }
}

const SHUTDOWN_BUDGET: Duration = Duration::from_secs(1);

/// How long expanding `~` in the `--config` path may take: a file read's
/// budget. With HOME unset or empty the expansion asks the password
/// database, which can be a network service. The key and pin paths expand
/// in their own bounded reads ([`read`]).
const VALIDATE_DEADLINE: Duration = read::READ_DEADLINE;

/// How long resolving the listen address may take: a file read's budget.
/// A host name resolves through the system resolver, which can be a
/// network service.
const LISTEN_RESOLVE_DEADLINE: Duration = read::READ_DEADLINE;

/// How long the running user's name may take to look up. The password
/// database can be a network service.
const USER_LOOKUP_DEADLINE: Duration = Duration::from_secs(2);

/// Call on the main thread, before any runtime or subscriber exists.
#[must_use]
pub fn run(config: &Path, format: Option<Format>) -> u8 {
    install_panic_hook(io::stderr);
    let format = format.unwrap_or_else(Format::detect);
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        eprintln!("[trawl-web] doctor refused: its async runtime could not be built");
        return 1;
    };
    // The probe's client verifies TLS with this provider, the one startup
    // installs. An earlier install in this process is the same provider.
    let _ = rustls::crypto::ring::default_provider().install_default();
    let report = runtime.block_on(check(config));
    runtime.shutdown_timeout(SHUTDOWN_BUDGET);

    let stdout = io::stdout();
    let mut out = stdout.lock();
    if output::render(&report, format, &mut out)
        .and_then(|()| out.flush())
        .is_err()
    {
        return 1;
    }
    report.verdict().exit_code()
}

const PANIC_LINE: &str = "[trawl-web] doctor stopped a check: an internal error occurred";

/// A dependency's panic message can quote what it was given, such as
/// an upstream URL, so no part of it reaches the output.
fn install_panic_hook<W: Write>(sink: impl Fn() -> W + Send + Sync + 'static) {
    std::panic::set_hook(Box::new(move |_| {
        let _ = writeln!(sink(), "{PANIC_LINE}");
    }));
}

pub async fn check(config_arg: &Path) -> Report {
    let run_as = RunAs::current();
    let mut runner = Runner::new(run_as);

    let (shown, sources) = check_config(&mut runner, config_arg).await;
    check_identity(&mut runner, run_as).await;

    if let Some(sources) = sources {
        let Sources {
            public_origins,
            cookie_key,
            cookie_settings,
            upstream,
            ..
        } = sources;
        let mut ctx = Ctx {
            config_path: shown.clone(),
            run_as,
            public_origins,
            cookie_settings,
            cookie_key,
            upstream,
            pinned_roots: None,
        };
        settings::run(&mut runner, &mut ctx).await;
        upstream::run(&mut runner, &mut ctx).await;
    } else {
        for check in &WebCheck::ALL[2..] {
            let gate = runner.gate(*check);
            assert!(
                gate.is_none(),
                "every check after identity needs the config"
            );
        }
    }

    runner.finish(Target {
        origin: None,
        source: format!("--config {}", shown.as_shown()),
    })
}

fn tilde_path(path: &Path) -> PathBuf {
    PathBuf::from(shellexpand::tilde(&path.to_string_lossy()).into_owned())
}

async fn check_config(runner: &mut Runner, arg: &Path) -> (SelectedPath, Option<Sources>) {
    let gate = runner
        .gate(WebCheck::Config)
        .expect("proxy.config has no prerequisite");
    let check = WebCheck::Config;
    let expanded = blocking_within(VALIDATE_DEADLINE, {
        let arg = arg.to_owned();
        move || tilde_path(&arg)
    })
    .await;
    let shown = SelectedPath::new(Selection::ConfigFlag, expanded.as_deref().unwrap_or(arg));
    let source = Text::new("--config ").path(&shown);
    let fix = Text::new("correct the setting in ").path(&shown);

    let loaded = async {
        let path = expanded.map_err(|unfinished| {
            unfinished_config(
                unfinished,
                "expanding ~ in the --config path did not finish",
            )
        })?;
        let bytes = read::read(path, read::cap::CONFIG)
            .await
            .map_err(config_read_fault)?;
        let text = String::from_utf8(bytes).map_err(|_| {
            Row::failed(check, "the configuration is not UTF-8 text").next(fix.clone())
        })?;
        let config = trawl_config::Config::parse_toml(&text).map_err(|error| match error {
            trawl_config::ConfigError::Parse { reason, .. } => {
                Row::failed(check, "the configuration does not parse")
                    .detail(Text::new(reason))
                    .next(fix.clone())
            }
            trawl_config::ConfigError::Io { .. } | trawl_config::ConfigError::Validation(_) => {
                Row::failed(check, "the configuration does not parse").next(fix.clone())
            }
        })?;
        if config.web.mcp.validate().is_err() {
            return Err(
                Row::failed(check, "the MCP listener settings are invalid").next(fix.clone())
            );
        }
        let sources = Sources::resolve(
            &config.web,
            Some(&config.server),
            RuntimeParts::from_process_env(),
        );
        let listen_at = match &sources.bind_addr {
            Ok(listen_at) => listen_at.clone(),
            Err(error) => return Err(bind_addr_fault(error)),
        };
        let mcp = config.web.mcp;
        blocking_within(LISTEN_RESOLVE_DEADLINE, move || {
            if !listen_addr_resolves(&listen_at.addr) {
                return Err(unresolved_listen_addr(listen_at.from));
            }
            if mcp.enabled && !mcp.bind_addr.as_deref().is_some_and(listen_addr_resolves) {
                return Err(Row::failed(
                    check,
                    "web.mcp.bind_addr is not a host:port that resolves",
                )
                .next(fix));
            }
            Ok(())
        })
        .await
        .map_err(|unfinished| {
            unfinished_config(unfinished, "resolving the listen address did not finish")
        })??;
        Ok((listen_at.from, sources))
    }
    .await;
    match loaded {
        Ok((bind_from, sources)) => {
            let row = Row::complete(check)
                .detail(Text::new("parses; the listen address comes from ").setting(bind_from))
                .source(source);
            runner.record(gate, row);
            (shown, Some(sources))
        }
        Err(row) => {
            runner.record(gate, row.source(source));
            (shown, None)
        }
    }
}

fn config_read_fault(fault: read::ReadFault) -> Row {
    use read::ReadFault;
    let check = WebCheck::Config;
    let pass_path = || Text::new("pass the path of trawld.toml to --config");
    match fault {
        ReadFault::Missing => {
            Row::failed(check, "the configuration file does not exist").next(pass_path())
        }
        ReadFault::NotRegular => {
            Row::failed(check, "the configuration is not a regular file").next(pass_path())
        }
        ReadFault::SymlinkLoop => {
            Row::failed(check, "the configuration path is a symlink loop").next(pass_path())
        }
        ReadFault::PermissionDenied => Row::not_sampled(check, reason::PERMISSION_DENIED).next(
            Text::new("rerun as the service user, which can read its configuration"),
        ),
        ReadFault::TooLarge => Row::not_sampled(check, reason::TOO_LARGE).detail(
            Text::new("the doctor reads at most ")
                .int(read::cap::CONFIG)
                .lit(" bytes"),
        ),
        ReadFault::TimedOut => Row::not_sampled(check, reason::TIMED_OUT),
        ReadFault::Io => Row::not_sampled(check, reason::UNREADABLE),
    }
}

/// The `proxy.config` row for a listen address that does not resolve. The
/// only way it fails is `TRAWL_WEB_BIND_ADDR` set to text that is not
/// UTF-8.
fn bind_addr_fault(error: &ConfigError) -> Row {
    let row = Row::failed(WebCheck::Config, "the listen address does not resolve");
    match error {
        ConfigError::EnvUtf8 { .. } => row.next(
            Text::new("set ")
                .lit(crate::config::ENV_BIND_ADDR)
                .lit(" to UTF-8 text, or unset it"),
        ),
        _ => row,
    }
}

/// Whether `addr` resolves to at least one socket address, as startup's
/// `TcpListener::bind` resolves it before binding: a literal `ip:port` or
/// `[ipv6]:port` parses, and a `host:port` asks the system resolver.
/// Startup fails before serving on text that is neither, on a port out of
/// range, and on a name with no address. Nothing is bound or connected.
/// Blocking: call it on the blocking pool.
fn listen_addr_resolves(addr: &str) -> bool {
    addr.to_socket_addrs()
        .is_ok_and(|mut found| found.next().is_some())
}

/// Neither the address nor the resolver's error is shown: both quote the
/// operator's text.
fn unresolved_listen_addr(from: SettingSource) -> Row {
    Row::failed(
        WebCheck::Config,
        "the listen address is not a host:port that resolves",
    )
    .detail(Text::new("the listen address comes from ").setting(from))
    .next(Text::new(
        "set it to a host and a port from 0 to 65535, such as a loopback address and a free port",
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unfinished {
    TimedOut,
    Panicked,
}

/// Work past the deadline is left on its thread, which the runtime's
/// bounded shutdown ([`SHUTDOWN_BUDGET`]) does not wait out.
async fn blocking_within<T: Send + 'static>(
    deadline: Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, Unfinished> {
    match tokio::time::timeout(deadline, tokio::task::spawn_blocking(work)).await {
        Ok(Ok(done)) => Ok(done),
        Ok(Err(_)) => Err(Unfinished::Panicked),
        Err(_) => Err(Unfinished::TimedOut),
    }
}

fn unfinished_config(unfinished: Unfinished, what: &'static str) -> Row {
    let check = WebCheck::Config;
    match unfinished {
        Unfinished::TimedOut => Row::not_sampled(check, reason::TIMED_OUT).detail(Text::new(what)),
        Unfinished::Panicked => Row::not_sampled(check, reason::UNREADABLE),
    }
}

async fn check_identity(runner: &mut Runner, run_as: RunAs) {
    let gate = runner
        .gate(WebCheck::Identity)
        .expect("proxy.identity has no prerequisite");
    let check = WebCheck::Identity;
    let Some(uid) = run_as.uid else {
        runner.record(
            gate,
            Row::complete(check).detail(Text::new("this platform has no uid")),
        );
        return;
    };
    let name = user_name(uid).await;
    let mut detail = Text::new("uid ").int(uid);
    if let Some(name) = &name {
        detail = detail.lit(" (").user(name).lit(")");
    }
    let row = if run_as.root {
        Row::not_sampled(check, reason::RAN_AS_ROOT)
            .detail(detail.lit("; root reads what the service user may not"))
            .next(Text::new(
                "rerun as the service user, such as trawl-web, to check what it can read",
            ))
    } else {
        Row::complete(check).detail(detail)
    };
    runner.record(gate, row);
}

async fn user_name(uid: u32) -> Option<UserName> {
    #[cfg(unix)]
    {
        let lookup = tokio::task::spawn_blocking(move || {
            nix::unistd::User::from_uid(nix::unistd::Uid::from_raw(uid))
                .ok()
                .flatten()
                .and_then(|user| UserName::new(&user.name))
        });
        tokio::time::timeout(USER_LOOKUP_DEADLINE, lookup)
            .await
            .ok()
            .and_then(Result::ok)
            .flatten()
    }
    #[cfg(not(unix))]
    {
        let _ = uid;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_checks_form_an_ordered_graph() {
        use WebCheck as C;
        let ids: Vec<&str> = WebCheck::ALL.iter().map(|c| c.id()).collect();
        assert_eq!(
            ids,
            [
                "proxy.config",
                "proxy.identity",
                "proxy.public_origins",
                "proxy.cookie_settings",
                "proxy.cookie_key",
                "proxy.upstream.trust",
                "proxy.upstream.health",
            ]
        );
        let mut unique = ids.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), WebCheck::ALL.len());

        for (at, check) in WebCheck::ALL.iter().enumerate() {
            for pre in check.prerequisites() {
                assert!(
                    WebCheck::ALL[..at].contains(pre),
                    "{check:?} waits on {pre:?}, which does not come before it"
                );
            }
        }
        let edges: [(C, &[C]); 7] = [
            (C::Config, &[]),
            (C::Identity, &[]),
            (C::PublicOrigins, &[C::Config]),
            (C::CookieSettings, &[C::Config, C::PublicOrigins]),
            (C::CookieKey, &[C::Config]),
            (C::UpstreamTrust, &[C::Config]),
            (C::UpstreamHealth, &[C::UpstreamTrust]),
        ];
        for (check, pres) in edges {
            assert_eq!(check.prerequisites(), pres, "{check:?}");
        }
        let access: Vec<C> = C::ALL.into_iter().filter(|c| c.is_access()).collect();
        assert_eq!(access, [C::CookieKey]);

        let grouped: Vec<C> = [&settings::CHECKS[..], &upstream::CHECKS[..]].concat();
        assert_eq!(grouped, C::ALL[2..]);
    }

    fn run_as(root: bool) -> RunAs {
        RunAs {
            uid: Some(if root { 0 } else { 1000 }),
            root,
        }
    }

    fn step(runner: &mut Runner, check: WebCheck, row: impl FnOnce() -> Row) {
        if let Some(gate) = runner.gate(check) {
            runner.record(gate, row());
        }
    }

    fn summary(report: &Report) -> Vec<(&str, Outcome, Option<&str>, Option<&str>)> {
        report
            .checks()
            .iter()
            .map(|c| {
                (
                    c.id.as_str(),
                    c.outcome,
                    c.reason.as_deref(),
                    c.blocked_by.as_deref(),
                )
            })
            .collect()
    }

    fn target() -> Target {
        Target {
            origin: None,
            source: "--config /etc/trawl/trawld.toml".to_owned(),
        }
    }

    #[test]
    fn every_check_gets_exactly_one_row() {
        use WebCheck as C;
        let mut runner = Runner::new(run_as(false));
        for check in &C::ALL[..6] {
            step(&mut runner, *check, || Row::complete(*check));
        }
        let gate = runner.gate(C::UpstreamHealth).expect("trust completed");
        let key = |name| output::HealthKey::new(name).expect("a health key");
        runner.record_with(
            gate,
            Row::complete(C::UpstreamHealth),
            vec![
                Row::for_key(C::UpstreamHealth, key("duckdb"), Outcome::Complete, None),
                Row::for_key(C::UpstreamHealth, key("data_path"), Outcome::Complete, None),
            ],
        );
        let report = runner.finish(target());
        let ids: Vec<&str> = report.checks().iter().map(|c| c.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "proxy.config",
                "proxy.identity",
                "proxy.public_origins",
                "proxy.cookie_settings",
                "proxy.cookie_key",
                "proxy.upstream.trust",
                "proxy.upstream.health",
                "proxy.upstream.health.duckdb",
                "proxy.upstream.health.data_path",
            ]
        );
        assert_eq!(report.vantage(), Vantage::Web);
        assert_eq!(report.verdict(), trawl_api::doctor::Verdict::Pass);
    }

    #[test]
    #[should_panic(expected = "WebCheck::ALL order")]
    fn a_check_runs_only_once() {
        let mut runner = Runner::new(run_as(false));
        step(&mut runner, WebCheck::Config, || {
            Row::complete(WebCheck::Config)
        });
        step(&mut runner, WebCheck::Config, || {
            Row::complete(WebCheck::Config)
        });
    }

    #[test]
    #[should_panic(expected = "WebCheck::ALL order")]
    fn checks_out_of_order_are_a_bug() {
        let mut runner = Runner::new(run_as(false));
        let _ = runner.gate(WebCheck::Identity);
    }

    #[test]
    #[should_panic(expected = "was not recorded")]
    fn a_gate_must_be_recorded_before_the_next() {
        let mut runner = Runner::new(run_as(false));
        let _gate = runner.gate(WebCheck::Config);
        let _ = runner.gate(WebCheck::Identity);
    }

    #[test]
    #[should_panic(expected = "the check's own row")]
    fn a_gate_records_only_its_own_row() {
        let mut runner = Runner::new(run_as(false));
        let gate = runner.gate(WebCheck::Config).unwrap();
        runner.record(gate, Row::complete(WebCheck::Identity));
    }

    #[test]
    #[should_panic(expected = "only an access check's row asserts access")]
    fn only_an_access_check_carries_the_access_mark() {
        let mut runner = Runner::new(run_as(false));
        let gate = runner.gate(WebCheck::Config).unwrap();
        runner.record(gate, Row::complete(WebCheck::Config).access());
    }

    #[test]
    #[should_panic(expected = "every check records one row")]
    fn a_report_needs_every_check() {
        let mut runner = Runner::new(run_as(false));
        step(&mut runner, WebCheck::Config, || {
            Row::complete(WebCheck::Config)
        });
        let _ = runner.finish(target());
    }

    #[test]
    fn a_prerequisite_that_did_not_complete_blocks_its_dependents() {
        use WebCheck as C;
        let mut runner = Runner::new(run_as(false));
        step(&mut runner, C::Config, || Row::complete(C::Config));
        step(&mut runner, C::Identity, || Row::complete(C::Identity));
        step(&mut runner, C::PublicOrigins, || {
            Row::failed(C::PublicOrigins, "the origin list is empty")
        });
        step(&mut runner, C::CookieSettings, || unreachable!("blocked"));
        step(&mut runner, C::CookieKey, || {
            Row::not_configured(C::CookieKey, reason::EPHEMERAL_EACH_START)
        });
        step(&mut runner, C::UpstreamTrust, || {
            Row::not_sampled(C::UpstreamTrust, reason::CA_NOT_PRESENT)
        });
        step(&mut runner, C::UpstreamHealth, || unreachable!("blocked"));
        let report = runner.finish(target());
        let rows = summary(&report);
        assert_eq!(
            rows[3],
            (
                "proxy.cookie_settings",
                Outcome::NotSampled,
                Some("blocked"),
                Some("proxy.public_origins")
            )
        );
        assert_eq!(
            rows[6],
            (
                "proxy.upstream.health",
                Outcome::NotSampled,
                Some("blocked"),
                Some("proxy.upstream.trust")
            )
        );
        assert_eq!(report.verdict(), trawl_api::doctor::Verdict::Fail);

        let mut runner = Runner::new(run_as(false));
        step(&mut runner, C::Config, || {
            Row::failed(C::Config, "the configuration does not parse")
        });
        step(&mut runner, C::Identity, || Row::complete(C::Identity));
        for check in &C::ALL[2..] {
            step(&mut runner, *check, || unreachable!("blocked"));
        }
        let report = runner.finish(target());
        for (id, outcome, why, by) in &summary(&report)[2..] {
            assert_eq!(*outcome, Outcome::NotSampled, "{id}");
            assert_eq!(*why, Some("blocked"), "{id}");
            let expected = if *id == "proxy.upstream.health" {
                "proxy.upstream.trust"
            } else {
                "proxy.config"
            };
            assert_eq!(*by, Some(expected), "{id}");
        }
    }

    #[test]
    fn a_root_run_samples_content_not_access() {
        use WebCheck as C;
        let mut runner = Runner::new(run_as(true));
        for check in C::ALL {
            step(&mut runner, check, || {
                let row = Row::complete(check);
                if check == C::CookieKey {
                    row.access()
                } else {
                    row
                }
            });
        }
        let report = runner.finish(target());
        for (id, outcome, why, by) in summary(&report) {
            if id == "proxy.cookie_key" {
                assert_eq!(
                    (outcome, why),
                    (Outcome::NotSampled, Some(reason::RAN_AS_ROOT))
                );
            } else {
                assert_eq!(outcome, Outcome::Complete, "{id}");
            }
            assert_eq!(by, None, "{id}");
        }
        assert_eq!(report.verdict(), trawl_api::doctor::Verdict::Incomplete);

        let mut runner = Runner::new(run_as(true));
        for check in &C::ALL[..5] {
            step(&mut runner, *check, || Row::complete(*check));
        }
        assert_eq!(
            runner.outcome(C::CookieKey),
            Some((Outcome::Complete, None))
        );

        let mut runner = Runner::new(run_as(true));
        for check in &C::ALL[..4] {
            step(&mut runner, *check, || Row::complete(*check));
        }
        step(&mut runner, C::CookieKey, || {
            Row::failed(C::CookieKey, "the key file is not 32 bytes").access()
        });
        assert_eq!(
            runner.outcome(C::CookieKey),
            Some((Outcome::Failed, Some("the key file is not 32 bytes")))
        );
    }

    #[tokio::test]
    async fn identity_as_root_is_never_complete() {
        for (root, outcome) in [(true, Outcome::NotSampled), (false, Outcome::Complete)] {
            let mut runner = Runner::new(run_as(root));
            step(&mut runner, WebCheck::Config, || {
                Row::complete(WebCheck::Config)
            });
            check_identity(&mut runner, run_as(root)).await;
            let recorded = runner.outcome(WebCheck::Identity).unwrap();
            assert_eq!(recorded.0, outcome, "root {root}");
            if root {
                assert_eq!(recorded.1, Some(reason::RAN_AS_ROOT));
            }
        }
    }

    /// The hook is process-global, so another test panicking meanwhile may
    /// add lines; each must be the fixed line.
    #[test]
    fn the_panic_hook_prints_only_a_fixed_line() {
        use std::sync::{Arc, Mutex};

        #[derive(Clone, Default)]
        struct Sink(Arc<Mutex<Vec<u8>>>);
        impl io::Write for Sink {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let sink = Sink::default();
        let previous = std::panic::take_hook();
        let writer = sink.clone();
        install_panic_hook(move || writer.clone());
        let caught = std::panic::catch_unwind(|| {
            panic!("https://user:private-secret@upstream.example/");
        });
        std::panic::set_hook(previous);
        assert!(caught.is_err());

        let written = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
        assert!(!written.is_empty(), "the hook wrote nothing");
        for line in written.lines() {
            assert_eq!(line, PANIC_LINE, "{written}");
        }
    }

    #[tokio::test]
    async fn blocking_work_past_its_deadline_is_timed_out() {
        let (release, blocked) = std::sync::mpsc::channel::<()>();
        let started = std::time::Instant::now();
        let outcome = blocking_within(Duration::from_millis(50), move || blocked.recv()).await;
        assert_eq!(outcome.map(|_| ()), Err(Unfinished::TimedOut));
        assert!(started.elapsed() < Duration::from_secs(5));
        drop(release);

        let row = unfinished_config(Unfinished::TimedOut, "the step did not finish");
        assert_eq!(
            (row.check(), row.outcome(), row.reason()),
            (
                WebCheck::Config,
                Outcome::NotSampled,
                Some(reason::TIMED_OUT)
            )
        );
        assert_eq!(
            blocking_within(Duration::from_secs(5), || 7).await,
            Ok(7),
            "work that finishes in time answers"
        );
    }

    #[test]
    fn ctx_debug_shows_no_value() {
        let ctx = Ctx {
            config_path: SelectedPath::new(Selection::ConfigFlag, Path::new("/etc/trawld.toml")),
            run_as: run_as(false),
            public_origins: Err(ConfigError::EnvMissing {
                name: "PRIVATE_SECRET".to_owned(),
            }),
            cookie_settings: Err(ConfigError::EnvKey {
                name: "PRIVATE_SECRET".to_owned(),
            }),
            cookie_key: Ok(KeySource::ConfigEnv {
                name: "PRIVATE_SECRET".to_owned(),
            }),
            upstream: Err(ConfigError::EnvUtf8 {
                name: "PRIVATE_SECRET".to_owned(),
            }),
            pinned_roots: None,
        };
        let shown = format!("{ctx:?}");
        assert!(!shown.contains("PRIVATE"), "{shown}");
    }
}
