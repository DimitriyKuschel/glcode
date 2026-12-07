//! Database connection configuration, SSH tunnel/SSL metadata, and automatic
//! datasource discovery from `compose.yaml` / `docker-compose.yml` and `.env`
//!.
//!
//! Security invariant: plaintext passwords are NEVER stored in or serialized by
//! [`ConnectionConfig`] or [`SshTunnelConfig`] (which live in the project's
//! `.glcode/datasources.json`); only secret reference keys are retained. A `keyring:` key
//! points into the user-private vault `~/.config/glcode/db-secrets.json` — a JSON file with
//! mode `0600`, not an OS keychain — and an `env:` key into the environment / `.env`.

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Supported built-in database engines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum DbEngineKind {
    Sqlite,
    Postgres,
    MySql,
    MariaDb,
    Redis,
}

impl DbEngineKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sqlite => "sqlite",
            Self::Postgres => "postgres",
            Self::MySql => "mysql",
            Self::MariaDb => "mariadb",
            Self::Redis => "redis",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Sqlite => "SQLite",
            Self::Postgres => "PostgreSQL",
            Self::MySql => "MySQL",
            Self::MariaDb => "MariaDB",
            Self::Redis => "Redis",
        }
    }

    pub fn default_port(self) -> Option<u16> {
        match self {
            Self::Sqlite => None,
            Self::Postgres => Some(5432),
            Self::MySql | Self::MariaDb => Some(3306),
            Self::Redis => Some(6379),
        }
    }
}

/// TLS/SSL mode for database network connections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SslMode {
    Disable,
    #[default]
    Prefer,
    Require,
    VerifyCa,
    VerifyFull,
}

impl SslMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disable => "disable",
            Self::Prefer => "prefer",
            Self::Require => "require",
            Self::VerifyCa => "verify-ca",
            Self::VerifyFull => "verify-full",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "disable" | "false" | "0" | "off" | "none" => Self::Disable,
            "prefer" | "preferred" => Self::Prefer,
            "require" | "required" | "true" | "1" | "on" => Self::Require,
            "verify-ca" | "verify_ca" => Self::VerifyCa,
            "verify-full" | "verify_full" | "verify-identity" => Self::VerifyFull,
            _ => Self::Prefer,
        }
    }
}

/// SSH bastion/jump tunnel settings for reaching private database hosts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshTunnelConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub identity_file: Option<String>,
    /// Vault/env reference for the SSH key passphrase (never plaintext).
    pub passphrase_secret_key: Option<String>,
    pub local_bind_port: Option<u16>,
}

impl SshTunnelConfig {
    pub fn new(host: impl Into<String>, username: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            port: 22,
            username: username.into(),
            identity_file: None,
            passphrase_secret_key: None,
            local_bind_port: None,
        }
    }
}

/// Serializable database connection profile.
///
/// Passwords are stored strictly as [`Self::password_secret_key`] referencing the
/// user-private vault (`keyring:<workspace-hash>/<id>`, see [`db_secret_key_for`]) or an
/// environment variable name; plaintext secrets are never stored here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionConfig {
    pub id: String,
    pub name: String,
    pub engine: DbEngineKind,
    pub host: Option<String>,
    pub port: Option<u16>,
    /// Database name (or file path / `:memory:` for SQLite, or DB index for Redis).
    pub database: Option<String>,
    pub username: Option<String>,
    /// Reference key in the secret store (e.g. `keyring:glcode/db/main` or `env:POSTGRES_PASSWORD`).
    pub password_secret_key: Option<String>,
    pub ssl_mode: SslMode,
    pub ssl_ca_cert: Option<String>,
    pub ssh_tunnel: Option<SshTunnelConfig>,
    pub read_only: bool,
    pub options: BTreeMap<String, String>,
    /// Optional origin descriptor for auto-discovered datasources (e.g. `compose.yaml:postgres`).
    pub discovered_from: Option<String>,
}

impl ConnectionConfig {
    pub fn sqlite_memory(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self::sqlite(id, name, ":memory:")
    }

