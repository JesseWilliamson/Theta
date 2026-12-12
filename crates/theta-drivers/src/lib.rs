//! # theta-drivers
//!
//! Implementations of [`theta_core::Driver`] / [`theta_core::Connection`] for
//! PostgreSQL, MySQL/MariaDB and SQLite, SSH tunnelling, and a demo-data seeder.
//!
//! Everything runs on Tokio. The entry point for the application is [`connect`].

mod clickhouse;
pub mod demo;
#[cfg(feature = "duckdb")]
mod duck;
mod mssql;
mod mysql;
mod plan_ch;
#[cfg(feature = "duckdb")]
mod plan_duck;
mod plan_mssql;
mod plan_mysql;
mod plan_pg;
mod plan_text;
mod postgres;
mod sqlite;
pub mod ssh;
pub mod ssh_config;
mod util;

use async_trait::async_trait;
use theta_core::*;
use tokio::sync::Mutex;

/// Parse PostgreSQL `EXPLAIN (FORMAT JSON)` output. Public so the plan view's demo and
/// tests can load captured plans without a server.
pub fn parse_postgres_plan_json(raw: &str, analyzed: bool) -> Result<Plan> {
    plan_pg::parse_plan(raw, analyzed)
}

/// Parse MariaDB `EXPLAIN/ANALYZE FORMAT=JSON` or MySQL 8 `EXPLAIN FORMAT=JSON` output.
pub fn parse_mysql_plan_json(raw: &str, analyzed: bool) -> Result<Plan> {
    plan_mysql::parse_json_plan(raw, analyzed)
}

/// Parse SQLite `EXPLAIN QUERY PLAN` rows in the `id<TAB>parent<TAB>detail` form that
/// [`Connection::explain`] stores in `Plan::raw`. The result is an estimate-only
/// plan; SQLite has no per-node timings.
pub fn parse_sqlite_plan(raw: &str) -> Result<Plan> {
    let mut rows = Vec::new();
    for line in raw.lines().filter(|l| !l.trim().is_empty()) {
        let mut p = line.splitn(3, '\t');
        let (Some(id), Some(parent), Some(detail)) = (p.next(), p.next(), p.next()) else {
            return Err(Error::other(format!("malformed EXPLAIN QUERY PLAN row: {line:?}")));
        };
        let num = |s: &str| s.parse::<i64>().map_err(|_| Error::other(format!("bad row id in {line:?}")));
        rows.push((num(id)?, num(parent)?, detail.to_string()));
    }
    if rows.is_empty() {
        return Err(Error::other("EXPLAIN QUERY PLAN returned no rows"));
    }
    Ok(Plan {
        root: sqlite::plan_from_eqp(&rows),
        analyzed: false,
        planning_time_ms: None,
        execution_time_ms: None,
        raw: raw.to_string(),
    })
}

/// The driver for a database kind.
pub fn driver_for(kind: DatabaseKind) -> Box<dyn Driver> {
    match kind {
        DatabaseKind::Postgres
        | DatabaseKind::CockroachDb
        | DatabaseKind::Redshift
        | DatabaseKind::TimescaleDb
        | DatabaseKind::YugabyteDb => Box::new(postgres::PostgresDriver { kind }),
        DatabaseKind::MySql | DatabaseKind::TiDb => Box::new(mysql::MysqlDriver { kind }),
        DatabaseKind::Sqlite => Box::new(sqlite::SqliteDriver),
        #[cfg(feature = "duckdb")]
        DatabaseKind::DuckDb => Box::new(duck::DuckDriver),
        #[cfg(not(feature = "duckdb"))]
        DatabaseKind::DuckDb => Box::new(Unavailable { kind }),
        DatabaseKind::ClickHouse => Box::new(clickhouse::ClickHouseDriver),
        DatabaseKind::SqlServer => Box::new(mssql::SqlServerDriver),
    }
}

/// Stands in for a driver that this build left out (a cargo feature is off): connecting says so instead of
/// the kind silently vanishing from a saved connection list.
#[cfg(not(feature = "duckdb"))]
struct Unavailable {
    kind: DatabaseKind,
}

#[cfg(not(feature = "duckdb"))]
#[async_trait]
impl Driver for Unavailable {
    fn kind(&self) -> DatabaseKind {
        self.kind
    }
    async fn connect(&self, _: &ConnectionConfig) -> Result<Box<dyn Connection>> {
        Err(Error::Unsupported(format!(
            "this build of Theta was compiled without {} support (cargo feature \"duckdb\")",
            self.kind.label()
        )))
    }
}

/// Make aws-lc-rs the process-wide rustls crypto provider.
///
/// Two providers end up compiled in: our own crates ask for aws-lc-rs, and `ureq` (map tiles,
/// HTTP drivers) turns on rustls' `ring` feature. With both present rustls will not guess a
/// default, so any library that calls `ClientConfig::builder()` without naming a provider panics
/// ("Could not automatically determine the process-level CryptoProvider"). `mysql_async` is such
/// a library. Installing one provider up front settles it for every caller. Safe to call any
/// number of times from any thread.
pub fn ensure_crypto_provider() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // Err only means another provider was installed first, which is equally fine.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    });
}

/// Open an existing SQLite file or an explicit in-memory database. Unlike the generic
/// driver entry point, this doesn't silently recreate a file that was moved or deleted.
pub async fn connect_existing_sqlite(path: &str) -> Result<Box<dyn Connection>> {
    sqlite::SqliteDriver.connect_file(path, false).await
}

