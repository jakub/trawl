// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A real trawld, booted in-process, for the CLI suites that drive the
//! `trawl` binary against a server.
//!
//! No compaction loop runs; a suite that needs ingested events in Parquet
//! and in the catalog calls [`Server::compact`].
//!
//! Every binary that declares this module is in the ADR-0021 `postgres`
//! nextest group.

#![allow(dead_code, reason = "each test binary uses a subset of these items")]
#![allow(
    clippy::too_many_lines,
    reason = "ADR-0071 exempts test code from clippy::too_many_lines"
)]

pub mod mcp;
pub mod tui;

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use fleet_auth::{KeyStore, PrincipalKind, RolePermission};
use sqlx::{Connection as _, Executor as _, PgPool, postgres::PgConnection};
use trawl_server::config::{
    AuthConfig, Config, DataConfig, IngestConfig, RateLimitConfig, RetentionConfig,
    SchedulerConfig, ServerConfig, StorageConfig, SyslogConfig, WebConfig,
};
use trawl_server::results::ResultsClock;
use trawl_server::state::AppState;

/// Prefixes trawl-server's fixture sweeper collects (`tests/common`).
const APP_DB_PREFIX: &str = "trawl_app_test";
const FLEET_DB_PREFIX: &str = "trawl_fleet_test";

/// Pool sizes, the same as trawl-server's full-server fixture: seven
/// connections a server, inside the postgres group's per-test budget.
const FLEET_POOL_MAX: u32 = 3;
const APP_POOL_MAX: u32 = 3;

pub const DEFAULT_BODY_LIMIT: usize = 128 * 1024;

/// The permissions of the agent key: the recipe `trawl mcp` documents.
pub const AGENT_PERMISSIONS: [&str; 3] = ["query", "schema_read", "validate"];

#[derive(Debug, Clone)]
pub struct Options {
    pub ingest_enabled: bool,
    pub body_limit: usize,
    pub link_origin: Option<String>,
    /// `[ingest] envs`, the env allowlist; empty keeps the default.
    pub envs: Vec<String>,
    /// The clock every captured-result decision reads: bounds, deadlines
    /// and expiry. A test that holds a clone of a fixed clock moves it.
    pub results_clock: ResultsClock,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            ingest_enabled: true,
            body_limit: DEFAULT_BODY_LIMIT,
            link_origin: None,
            envs: Vec::new(),
            results_clock: ResultsClock::System,
        }
    }
}

pub struct Server {
    pub url: String,
    pub admin_token: String,
    pub ingest_token: String,
    pub agent_token: String,
    pub cert_path: PathBuf,
    pub state: AppState,
    pub wal: PathBuf,
    pub data: PathBuf,
    keys: KeyStore,
    db_urls: [String; 2],
    options: Options,
    shutdown: trawl_server::shutdown::ShutdownTx,
    pools: Vec<PgPool>,
    serve_task: tokio::task::JoinHandle<()>,
    background: Vec<tokio::task::JoinHandle<()>>,
    dir: tempfile::TempDir,
}

impl Server {
    pub async fn start(ingest_enabled: bool) -> Self {
        Self::start_with(Options {
            ingest_enabled,
            ..Options::default()
        })
        .await
    }

    pub async fn start_with_body_limit(ingest_enabled: bool, body_limit: usize) -> Self {
        Self::start_with(Options {
            ingest_enabled,
            body_limit,
            ..Options::default()
        })
        .await
    }

    pub async fn start_with(options: Options) -> Self {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let dir = tempfile::tempdir().expect("tempdir");

        let fleet_db_url = create_database(FLEET_DB_PREFIX).await;
        let app_db_url = create_database(APP_DB_PREFIX).await;
        let fleet = fixture_pool(&fleet_db_url, FLEET_POOL_MAX).await;
        fleet_auth::MIGRATOR
            .run(&fleet)
            .await
            .expect("migrate the fleet database");
        let store = KeyStore::from_pool(fleet.clone());
        let admin_token = mint_key(&store, "trawl-admin", &["server_manage", "query"]).await;
        let ingest_token = mint_key(&store, "trawl-ingest", &["ingest"]).await;
        let agent_token = mint_key(&store, "trawl-agent", &AGENT_PERMISSIONS).await;

        Box::pin(Self::boot(
            options,
            dir,
            [fleet_db_url, app_db_url],
            fleet,
            [admin_token, ingest_token, agent_token],
        ))
        .await
    }