    pub fn sqlite(id: impl Into<String>, name: impl Into<String>, path: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            engine: DbEngineKind::Sqlite,
            host: None,
            port: None,
            database: Some(path.into()),
            username: None,
            password_secret_key: None,
            ssl_mode: SslMode::Disable,
            ssl_ca_cert: None,
            ssh_tunnel: None,
            read_only: false,
            options: BTreeMap::new(),
            discovered_from: None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn network(
        id: impl Into<String>,
        name: impl Into<String>,
        engine: DbEngineKind,
        host: impl Into<String>,
        port: Option<u16>,
        database: Option<String>,
        username: Option<String>,
        password_secret_key: Option<String>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            engine,
            host: Some(host.into()),
            port: port.or_else(|| engine.default_port()),
            database,
            username,
            password_secret_key,
            ssl_mode: SslMode::Prefer,
            ssl_ca_cert: None,
            ssh_tunnel: None,
            read_only: false,
            options: BTreeMap::new(),
            discovered_from: None,
        }
    }

    pub fn effective_port(&self) -> Option<u16> {
        self.port.or_else(|| self.engine.default_port())
    }

    /// Returns a human-readable connection URI with credentials omitted.
    pub fn redacted_uri(&self) -> String {
        match self.engine {
            DbEngineKind::Sqlite => {
                format!(
                    "sqlite://{}",
                    self.database.as_deref().unwrap_or(":memory:")
                )
            }
            _ => {
                let host = self.host.as_deref().unwrap_or("localhost");
                let port = self
                    .effective_port()
                    .map(|p| format!(":{p}"))
                    .unwrap_or_default();
                let user = self
                    .username
                    .as_deref()
                    .map(|u| format!("{u}@"))
                    .unwrap_or_default();
                let db = self
                    .database
                    .as_deref()
                    .map(|d| format!("/{d}"))
                    .unwrap_or_default();
                format!("{}://{user}{host}{port}{db}", self.engine.as_str())
            }
        }
    }
}

/// Scans a workspace root for `docker-compose.yml`/`compose.yaml` and `.env`
/// files to auto-detect PostgreSQL, MySQL, MariaDB, Redis, and SQLite
/// datasources.
///
/// Discovered passwords are converted strictly into secret reference keys
/// (`env:<VAR>` or `compose:<service>:<VAR>`); plaintext values from `.env` or
/// compose files are never placed into the returned [`ConnectionConfig`]s.
pub fn discover_datasources_from_workspace(root: &Path) -> Vec<ConnectionConfig> {
    let mut env_vars = BTreeMap::new();
    for env_name in [".env", ".env.local", ".env.development"] {
        let path = root.join(env_name);
        if let Ok(content) = fs::read_to_string(&path) {
            parse_dotenv_into(&content, &mut env_vars);
        }
    }

    let mut discovered = Vec::new();
    let mut seen_keys = HashSet::new();

    // 1. Inspect Docker Compose files first (highest structural fidelity).
    for compose_name in [
        "compose.yaml",
        "compose.yml",
        "docker-compose.yaml",
        "docker-compose.yml",
    ] {
        let path = root.join(compose_name);
        if let Ok(content) = fs::read_to_string(&path) {
            for cfg in discover_from_compose_str(compose_name, &content, &env_vars) {
                let dedup = dedup_key(&cfg);
                if seen_keys.insert(dedup) {
                    discovered.push(cfg);
                }
            }
        }
    }

    // 2. Inspect `.env` connection URLs and standalone DB_* variables.
    for cfg in discover_from_env(&env_vars) {
        let dedup = dedup_key(&cfg);
        if seen_keys.insert(dedup) {
            discovered.push(cfg);
        }
    }

    // 3. Inspect top-level SQLite database files in the workspace root (non-recursive).
    if let Ok(entries) = fs::read_dir(root) {
        let mut sqlite_files = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() {
                if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
                    if matches!(
                        ext.to_ascii_lowercase().as_str(),
                        "sqlite" | "sqlite3" | "db"
                    ) {
                        sqlite_files.push(path);
                    }
                }
            }
        }
        sqlite_files.sort();
        for path in sqlite_files {
            if let Some(file_name) = path.file_name().and_then(|n| n.to_str()) {
                let mut cfg = ConnectionConfig::sqlite(
                    format!("sqlite-{}", sanitize_id(file_name)),
                    format!("SQLite ({file_name})"),
                    path.to_string_lossy().to_string(),
                );
                cfg.discovered_from = Some(format!("workspace:{file_name}"));
                let dedup = dedup_key(&cfg);
                if seen_keys.insert(dedup) {
                    discovered.push(cfg);
                }
            }
        }
    }

    discovered
}