/// Connect, opening an SSH tunnel first when `config.ssh` is set. The returned
/// connection owns the tunnel and tears it down on close/drop.
pub async fn connect(config: &ConnectionConfig) -> Result<Box<dyn Connection>> {
    connect_with_notices(config).await.map(|(c, _)| c)
}

/// Like [`connect`], also returning things worth telling the user once (for example that an SSH
/// host key was added to known_hosts on first contact).
pub async fn connect_with_notices(config: &ConnectionConfig) -> Result<(Box<dyn Connection>, Vec<String>)> {
    ensure_crypto_provider();
    // The app turns a saved SSH configuration into `ssh` before connecting. A reference that was not
    // resolved must not quietly become a direct connection to a host that is only reachable through
    // the tunnel (or, worse, one that is reachable and should not be used without it).
    if config.ssh_profile.is_some() && config.ssh.is_none() && !config.kind.is_file_based() {
        return Err(Error::Other("the SSH configuration of this connection was not resolved".into()));
    }
    let Some(ssh_cfg) = config.ssh.as_ref().filter(|_| !config.kind.is_file_based()) else {
        return driver_for(config.kind).connect(config).await.map(|c| (c, Vec::new()));
    };
    let port = if config.port == 0 { config.kind.default_port().unwrap_or(0) } else { config.port };
    let host = if config.host.is_empty() { "localhost" } else { config.host.as_str() };
    let tunnel = ssh::Tunnel::open(ssh_cfg, host, port).await?;
    let local = tunnel.local_port();
    let notices = tunnel.notices().to_vec();
    let inner: Result<Box<dyn Connection>> = match config.kind {
        k if k.family() == Family::Postgres => {
            postgres::PgConnection::connect(config, Some(postgres::LocalEndpoint { port: local }))
                .await
                .map(|c| Box::new(c) as Box<dyn Connection>)
        }
        k if k.family() == Family::MySql => {
            mysql::MysqlConnection::connect(config, Some(mysql::LocalEndpoint { port: local }))
                .await
                .map(|c| Box::new(c) as Box<dyn Connection>)
        }
        DatabaseKind::SqlServer => {
            mssql::SqlServerConnection::connect(config, Some(mssql::LocalEndpoint { port: local }))
                .await
                .map(|c| Box::new(c) as Box<dyn Connection>)
        }
        DatabaseKind::ClickHouse => {
            clickhouse::ClickHouseConnection::connect(config, Some(clickhouse::LocalEndpoint { port: local }))
                .await
                .map(|c| Box::new(c) as Box<dyn Connection>)
        }
        _ => unreachable!("file-based databases never tunnel"),
    };
    match inner {
        Ok(inner) => Ok((Box::new(Tunneled { inner, tunnel: Mutex::new(Some(tunnel)) }), notices)),
        Err(e) => {
            tunnel.close().await;
            Err(e)
        }
    }
}

/// A connection plus the SSH tunnel that carries it.
struct Tunneled {
    inner: Box<dyn Connection>,
    tunnel: Mutex<Option<ssh::Tunnel>>,
}

#[async_trait]
impl Connection for Tunneled {
    fn kind(&self) -> DatabaseKind {
        self.inner.kind()
    }
    async fn server_info(&self) -> Result<ServerInfo> {
        self.inner.server_info().await
    }
    async fn execute(&self, sql: &str, options: &ExecOptions) -> Result<StatementOutcome> {
        self.inner.execute(sql, options).await
    }
    async fn cancel(&self) -> Result<()> {
        self.inner.cancel().await
    }
    async fn introspect(&self) -> Result<Catalog> {
        self.inner.introspect().await
    }
    async fn explain(&self, sql: &str, analyze: bool) -> Result<Plan> {
        self.inner.explain(sql, analyze).await
    }
    async fn in_transaction(&self) -> bool {
        self.inner.in_transaction().await
    }
    async fn close(&self) -> Result<()> {
        let r = self.inner.close().await;
        if let Some(t) = self.tunnel.lock().await.take() {
            t.close().await;
        }
        r
    }
}

#[cfg(test)]
mod plan_parse_tests {
    use super::*;

    #[test]
    fn sqlite_rows_text_becomes_a_tree() {
        let p = parse_sqlite_plan("3\t0\tSCAN big\n9\t0\tUSE TEMP B-TREE FOR ORDER BY\n").unwrap();
        assert!(!p.analyzed);
        assert_eq!(p.root.node_type, "QUERY PLAN");
        assert_eq!(p.root.children[0].relation.as_deref(), Some("big"));
        assert!(parse_sqlite_plan("").is_err());
        assert!(parse_sqlite_plan("x\ty\tz").is_err());
    }

    #[test]
    fn postgres_and_mysql_json_wrappers_parse() {
        let pg = include_str!("../tests/fixtures/pg_plain.json");
        assert_eq!(parse_postgres_plan_json(pg, false).unwrap().root.node_type, "Sort");
        let my = include_str!("../tests/fixtures/mariadb_analyze.json");
        assert!(parse_mysql_plan_json(my, true).unwrap().analyzed);
    }
}

#[cfg(test)]
mod crypto_provider_tests {
    /// Both rustls providers are compiled into this crate's test binary too, so without
    /// `ensure_crypto_provider` this call panics exactly as MySQL connects did.
    #[test]
    fn a_default_rustls_provider_is_installed() {
        super::ensure_crypto_provider();
        let _ = rustls::ClientConfig::builder();
        assert!(rustls::crypto::CryptoProvider::get_default().is_some());
    }
}