    /// Drain the old listener and boot fresh application state against the
    /// same installation. Callers reconnect to the new port and certificate.
    pub async fn restart(self) -> Self {
        self.shutdown.send(true).unwrap();
        self.serve_task.await.unwrap();
        for job in self.background {
            job.abort();
            let _ = job.await;
        }
        drop(self.state);
        self.pools[1].close().await;
        Box::pin(Self::boot(
            self.options,
            self.dir,
            self.db_urls,
            self.pools[0].clone(),
            [self.admin_token, self.ingest_token, self.agent_token],
        ))
        .await
    }

    async fn boot(
        options: Options,
        dir: tempfile::TempDir,
        [fleet_db_url, app_db_url]: [String; 2],
        fleet: PgPool,
        [admin_token, ingest_token, agent_token]: [String; 3],
    ) -> Self {
        let store = KeyStore::from_pool(fleet.clone());
        let rcgen::CertifiedKey { cert, signing_key } = rcgen::generate_simple_self_signed(vec![
            "localhost".to_owned(),
            "127.0.0.1".to_owned(),
        ])
        .expect("self-signed pair");
        let cert_path = dir.path().join("cert.pem");
        let key_path = dir.path().join("key.pem");
        std::fs::write(&cert_path, cert.pem()).expect("write cert");
        std::fs::write(&key_path, signing_key.serialize_pem()).expect("write key");

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind an ephemeral port");
        let addr = listener.local_addr().expect("local addr").to_string();
        let data = dir.path().join("data");
        let wal = dir.path().join("wal");
        std::fs::create_dir_all(&data).expect("data dir");
        std::fs::create_dir_all(&wal).expect("wal dir");

        let config = Config {
            server: ServerConfig {
                http_addr: addr.clone(),
                // trawl-server's hang guard (`test_timing::HANG_GUARD`):
                // the deadline is real time and covers a kept result's
                // fsync, which a loaded disk can stall for seconds, so a
                // shorter bound fails a correct build with a 504.
                timeout_secs: 120,
                max_concurrent_queries: 2,
                max_result_rows: 10_000,
                max_export_rows: 10_000,
                max_request_body_bytes: options.body_limit,
                max_concurrent_requests: 256,
                shutdown_drain_secs: 5,
                log_file: None,
                tls_cert_path: Some(cert_path.clone()),
                tls_key_path: Some(key_path),
                tls_reload_interval_secs: 0,
                cors_allowed_origins: vec![],
                schema_cache_ttl_secs: 60,
                max_query_history: 1000,
                max_sse_connections: 32,
                query_log: None,
                query_log_max_bytes: trawl_server::config::DEFAULT_QUERY_LOG_MAX_BYTES,
                rate_limit: RateLimitConfig::default(),
                monitor_refresh_ms: 1000,
                query_scratch_dir: None,
                results_dir: None,
                link_origin: options.link_origin.clone(),
                query_spill_max_bytes: trawl_server::config::DEFAULT_QUERY_SPILL_MAX_BYTES,
                query_memory_limit: trawl_server::config::DEFAULT_QUERY_MEMORY_LIMIT,
                query_threads: trawl_server::config::DEFAULT_QUERY_THREADS,
            },
            data: DataConfig {
                path: data.to_str().expect("utf-8 data path").to_owned(),
            },
            auth: AuthConfig {
                database_url: Some(fleet_db_url.clone()),
                audit_interval_secs: 0,
            },
            ingest: IngestConfig {
                enabled: options.ingest_enabled,
                wal_dir: Some(wal.clone()),
                envs: options.envs.clone(),
                ..IngestConfig::default()
            },
            retention: RetentionConfig::default(),
            scheduler: SchedulerConfig::default(),
            syslog: SyslogConfig::default(),
            web: WebConfig::default(),
            storage: StorageConfig {
                database_url: Some(app_db_url.clone()),
            },
            capture: trawl_config::CaptureConfig::default(),
            investigation: trawl_config::InvestigationConfig::default(),
        };

        let app = fixture_pool(&app_db_url, APP_POOL_MAX).await;
        let auth = trawl_server::state::AuthState::from_key_store(store.clone());
        // On restart the aborted advisory-lock task may still be closing
        // its dedicated PostgreSQL connection.
        let started = Instant::now();
        let storage = loop {
            match trawl_server::store::StorageState::from_pool(app.clone()).await {
                Err(trawl_server::store::StoreError::LockHeld)
                    if started.elapsed() < Duration::from_secs(10) =>
                {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                result => break result.expect("boot the app-state database"),
            }
        };
        let derivation = Arc::new(
            trawl_server::ingest::producer::Derivation::resolve(&config.ingest)
                .expect("the default derivation lists resolve"),
        );
        let scratch = trawl_server::state::open_query_scratch(&config).expect("lock the scratch");
        let results_root =
            trawl_server::state::open_results_root(&config).expect("hold the results root");
        let (state, http_config) = AppState::from_parts(
            &config,
            metrics_handle(),
            derivation,
            auth,
            storage,
            scratch,
            results_root,
            options.results_clock.clone(),
        )
        .await
        .expect("build the app state");
        trawl_server::boot::prepare_corpus(&state, &config)
            .await
            .expect("prepare the corpus");

        let server_config = config.server.clone();
        let state_dir = config.state_dir();
        let (shutdown, rx) = trawl_server::shutdown::shutdown_channel();
        let serve_task = tokio::spawn({
            let state = state.clone();
            async move {
                trawl_server::transport::http::serve_with_listener(
                    listener,
                    state,
                    &http_config,
                    &server_config,
                    &state_dir,
                    Some(rx),
                )
                .await
                .expect("serve");
            }
        });

        let server = Self {
            url: format!("https://{addr}"),
            admin_token,
            ingest_token,
            agent_token,
            cert_path,
            state,
            wal,
            data,
            keys: store,
            db_urls: [fleet_db_url, app_db_url],
            options,
            shutdown,
            pools: vec![fleet, app],
            serve_task,
            background: Vec::new(),
            dir,
        };
        server.wait_for_ready().await;
        server
    }

    pub async fn mint(&self, role: &str, permissions: &[&str]) -> String {
        mint_key(&self.keys, role, permissions).await
    }

    pub async fn assign(&self, prefix: &str, role: &str) {
        self.keys
            .assign_role(prefix, role)
            .await
            .expect("assign the role");
    }

    /// Leave the listener and authentication working while application
    /// database reads fail immediately.
    pub async fn close_app_pool(&self) {
        self.pools[1].close().await;
    }

    /// Take role `role` from the key with `prefix`; its next request is
    /// authorized without it.
    pub async fn unassign(&self, prefix: &str, role: &str) {
        self.keys
            .unassign_role(prefix, role)
            .await
            .expect("unassign the role");
    }

    /// The id of every investigation, read from the app-state database
    /// itself and in id order: no route's filter or paging stands between
    /// a test and the count.
    pub async fn investigation_ids(&self) -> Vec<String> {
        sqlx::query_scalar("SELECT id FROM investigations ORDER BY id")
            .fetch_all(&self.pools[1])
            .await
            .expect("read the investigations table")
    }

    pub fn client(&self, token: &str) -> trawl_client::HttpClient {
        let pem = std::fs::read(&self.cert_path).expect("read cert");
        trawl_client::HttpClient::with_trust(
            &self.url,
            token,
            &trawl_client::TlsTrust::PinnedCa(pem),
        )
        .expect("build the client")
    }

    async fn wait_for_ready(&self) {
        let pem = std::fs::read(&self.cert_path).expect("read cert");
        let client = trawl_client::HttpClient::with_trust_timeout(
            &self.url,
            "",
            &trawl_client::TlsTrust::PinnedCa(pem),
            Duration::from_millis(500),
        )
        .expect("health client");
        let started = Instant::now();
        while client.health().await.is_err() {
            assert!(
                !self.serve_task.is_finished(),
                "the serve task exited before the server answered"
            );
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "trawld was not ready within 10s"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    pub async fn ingest(&self, events: &[serde_json::Value]) {
        let answer = self
            .client(&self.ingest_token)
            .ingest(events)
            .await
            .expect("the ingest succeeds");
        assert_eq!(answer.accepted, events.len(), "{answer:?}");
    }

    pub async fn compact(&self) {
        let state = &self.state;
        let ingest = trawl_config::IngestConfig::default();
        let catalog = trawl_server::catalog::CatalogContext {
            store: state.storage.catalog.clone(),
            cache: state.query.field_catalog.clone(),
        };
        let failures = trawl_server::ingest::compaction::compact_once(
            &self.wal,
            &self.data,
            Duration::ZERO,
            false,
            state.query.hot_buffer.as_ref(),
            ingest.compaction_chunk_size,
            &ingest.compaction_memory_limit,
            Some(&catalog),
        )
        .await
        .expect("the compaction pass runs");
        assert_eq!(failures, 0, "the compaction pass lost nothing");
    }

    /// Without the schema refresh job `/api/v1/schema/services` answers 503.
    pub async fn refresh_schema(&mut self, services: usize) {
        self.background
            .push(trawl_server::schema_refresh::spawn_schema_refresh(
                self.state.clone(),
            ));
        let started = Instant::now();
        loop {
            let filled = self
                .state
                .query
                .service_schema_cache
                .lock()
                .as_ref()
                .is_some_and(|cache| cache.services.len() >= services);
            if filled {
                return;
            }
            assert!(
                started.elapsed() < Duration::from_secs(30),
                "the schema cache did not hold {services} services within 30s"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    pub async fn stop(self) {
        self.serve_task.abort();
        for job in &self.background {
            job.abort();
        }
        for pool in &self.pools {
            pool.close().await;
        }
        let mut admin = PgConnection::connect(&admin_database_url())
            .await
            .expect("connect to the admin database");
        for url in &self.db_urls {
            let name = database_name(url);
            admin
                .execute(sqlx::AssertSqlSafe(format!(
                    r#"DROP DATABASE IF EXISTS "{name}" WITH (FORCE)"#
                )))
                .await
                .expect("drop a test database");
        }
    }

    pub fn config(&self, dir: &Path) -> PathBuf {
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            format!(
                "[server]\nurl = {:?}\nca_cert = {:?}\n",
                self.url,
                self.cert_path.to_str().expect("utf-8 cert path")
            ),
        )
        .expect("write the CLI config");
        path
    }
}

fn admin_database_url() -> String {
    std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must be set for this real-server suite \
         (e.g. postgres://fleet:fleet@localhost:5433/fleet_test); it fails rather than skips",
    )
}

async fn create_database(prefix: &str) -> String {
    use rand::Rng as _;
    let marker: String = std::env::var("NEXTEST_RUN_ID")
        .unwrap_or_else(|_| std::process::id().to_string())
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(12)
        .collect();
    let suffix: String = (0..12)
        .map(|_| char::from(b'a' + rand::thread_rng().gen_range(0..26u8)))
        .collect();
    let name = format!("{prefix}_{marker}_{}_{suffix}", std::process::id());
    let admin_url = admin_database_url();
    let mut admin = PgConnection::connect(&admin_url)
        .await
        .expect("connect to the admin database");
    admin
        .execute(sqlx::AssertSqlSafe(format!(r#"CREATE DATABASE "{name}""#)))
        .await
        .expect("CREATE DATABASE — does the role have CREATEDB?");
    swap_database(&admin_url, &name)
}

fn swap_database(url: &str, db: &str) -> String {
    let (base, query) = url
        .split_once('?')
        .map_or((url, None), |(b, q)| (b, Some(q)));
    let after_scheme = base.find("://").map_or(0, |i| i + 3);
    let authority = base[after_scheme..]
        .find('/')
        .map_or(base, |i| &base[..after_scheme + i]);
    match query {
        Some(q) => format!("{authority}/{db}?{q}"),
        None => format!("{authority}/{db}"),
    }
}

fn database_name(url: &str) -> String {
    url.rsplit('/')
        .next()
        .and_then(|last| last.split('?').next())
        .expect("a database in the url")
        .to_owned()
}

/// The one pool constructor of every binary that declares this module
/// (ADR-0021 ruling 3).
async fn fixture_pool(dsn: &str, max_connections: u32) -> PgPool {
    #[expect(
        clippy::disallowed_methods,
        reason = "fixture_pool is the one pool constructor of every binary that declares this module (ADR-0021 ruling 3)"
    )]
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(max_connections)
        .connect(dsn)
        .await
        .expect("fixture pool connect");
    pool
}

/// The process's one metrics recorder, shared by every server it boots.
fn metrics_handle() -> metrics_exporter_prometheus::PrometheusHandle {
    static HANDLE: OnceLock<metrics_exporter_prometheus::PrometheusHandle> = OnceLock::new();
    HANDLE
        .get_or_init(|| {
            metrics_exporter_prometheus::PrometheusBuilder::new()
                .install_recorder()
                .expect("install the metrics recorder")
        })
        .clone()
}

async fn mint_key(store: &KeyStore, role: &str, permissions: &[&str]) -> String {
    let permissions: Vec<RolePermission> = permissions
        .iter()
        .map(|permission| RolePermission {
            app: "trawl".into(),
            permission: (*permission).to_owned(),
        })
        .collect();
    store
        .create_role(role, None, &permissions)
        .await
        .expect("seed a role");
    store
        .create_key(
            &format!("{role}-key"),
            PrincipalKind::Service,
            &[role.to_owned()],
            None,
        )
        .await
        .expect("mint a key")
        .plaintext_token
        .to_string()
}