fn dedup_key(cfg: &ConnectionConfig) -> String {
    format!(
        "{}|{}|{}|{}",
        cfg.engine.as_str(),
        cfg.host.as_deref().unwrap_or(""),
        cfg.effective_port().unwrap_or(0),
        cfg.database.as_deref().unwrap_or("")
    )
}

fn sanitize_id(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push('-');
        }
    }
    out.trim_matches('-').to_string()
}

/// Parses `.env` KEY=VALUE pairs (handling quotes, `export `, and comments).
pub fn parse_dotenv(content: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    parse_dotenv_into(content, &mut map);
    map
}

fn parse_dotenv_into(content: &str, out: &mut BTreeMap<String, String>) {
    out.extend(glcode_common::parse_dotenv(content));
}

/// Interpolates `${VAR}`, `${VAR:-default}`, `${VAR-default}`, and `$VAR`
/// against `.env` variables.
fn interpolate_env(raw: &str, env: &BTreeMap<String, String>) -> String {
    let re =
        Regex::new(r"\$\{([A-Za-z_][A-Za-z0-9_]*)(?::?-([^}]*))?\}|\$([A-Za-z_][A-Za-z0-9_]*)")
            .expect("valid interpolation regex");
    re.replace_all(raw, |caps: &regex::Captures<'_>| {
        if let Some(name) = caps.get(1) {
            let key = name.as_str();
            if let Some(v) = env.get(key) {
                if !v.is_empty() {
                    return v.clone();
                }
            }
            caps.get(2)
                .map(|m| m.as_str().to_string())
                .unwrap_or_default()
        } else if let Some(name) = caps.get(3) {
            env.get(name.as_str()).cloned().unwrap_or_default()
        } else {
            String::new()
        }
    })
    .into_owned()
}

/// Extracts env var reference name if value is `${VAR}` / `${VAR:-...}` / `$VAR`.
fn extract_env_var_ref(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("${").and_then(|s| s.strip_suffix('}')) {
        let var_name = rest
            .split(":-")
            .next()
            .and_then(|s| s.split('-').next())
            .unwrap_or(rest)
            .trim();
        if !var_name.is_empty() {
            return Some(var_name.to_string());
        }
    } else if let Some(rest) = trimmed.strip_prefix('$') {
        if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Some(rest.to_string());
        }
    }
    None
}

#[derive(Default)]
struct RawComposeService {
    name: String,
    image: Option<String>,
    ports: Vec<String>,
    env: BTreeMap<String, String>,
    raw_env: BTreeMap<String, String>,
    command: Option<String>,
}

fn discover_from_compose_str(
    file_name: &str,
    content: &str,
    dotenv: &BTreeMap<String, String>,
) -> Vec<ConnectionConfig> {
    let services = parse_minimal_compose_services(content);
    let mut configs = Vec::new();

    for svc in services {
        let image_raw = svc
            .image
            .as_deref()
            .map(|s| interpolate_env(s, dotenv))
            .unwrap_or_default();
        let Some(engine) = detect_engine_from_image(&image_raw) else {
            continue;
        };

        let host_port = svc
            .ports
            .iter()
            .find_map(|p| parse_compose_host_port(&interpolate_env(p, dotenv)))
            .or_else(|| engine.default_port());

        let get_env = |keys: &[&str]| -> Option<String> {
            for k in keys {
                if let Some(v) = svc.env.get(*k) {
                    let resolved = interpolate_env(v, dotenv);
                    if !resolved.is_empty() {
                        return Some(resolved);
                    }
                }
            }
            None
        };

        let secret_key_for = |keys: &[&str]| -> Option<String> {
            for k in keys {
                if let Some(raw_v) = svc.raw_env.get(*k) {
                    if let Some(var_ref) = extract_env_var_ref(raw_v) {
                        return Some(format!("env:{var_ref}"));
                    }
                    return Some(format!("compose:{}:{k}", svc.name));
                }
            }
            None
        };

        let (database, username, password_secret_key) = match engine {
            DbEngineKind::Postgres => {
                let user = get_env(&["POSTGRES_USER"]).or_else(|| Some("postgres".to_string()));
                let db = get_env(&["POSTGRES_DB"]).or_else(|| user.clone());
                let secret = secret_key_for(&["POSTGRES_PASSWORD", "PGPASSWORD"]);
                (db, user, secret)
            }
            DbEngineKind::MySql | DbEngineKind::MariaDb => {
                let db = get_env(&["MYSQL_DATABASE", "MARIADB_DATABASE"]);
                let user =
                    get_env(&["MYSQL_USER", "MARIADB_USER"]).or_else(|| Some("root".to_string()));
                let secret = secret_key_for(&[
                    "MYSQL_PASSWORD",
                    "MARIADB_PASSWORD",
                    "MYSQL_ROOT_PASSWORD",
                    "MARIADB_ROOT_PASSWORD",
                ]);
                (db, user, secret)
            }
            DbEngineKind::Redis => {
                let has_requirepass = svc
                    .command
                    .as_deref()
                    .map(|c| c.contains("requirepass"))
                    .unwrap_or(false);
                let secret = secret_key_for(&["REDIS_PASSWORD", "REDISCLI_AUTH"]).or_else(|| {
                    if has_requirepass {
                        Some(format!("compose:{}:requirepass", svc.name))
                    } else {
                        None
                    }
                });
                (Some("0".to_string()), None, secret)
            }
            DbEngineKind::Sqlite => (None, None, None),
        };

        let mut cfg = ConnectionConfig::network(
            format!("compose-{}", sanitize_id(&svc.name)),
            format!("{} ({})", svc.name, engine.display_name()),
            engine,
            "127.0.0.1",
            host_port,
            database,
            username,
            password_secret_key,
        );
        cfg.discovered_from = Some(format!("{file_name}:{}", svc.name));
        configs.push(cfg);
    }

    configs
}

fn detect_engine_from_image(image: &str) -> Option<DbEngineKind> {
    let lower = image.to_ascii_lowercase();
    let repo = lower.split(':').next().unwrap_or(&lower);
    let base = repo.rsplit('/').next().unwrap_or(repo);
    if base.contains("postgres") || base.contains("postgis") || base.contains("timescaledb") {
        Some(DbEngineKind::Postgres)
    } else if base.contains("mariadb") {
        Some(DbEngineKind::MariaDb)
    } else if base.contains("mysql") || base.contains("percona") {
        Some(DbEngineKind::MySql)
    } else if base.contains("redis") || base.contains("valkey") || base.contains("keydb") {
        Some(DbEngineKind::Redis)
    } else {
        None
    }
}

fn parse_compose_host_port(raw: &str) -> Option<u16> {
    let cleaned = raw
        .trim()
        .trim_matches('"')
        .trim_matches('\'')
        .split('/')
        .next()
        .unwrap_or("");
    let parts: Vec<&str> = cleaned.split(':').collect();
    match parts.as_slice() {
        [single] => single.trim().parse::<u16>().ok(),
        [host_port, _container] => host_port.trim().parse::<u16>().ok(),
        [_ip, host_port, _container] => host_port.trim().parse::<u16>().ok(),
        _ => None,
    }
}

fn parse_minimal_compose_services(content: &str) -> Vec<RawComposeService> {
    let mut services: Vec<RawComposeService> = Vec::new();
    let mut in_services = false;
    let mut services_indent: Option<usize> = None;
    let mut service_indent: Option<usize> = None;
    let mut current: Option<RawComposeService> = None;
    let mut section: Option<(&str, usize)> = None;

    for raw_line in content.lines() {
        let stripped_comment = strip_yaml_comment(raw_line);
        let trimmed = stripped_comment.trim();
        if trimmed.is_empty() {
            continue;
        }
        let indent = raw_line.len() - raw_line.trim_start_matches(' ').len();

        if indent == 0 {
            if let Some(svc) = current.take() {
                services.push(svc);
            }
            section = None;
            service_indent = None;
            if trimmed == "services:" {
                in_services = true;
                services_indent = Some(0);
            } else {
                in_services = false;
            }
            continue;
        }

        if !in_services {
            continue;
        }

        let base_indent = services_indent.unwrap_or(0);
        if indent <= base_indent {
            in_services = false;
            continue;
        }

        if service_indent.is_none() {
            service_indent = Some(indent);
        }

        if Some(indent) == service_indent && trimmed.ends_with(':') && !trimmed.starts_with('-') {
            if let Some(svc) = current.take() {
                services.push(svc);
            }
            section = None;
            let name = trimmed.trim_end_matches(':').trim().to_string();
            current = Some(RawComposeService {
                name,
                ..Default::default()
            });
            continue;
        }

        let Some(svc) = current.as_mut() else {
            continue;
        };

        if let Some((sec_name, sec_indent)) = section {
            if indent > sec_indent {
                match sec_name {
                    "ports" => {
                        if let Some(item) = trimmed.strip_prefix('-') {
                            let val = strip_yaml_quotes(item.trim());
                            if !val.is_empty() {
                                svc.ports.push(val);
                            }
                        } else if let Some((k, v)) = trimmed.split_once(':') {
                            if k.trim() == "published" {
                                svc.ports.push(strip_yaml_quotes(v.trim()));
                            }
                        }
                    }
                    "environment" => {
                        if let Some(item) = trimmed.strip_prefix('-') {
                            let entry = strip_yaml_quotes(item.trim());
                            if let Some((k, v)) = entry.split_once('=') {
                                let key = k.trim().to_string();
                                let val = v.trim().to_string();
                                svc.raw_env.insert(key.clone(), val.clone());
                                svc.env.insert(key, val);
                            }
                        } else if let Some((k, v)) = trimmed.split_once(':') {
                            let key = k.trim().to_string();
                            let val = strip_yaml_quotes(v.trim());
                            svc.raw_env.insert(key.clone(), val.clone());
                            svc.env.insert(key, val);
                        }
                    }
                    _ => {}
                }
                continue;
            } else {
                section = None;
            }
        }

        if let Some((key, val)) = trimmed.split_once(':') {
            let key = key.trim();
            let val = val.trim();
            match key {
                "image" => svc.image = Some(strip_yaml_quotes(val)),
                "command" => svc.command = Some(strip_yaml_quotes(val)),
                "ports" => section = Some(("ports", indent)),
                "environment" => section = Some(("environment", indent)),
                _ => {}
            }
        }
    }

    if let Some(svc) = current.take() {
        services.push(svc);
    }

    services
}

fn strip_yaml_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let bytes = line.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        match b {
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b'#' if !in_single
                && !in_double
                && (idx == 0 || bytes[idx - 1].is_ascii_whitespace()) =>
            {
                return &line[..idx];
            }
            _ => {}
        }
    }
    line
}

fn strip_yaml_quotes(s: &str) -> String {
    let s = s.trim();
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        s[1..s.len() - 1].to_string()
    } else {
        s.to_string()
    }
}

fn discover_from_env(env: &BTreeMap<String, String>) -> Vec<ConnectionConfig> {
    let mut configs = Vec::new();

    for url_key in [
        "DATABASE_URL",
        "POSTGRES_URL",
        "POSTGRESQL_URL",
        "MYSQL_URL",
        "MARIADB_URL",
        "REDIS_URL",
        "SQLITE_URL",
    ] {
        if let Some(url) = env.get(url_key) {
            if let Some(cfg) = parse_connection_url(url_key, url) {
                configs.push(cfg);
            }
        }
    }

    // Standard Laravel / Symfony / generic DB_* variables.
    if let Some(conn) = env
        .get("DB_CONNECTION")
        .or_else(|| env.get("DB_DRIVER"))
        .map(|s| s.to_ascii_lowercase())
    {
        let engine = match conn.as_str() {
            "pgsql" | "postgres" | "postgresql" => Some(DbEngineKind::Postgres),
            "mysql" => Some(DbEngineKind::MySql),
            "mariadb" => Some(DbEngineKind::MariaDb),
            "sqlite" | "sqlite3" => Some(DbEngineKind::Sqlite),
            "redis" => Some(DbEngineKind::Redis),
            _ => None,
        };
        if let Some(engine) = engine {
            let mut cfg = if engine == DbEngineKind::Sqlite {
                ConnectionConfig::sqlite(
                    "env-db-sqlite",
                    "Workspace SQLite (.env)",
                    env.get("DB_DATABASE")
                        .cloned()
                        .unwrap_or_else(|| ":memory:".to_string()),
                )
            } else {
                let host = env
                    .get("DB_HOST")
                    .cloned()
                    .unwrap_or_else(|| "127.0.0.1".to_string());
                let port = env.get("DB_PORT").and_then(|p| p.parse::<u16>().ok());
                let database = env.get("DB_DATABASE").cloned();
                let username = env
                    .get("DB_USERNAME")
                    .or_else(|| env.get("DB_USER"))
                    .cloned();
                let secret = if env.contains_key("DB_PASSWORD") {
                    Some("env:DB_PASSWORD".to_string())
                } else {
                    None
                };
                ConnectionConfig::network(
                    format!("env-db-{}", engine.as_str()),
                    format!("Workspace {} (.env)", engine.display_name()),
                    engine,
                    host,
                    port,
                    database,
                    username,
                    secret,
                )
            };
            cfg.discovered_from = Some(".env:DB_*".to_string());
            configs.push(cfg);
        }
    }

    // Standalone PGHOST / REDIS_HOST fallback.
    if env.contains_key("PGHOST") || env.contains_key("PGDATABASE") {
        let host = env
            .get("PGHOST")
            .cloned()
            .unwrap_or_else(|| "127.0.0.1".to_string());
        let port = env.get("PGPORT").and_then(|p| p.parse::<u16>().ok());
        let db = env.get("PGDATABASE").cloned();
        let user = env.get("PGUSER").cloned();
        let secret = if env.contains_key("PGPASSWORD") {
            Some("env:PGPASSWORD".to_string())
        } else {
            None
        };
        let mut cfg = ConnectionConfig::network(
            "env-pg",
            "PostgreSQL (.env PG*)",
            DbEngineKind::Postgres,
            host,
            port,
            db,
            user,
            secret,
        );
        cfg.discovered_from = Some(".env:PG*".to_string());
        configs.push(cfg);
    }

    if env.contains_key("REDIS_HOST") && !env.contains_key("REDIS_URL") {
        let host = env
            .get("REDIS_HOST")
            .cloned()
            .unwrap_or_else(|| "127.0.0.1".to_string());
        let port = env.get("REDIS_PORT").and_then(|p| p.parse::<u16>().ok());
        let db = env
            .get("REDIS_DB")
            .cloned()
            .or_else(|| Some("0".to_string()));
        let secret = if env.contains_key("REDIS_PASSWORD") {
            Some("env:REDIS_PASSWORD".to_string())
        } else {
            None
        };
        let mut cfg = ConnectionConfig::network(
            "env-redis",
            "Redis (.env)",
            DbEngineKind::Redis,
            host,
            port,
            db,
            None,
            secret,
        );
        cfg.discovered_from = Some(".env:REDIS_HOST".to_string());
        configs.push(cfg);
    }

    configs
}

/// Parses a connection URL (`postgres://`, `mysql://`, `mariadb://`, `redis://`,
/// `sqlite:`) into a [`ConnectionConfig`], stripping any inline password and
/// replacing it with `env:<env_var_name>`.
pub fn parse_connection_url(env_var_name: &str, url: &str) -> Option<ConnectionConfig> {
    let trimmed = url.trim();
    let (scheme, rest) = trimmed
        .split_once("://")
        .or_else(|| trimmed.strip_prefix("sqlite:").map(|path| ("sqlite", path)))?;

    let engine = match scheme.to_ascii_lowercase().as_str() {
        "postgres" | "postgresql" => DbEngineKind::Postgres,
        "mysql" => DbEngineKind::MySql,
        "mariadb" => DbEngineKind::MariaDb,
        "redis" | "rediss" => DbEngineKind::Redis,
        "sqlite" | "sqlite3" => DbEngineKind::Sqlite,
        _ => return None,
    };

    if engine == DbEngineKind::Sqlite {
        let path = rest.split('?').next().unwrap_or(rest);
        let mut cfg = ConnectionConfig::sqlite(
            format!("env-{}", sanitize_id(env_var_name)),
            format!("SQLite ({env_var_name})"),
            path,
        );
        cfg.discovered_from = Some(format!(".env:{env_var_name}"));
        return Some(cfg);
    }

    let (without_query, query) = rest
        .split_once('?')
        .map(|(a, b)| (a, Some(b)))
        .unwrap_or((rest, None));

    let (authority, path_part) = without_query
        .split_once('/')
        .map(|(a, b)| {
            (
                a,
                if b.is_empty() {
                    None
                } else {
                    Some(b.to_string())
                },
            )
        })
        .unwrap_or((without_query, None));

    let (userinfo, hostport) = authority
        .rsplit_once('@')
        .map(|(u, h)| (Some(u), h))
        .unwrap_or((None, authority));

    let (username, has_password) = match userinfo {
        Some(ui) => match ui.split_once(':') {
            Some((u, p)) => (
                if u.is_empty() {
                    None
                } else {
                    Some(u.to_string())
                },
                !p.is_empty(),
            ),
            None => (
                if ui.is_empty() {
                    None
                } else {
                    Some(ui.to_string())
                },
                false,
            ),
        },
        None => (None, false),
    };

    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty() => {
            (h.to_string(), p.parse::<u16>().ok())
        }
        _ => (hostport.to_string(), None),
    };

    let password_secret_key = if has_password {
        Some(format!("env:{env_var_name}"))
    } else {
        None
    };

    let mut cfg = ConnectionConfig::network(
        format!("env-{}", sanitize_id(env_var_name)),
        format!("{} ({env_var_name})", engine.display_name()),
        engine,
        if host.is_empty() {
            "127.0.0.1".to_string()
        } else {
            host
        },
        port,
        path_part,
        username,
        password_secret_key,
    );

    if scheme.eq_ignore_ascii_case("rediss") {
        cfg.ssl_mode = SslMode::Require;
    }

    if let Some(q) = query {
        for pair in q.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                if k.eq_ignore_ascii_case("sslmode") || k.eq_ignore_ascii_case("ssl-mode") {
                    cfg.ssl_mode = SslMode::parse(v);
                } else {
                    cfg.options.insert(k.to_string(), v.to_string());
                }
            }
        }
    }

    cfg.discovered_from = Some(format!(".env:{env_var_name}"));
    Some(cfg)
}

/// Parses a user-entered connection URL (`postgres://`, `mysql://`, `mariadb://`, `redis://`,
/// `sqlite://`) returning a clean secret-free [`ConnectionConfig`] plus an optional transient
/// password extracted from the URL authority (never stored on the config itself).
pub fn parse_user_connection_url(url: &str) -> Option<(ConnectionConfig, Option<String>)> {
    let trimmed = url.trim();
    let mut cfg = parse_connection_url("custom", trimmed)?;
    cfg.discovered_from = None;
    cfg.password_secret_key = None;
    let inline_password = trimmed
        .split_once("://")
        .and_then(|(_, rest)| rest.split('?').next())
        .and_then(|rest| rest.split('/').next())
        .and_then(|auth| auth.rsplit_once('@').map(|(u, _)| u))
        .and_then(|ui| ui.split_once(':').map(|(_, p)| p.to_string()))
        .filter(|p| !p.is_empty());
    Some((cfg, inline_password))
}

/// Loads user-saved database connections from `<workspace_root>/.glcode/datasources.json`.
pub fn load_saved_datasources(workspace_root: &Path) -> Vec<ConnectionConfig> {
    let path = workspace_root.join(".glcode/datasources.json");
    let Ok(raw) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<ConnectionConfig>>(&raw).unwrap_or_default()
}

/// Persists database connections to `<workspace_root>/.glcode/datasources.json`.
///
/// Security invariant: `ConnectionConfig` never holds plaintext passwords.
pub fn save_datasources(
    workspace_root: &Path,
    configs: &[ConnectionConfig],
) -> std::io::Result<()> {
    let dir = workspace_root.join(".glcode");
    fs::create_dir_all(&dir)?;
    let json = serde_json::to_string_pretty(configs)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    fs::write(dir.join("datasources.json"), json)
}

// ----------------------------------------------------------------------------------------
// User-private DB password vault (`~/.config/glcode/db-secrets.json`, mode 0600)
// ----------------------------------------------------------------------------------------

/// Returns the default user-private DB credential store path (`~/.config/glcode/db-secrets.json`).
pub fn default_db_secret_store_path() -> Option<PathBuf> {
    glcode_common::paths::config_file("db-secrets.json")
}

/// Computes a deterministic `keyring:<ws_hash>/<connection_id>` reference key scoped to
/// `(workspace_root, connection_id)` so identical connection IDs across different projects
/// do not collide in the user-private credential vault.
pub fn db_secret_key_for(workspace_root: &Path, connection_id: &str) -> String {
    let canonical =
        fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    let path_str = canonical.to_string_lossy();
    // 64-bit FNV-1a hash of the workspace path (zero extra dependencies, deterministic across runs).
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in path_str.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("keyring:{hash:016x}/{}", connection_id.trim())
}

fn normalize_keyring_entry(secret_key: &str) -> &str {
    secret_key.strip_prefix("keyring:").unwrap_or(secret_key)
}

/// Loads a saved DB password from a specific vault file path.
pub fn load_db_password_at(store_path: &Path, secret_key: &str) -> Option<String> {
    let entry_key = normalize_keyring_entry(secret_key);
    if entry_key.is_empty() {
        return None;
    }
    let raw = fs::read_to_string(store_path).ok()?;
    let map = serde_json::from_str::<BTreeMap<String, String>>(&raw).ok()?;
    map.get(entry_key).cloned().filter(|p| !p.is_empty())
}

/// Saves a DB password to a specific user-private vault file (chmod `0o600` on Unix).
pub fn save_db_password_at(
    store_path: &Path,
    secret_key: &str,
    password: &str,
) -> std::io::Result<()> {
    let entry_key = normalize_keyring_entry(secret_key);
    if entry_key.is_empty() {
        return Ok(());
    }
    let mut map = read_vault(store_path)?;
    if password.is_empty() {
        map.remove(entry_key);
    } else {
        map.insert(entry_key.to_string(), password.to_string());
    }
    write_vault(store_path, &map)
}

/// Reads the vault. A missing file is an empty vault; an unreadable or corrupt one is an
/// error, so a later write never silently replaces (and thereby deletes) every saved password.
fn read_vault(store_path: &Path) -> std::io::Result<BTreeMap<String, String>> {
    match fs::read_to_string(store_path) {
        Ok(raw) if raw.trim().is_empty() => Ok(BTreeMap::new()),
        Ok(raw) => serde_json::from_str(&raw).map_err(|e| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "{} is corrupt ({e}); not overwriting it",
                    store_path.display()
                ),
            )
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(e),
    }
}

/// Writes the vault atomically with owner-only permissions from the first byte on.
fn write_vault(store_path: &Path, map: &BTreeMap<String, String>) -> std::io::Result<()> {
    let json = serde_json::to_string_pretty(map)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    glcode_common::write_private(store_path, json.as_bytes())
}

/// Deletes a saved DB password from a specific vault file path.
pub fn delete_db_password_at(store_path: &Path, secret_key: &str) -> std::io::Result<()> {
    let entry_key = normalize_keyring_entry(secret_key);
    if entry_key.is_empty() || !store_path.exists() {
        return Ok(());
    }
    let mut map = read_vault(store_path)?;
    if map.remove(entry_key).is_some() {
        write_vault(store_path, &map)?;
    }
    Ok(())
}

/// Loads a saved DB password from the user's private GLCode vault (`~/.config/glcode/db-secrets.json`).
pub fn load_db_password(secret_key: &str) -> Option<String> {
    let path = default_db_secret_store_path()?;
    load_db_password_at(&path, secret_key)
}

/// Saves a DB password in the user's private GLCode vault (`~/.config/glcode/db-secrets.json`, `0o600`).
pub fn save_db_password(secret_key: &str, password: &str) -> std::io::Result<()> {
    let Some(path) = default_db_secret_store_path() else {
        return Ok(());
    };
    save_db_password_at(&path, secret_key, password)
}

/// Deletes a DB password from the user's private GLCode vault.
pub fn delete_db_password(secret_key: &str) -> std::io::Result<()> {
    let Some(path) = default_db_secret_store_path() else {
        return Ok(());
    };
    delete_db_password_at(&path, secret_key)
}
