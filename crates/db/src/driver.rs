//! Database drivers: live embedded SQLite driver via `rusqlite`, safe CLI-backed
//! adapters for PostgreSQL (`psql`), MySQL/MariaDB (`mysql`), and Redis
//! (`redis-cli`), plus the unified [`DatabaseManager`].

use crate::connection::{
    discover_datasources_from_workspace, load_db_password, load_db_password_at, parse_dotenv,
    ConnectionConfig, DbEngineKind, SslMode,
};
use crate::editor::{
    decode_hex, is_binary_type, is_mysql_bit_type, CellValue, QueryResult, SingleRow,
    TableEditSession, MYSQL_ROW_CHECK_ERROR,
};
use crate::error::{DbError, DbResult};
use crate::schema::{
    quote_ident_for, ColumnSchema, ForeignKey, IndexSchema, SchemaTree, TableSchema, ViewSchema,
};
use crate::sql::{
    complete_sql, parse_explain_rows, split_sql_statements, split_sql_statements_for, ExplainNode,
    QueryHistory, SqlCompletionItem,
};
use rusqlite::types::ValueRef;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

/// Live embedded SQLite connection powered by `rusqlite`.
pub struct SqliteConnection {
    conn: Connection,
    database_name: String,
}

impl SqliteConnection {
    pub fn open_in_memory() -> DbResult<Self> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        Ok(Self {
            conn,
            database_name: ":memory:".to_string(),
        })
    }

    pub fn open_file(path: impl AsRef<Path>) -> DbResult<Self> {
        let path_ref = path.as_ref();
        let conn = Connection::open(path_ref)?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        let name = path_ref
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("sqlite.db")
            .to_string();
        Ok(Self {
            conn,
            database_name: name,
        })
    }

    pub fn from_config(config: &ConnectionConfig) -> DbResult<Self> {
        if config.engine != DbEngineKind::Sqlite {
            return Err(DbError::UnsupportedEngine(
                config.engine.display_name().to_string(),
            ));
        }
        let conn = match config.database.as_deref() {
            None | Some("") | Some(":memory:") => Self::open_in_memory(),
            Some(path) => Self::open_file(path),
        }?;
        if config.read_only {
            // Enforced by SQLite itself: every write fails, whatever the SQL text looks like.
            conn.conn.execute_batch("PRAGMA query_only = ON;")?;
        }
        Ok(conn)
    }

    /// Executes a single SQL statement (query or DML/DDL) and returns a [`QueryResult`].
    pub fn execute_query(&self, sql: &str) -> DbResult<QueryResult> {
        let trimmed = sql.trim();
        if trimmed.is_empty() {
            return Err(DbError::InvalidSql("empty SQL statement".to_string()));
        }

        let started = Instant::now();
        let mut stmt = self.conn.prepare(trimmed)?;
        let col_count = stmt.column_count();

        if col_count > 0 {
            let columns: Vec<String> = (0..col_count)
                .map(|i| stmt.column_name(i).unwrap_or("").to_string())
                .collect();

            let mut rows_iter = stmt.query([])?;
            let mut rows = Vec::new();
            while let Some(row) = rows_iter.next()? {
                let mut cells = Vec::with_capacity(col_count);
                for idx in 0..col_count {
                    let cell = match row.get_ref(idx)? {
                        ValueRef::Null => CellValue::Null,
                        ValueRef::Integer(v) => CellValue::Int(v),
                        ValueRef::Real(v) => CellValue::Float(v),
                        ValueRef::Text(bytes) => {
                            CellValue::Text(String::from_utf8_lossy(bytes).into_owned())
                        }
                        ValueRef::Blob(bytes) => CellValue::Blob(bytes.to_vec()),
                    };
                    cells.push(cell);
                }
                rows.push(cells);
            }

            Ok(QueryResult {
                columns,
                rows,
                affected_rows: 0,
                elapsed_ms: started.elapsed().as_millis() as u64,
                sql: trimmed.to_string(),
            })
        } else {
            let affected = stmt.execute([])? as u64;
            Ok(QueryResult {
                columns: Vec::new(),
                rows: Vec::new(),
                affected_rows: affected,
                elapsed_ms: started.elapsed().as_millis() as u64,
                sql: trimmed.to_string(),
            })
        }
    }

    /// Splits and executes a multi-statement SQL script, collecting all results.
    ///
    /// If a statement fails while the script has an explicit transaction open (`BEGIN; ...`),
    /// that transaction is rolled back so the persistent connection is not left inside it.
    pub fn execute_script(&self, script: &str) -> DbResult<Vec<QueryResult>> {
        let spans = split_sql_statements(script);
        let mut results = Vec::with_capacity(spans.len());
        for span in spans {
            match self.execute_query(&span.sql) {
                Ok(r) => results.push(r),
                Err(e) => {
                    if !self.conn.is_autocommit() {
                        let _ = self.conn.execute_batch("ROLLBACK");
                    }
                    return Err(e);
                }
            }
        }
        Ok(results)
    }

    /// Introspects tables, columns, primary keys, foreign keys, indexes, and
    /// views from `sqlite_master` and SQLite `PRAGMA`s.
    pub fn introspect_schema(&self) -> DbResult<SchemaTree> {
        let mut tables = Vec::new();
        let mut views = Vec::new();

        let mut stmt = self.conn.prepare(
            "SELECT type, name, sql FROM sqlite_master \
             WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite_%' \
             ORDER BY type, name",
        )?;
        let objects: Vec<(String, String, Option<String>)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<Result<Vec<_>, _>>()?;

        for (obj_type, name, ddl) in objects {
            if obj_type == "table" {
                let table = self.introspect_table(&name, ddl)?;
                tables.push(table);
            } else if obj_type == "view" {
                let columns = self.introspect_columns(&name, ddl.as_deref())?;
                views.push(ViewSchema {
                    schema: "main".to_string(),
                    name,
                    definition: ddl.unwrap_or_default(),
                    columns,
                });
            }
        }

        Ok(SchemaTree {
            database: self.database_name.clone(),
            schemas: vec!["main".to_string()],
            tables,
            views,
        })
    }

    fn introspect_table(&self, name: &str, ddl: Option<String>) -> DbResult<TableSchema> {
        let (columns, primary_key) = self.introspect_columns_and_pk(name, ddl.as_deref())?;
        let foreign_keys = self.introspect_foreign_keys(name)?;
        let indexes = self.introspect_indexes(name)?;
        Ok(TableSchema {
            schema: "main".to_string(),
            name: name.to_string(),
            columns,
            primary_key,
            foreign_keys,
            indexes,
            ddl,
        })
    }

    fn introspect_columns(&self, name: &str, ddl: Option<&str>) -> DbResult<Vec<ColumnSchema>> {
        let (cols, _) = self.introspect_columns_and_pk(name, ddl)?;
        Ok(cols)
    }

    fn introspect_columns_and_pk(
        &self,
        table_name: &str,
        ddl: Option<&str>,
    ) -> DbResult<(Vec<ColumnSchema>, Vec<String>)> {
        let quoted = table_name.replace('\'', "''");
        let pragma = format!("PRAGMA table_info('{quoted}')");
        let mut stmt = self.conn.prepare(&pragma)?;
        let has_autoincrement = ddl
            .map(|d| d.to_ascii_uppercase().contains("AUTOINCREMENT"))
            .unwrap_or(false);

        let mut cols = Vec::new();
        let mut pk_ordered: Vec<(i64, String)> = Vec::new();

        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let name: String = row.get(1)?;
            let data_type: String = row.get(2)?;
            let notnull: i64 = row.get(3)?;
            let dflt: Option<String> = row.get(4)?;
            let pk_pos: i64 = row.get(5)?;

            let is_pk = pk_pos > 0;
            if is_pk {
                pk_ordered.push((pk_pos, name.clone()));
            }

            cols.push(ColumnSchema {
                name,
                data_type,
                nullable: notnull == 0 && !is_pk,
                default_value: dflt,
                is_primary_key: is_pk,
                is_auto_increment: is_pk && has_autoincrement,
                comment: None,
            });
        }

        pk_ordered.sort_by_key(|(pos, _)| *pos);
        let pk_names = pk_ordered.into_iter().map(|(_, n)| n).collect();
        Ok((cols, pk_names))
    }

    fn introspect_foreign_keys(&self, table_name: &str) -> DbResult<Vec<ForeignKey>> {
        let quoted = table_name.replace('\'', "''");
        let pragma = format!("PRAGMA foreign_key_list('{quoted}')");
        let mut stmt = self.conn.prepare(&pragma)?;

        #[allow(clippy::type_complexity)]
        let mut grouped: BTreeMap<i64, Vec<(i64, String, String, String, String, String)>> =
            BTreeMap::new();
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let seq: i64 = row.get(1)?;
            let ref_table: String = row.get(2)?;
            let from_col: String = row.get(3)?;
            let to_col: Option<String> = row.get(4)?;
            let on_update: String = row.get(5)?;
            let on_delete: String = row.get(6)?;
            grouped.entry(id).or_default().push((
                seq,
                ref_table,
                from_col,
                to_col.unwrap_or_default(),
                on_update,
                on_delete,
            ));
        }

        let mut fks = Vec::new();
        for (id, mut entries) in grouped {
            entries.sort_by_key(|e| e.0);
            let to_table = entries[0].1.clone();
            let on_update = entries[0].4.clone();
            let on_delete = entries[0].5.clone();
            let from_columns: Vec<String> = entries.iter().map(|e| e.2.clone()).collect();
            let to_columns: Vec<String> = entries
                .iter()
                .map(|e| {
                    if e.3.is_empty() {
                        "id".to_string()
                    } else {
                        e.3.clone()
                    }
                })
                .collect();

            fks.push(ForeignKey {
                name: Some(format!("fk_{table_name}_{id}")),
                from_table: table_name.to_string(),
                from_columns,
                to_table,
                to_columns,
                on_delete: Some(on_delete),
                on_update: Some(on_update),
            });
        }

        Ok(fks)
    }

    fn introspect_indexes(&self, table_name: &str) -> DbResult<Vec<IndexSchema>> {
        let quoted = table_name.replace('\'', "''");
        let pragma = format!("PRAGMA index_list('{quoted}')");
        let mut stmt = self.conn.prepare(&pragma)?;

        let idx_headers: Vec<(String, bool)> = stmt
            .query_map([], |row| {
                let name: String = row.get(1)?;
                let unique: i64 = row.get(2)?;
                Ok((name, unique != 0))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut indexes = Vec::new();
        for (idx_name, unique) in idx_headers {
            let idx_q = idx_name.replace('\'', "''");
            let info_pragma = format!("PRAGMA index_info('{idx_q}')");
            let mut info_stmt = self.conn.prepare(&info_pragma)?;
            let mut cols: Vec<(i64, String)> = info_stmt
                .query_map([], |row| {
                    let seqno: i64 = row.get(0)?;
                    let col: Option<String> = row.get(2)?;
                    Ok((seqno, col.unwrap_or_default()))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            cols.sort_by_key(|(s, _)| *s);
            let columns: Vec<String> = cols
                .into_iter()
                .map(|(_, c)| c)
                .filter(|c| !c.is_empty())
                .collect();

            indexes.push(IndexSchema {
                name: idx_name,
                table_name: table_name.to_string(),
                columns,
                unique,
                where_clause: None,
            });
        }

        Ok(indexes)
    }

    /// Applies all staged changes from a [`TableEditSession`] inside a single
    /// atomic SQLite transaction. Any error rolls back cleanly without mutating
    /// the session's local rows.
    pub fn apply_table_edits(&mut self, session: &mut TableEditSession) -> DbResult<u64> {
        let statements = session.build_dml_plan()?;
        if statements.is_empty() {
            return Ok(0);
        }

        // Dropping `tx` without commit rolls back every statement.
        let tx = self.conn.transaction()?;
        let mut total_affected = 0u64;
        for (i, stmt) in statements.iter().enumerate() {
            let n = tx.execute(&stmt.sql, [])? as u64;
            if stmt.single_row != SingleRow::No && n != 1 {
                return Err(DbError::EditError(format!(
                    "statement {} affected {n} rows instead of 1 (the row was changed or deleted \
                     meanwhile); nothing was saved — reload the table",
                    i + 1
                )));
            }
            total_affected += n;
        }
        tx.commit()?;

        session.commit_local();
        Ok(total_affected)
    }

    /// Executes `EXPLAIN QUERY PLAN` for `sql` and parses it into a tree of [`ExplainNode`]s.
    pub fn explain_query(&self, sql: &str) -> DbResult<Vec<ExplainNode>> {
        let trimmed = sql.trim().trim_end_matches(';');
        if trimmed.is_empty() {
            return Err(DbError::InvalidSql("empty SQL for EXPLAIN".to_string()));
        }
        let explain_sql = format!("EXPLAIN QUERY PLAN {trimmed}");
        let res = self.execute_query(&explain_sql)?;
        let string_rows: Vec<Vec<String>> = res
            .rows
            .iter()
            .map(|r| r.iter().map(CellValue::to_display_string).collect())
            .collect();
        Ok(parse_explain_rows(&string_rows))
    }
}

/// Safe external CLI command descriptor (passwords are NEVER placed in `args`;
/// instead `env_secret_keys` maps environment variables like `PGPASSWORD` to
/// secret store reference keys resolved only at process spawn time).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliCommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub env_secret_keys: BTreeMap<String, String>,
    pub env: BTreeMap<String, String>,
    pub stdin: Option<String>,
}

impl CliCommandSpec {
    /// Executes the command using an optional secret resolver callback.
    pub fn execute_with_secrets<F>(&self, resolve_secret: F) -> DbResult<String>
    where
        F: Fn(&str) -> Option<String>,
    {
        let mut cmd = Command::new(&self.program);
        cmd.args(&self.args);
        for (k, v) in &self.env {
            cmd.env(k, v);
        }
        for (env_var, secret_key) in &self.env_secret_keys {
            if let Some(secret) = resolve_secret(secret_key) {
                cmd.env(env_var, secret);
            }
        }
        let output = match &self.stdin {
            None => cmd.output()?,
            Some(input) => {
                cmd.stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
                let mut child = cmd.spawn()?;
                let mut pipe = child.stdin.take().expect("stdin is piped");
                let input = input.clone();
                // On a thread of its own: a client that answers while it reads (as `redis-cli`
                // does) fills its output pipe, and would wait for us while we wait for it.
                let writer = std::thread::spawn(move || {
                    let _ = pipe.write_all(input.as_bytes());
                });
                let output = child.wait_with_output()?;
                let _ = writer.join();
                output
            }
        };
        // A client reading its commands from stdin may report a failure on stderr only and
        // still exit 0: `redis-cli` does when it cannot connect, once per command.
        let failed_silently =
            self.stdin.is_some() && output.stdout.is_empty() && !output.stderr.is_empty();
        if !output.status.success() || failed_silently {
            let mut stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            if failed_silently {
                let mut lines: Vec<&str> = Vec::new();
                for line in stderr.lines() {
                    if !lines.contains(&line) {
                        lines.push(line);
                    }
                }
                stderr = lines.join("\n");
            }
            return Err(DbError::CommandFailed {
                program: self.program.clone(),
                stderr,
            });
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

/// Network connection detached from the [`DatabaseManager`] (see [`DatabaseManager::detach`]).
/// Every method runs the engine's CLI client synchronously; call them off the UI thread.
#[derive(Debug, Clone)]
pub struct DetachedConnection {
    cfg: ConnectionConfig,
    pg: PostgresCliAdapter,
    mysql: MySqlCliAdapter,
    redis: RedisCliAdapter,
    password: Option<String>,
}

impl DetachedConnection {
    pub fn engine(&self) -> DbEngineKind {
        self.cfg.engine
    }

    fn run(&self, mut spec: CliCommandSpec) -> DbResult<String> {
        spec.env_secret_keys.clear();
        if let Some(pw) = &self.password {
            let var = match self.cfg.engine {
                DbEngineKind::Postgres => "PGPASSWORD",
                DbEngineKind::MySql | DbEngineKind::MariaDb => "MYSQL_PWD",
                DbEngineKind::Redis => "REDISCLI_AUTH",
                DbEngineKind::Sqlite => "",
            };
            if !var.is_empty() {
                spec.env.insert(var.to_string(), pw.clone());
            }
        }
        spec.execute_with_secrets(|_| None).map_err(|e| match e {
            DbError::Io(ioe) if ioe.kind() == std::io::ErrorKind::NotFound => {
                DbError::CommandFailed {
                    program: spec.program.clone(),
                    stderr: format!(
                        "CLI client `{}` was not found in PATH. Install it to connect to this engine.",
                        spec.program
                    ),
                }
            }
            other => other,
        })
    }

    /// Loads tables and columns from `information_schema` (Redis: a key-space summary).
    pub fn introspect(&self) -> DbResult<SchemaTree> {
        let cfg = &self.cfg;
        Ok(match cfg.engine {
            DbEngineKind::Postgres => {
                let csv = self.run(self.pg.schema_introspection_command(cfg)?)?;
                let res = PostgresCliAdapter::parse_csv_output("introspect", &csv, 0);
                build_schema_tree_from_info_schema(
                    cfg.database.as_deref().unwrap_or("postgres"),
                    &res,
                    false,
                )
            }
            DbEngineKind::MySql | DbEngineKind::MariaDb => {
                let sql = "SELECT TABLE_SCHEMA, TABLE_NAME, COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, COLUMN_DEFAULT, COLUMN_KEY, EXTRA \
                           FROM information_schema.COLUMNS \
                           WHERE TABLE_SCHEMA = DATABASE() \
                           ORDER BY TABLE_NAME, ORDINAL_POSITION;";
                let xml = self.run(self.mysql.query_command(cfg, sql)?)?;
                let res = MySqlCliAdapter::parse_xml_output("introspect", &xml, 0);
                build_schema_tree_from_info_schema(
                    cfg.database.as_deref().unwrap_or("mysql"),
                    &res,
                    cfg.engine == DbEngineKind::MariaDb,
                )
            }
            DbEngineKind::Redis => {
                let raw = self.run(self.redis.scan_keys_command(cfg, "*", 200)?)?;
                let key_count = raw.lines().skip(1).filter(|l| !l.is_empty()).count();
                redis_schema_summary(cfg, key_count)
            }
            DbEngineKind::Sqlite => {
                return Err(DbError::UnsupportedEngine(
                    "SQLite is not a network engine".into(),
                ))
            }
        })
    }

    /// `EXPLAIN` for `sql`, parsed into plan nodes.
    pub fn explain(&self, sql: &str) -> DbResult<Vec<ExplainNode>> {
        let cfg = &self.cfg;
        let parsed = match cfg.engine {
            DbEngineKind::Postgres => {
                let out = self.run(self.pg.explain_command(cfg, sql)?)?;
                PostgresCliAdapter::parse_csv_output(sql, &out, 0)
            }
            DbEngineKind::MySql | DbEngineKind::MariaDb => {
                let trimmed = sql.trim().trim_end_matches(';');
                let out = self.run(
                    self.mysql
                        .query_command(cfg, &format!("EXPLAIN {trimmed};"))?,
                )?;
                MySqlCliAdapter::parse_xml_output(sql, &out, 0)
            }
            _ => return Err(DbError::UnsupportedEngine(cfg.engine.display_name().into())),
        };
        let rows: Vec<Vec<String>> = parsed
            .rows
            .iter()
            .map(|r| r.iter().map(CellValue::to_display_string).collect())
            .collect();
        Ok(parse_explain_rows(&rows))
    }

    /// Connects and asks the server for its version.
    pub fn test(&self) -> DbResult<ConnectionTestResult> {
        let cfg = &self.cfg;
        let t0 = Instant::now();
        let server_info = match cfg.engine {
            DbEngineKind::Postgres => {
                let out = self.run(self.pg.query_command(cfg, "SELECT version();")?)?;
                let parsed = PostgresCliAdapter::parse_csv_output("SELECT version();", &out, 0);
                parsed
                    .rows
                    .first()
                    .and_then(|r| r.first())
                    .map(CellValue::to_display_string)
                    .unwrap_or_else(|| "PostgreSQL".into())
                    .chars()
                    .take(72)
                    .collect()
            }
            DbEngineKind::MySql | DbEngineKind::MariaDb => {
                let out = self.run(self.mysql.query_command(cfg, "SELECT VERSION();")?)?;
                let parsed = MySqlCliAdapter::parse_xml_output("SELECT VERSION();", &out, 0);
                let ver = parsed
                    .rows
                    .first()
                    .and_then(|r| r.first())
                    .map(CellValue::to_display_string)
                    .unwrap_or_default();
                format!("{} {ver}", cfg.engine.display_name())
            }
            DbEngineKind::Redis => {
                let out = self.run(self.redis.ping_command(cfg)?)?;
                format!("Redis ({})", out.trim())
            }
            DbEngineKind::Sqlite => {
                return Err(DbError::UnsupportedEngine(
                    "SQLite is not a network engine".into(),
                ))
            }
        };
        Ok(ConnectionTestResult {
            engine: cfg.engine,
            server_info,
            elapsed_ms: t0.elapsed().as_millis() as u64,
        })
    }

    /// Submits the session's pending edits in one checked transaction and commits them
    /// locally on success. Returns the number of statements.
    pub fn apply_table_edits(&self, session: &mut TableEditSession) -> DbResult<u64> {
        if self.cfg.read_only {
            return Err(DbError::EditError(
                "Connection is Read-only; edits cannot be submitted.".into(),
            ));
        }
        session.engine = self.cfg.engine;
        let script = session.checked_script()?;
        if script.is_empty() {
            return Ok(0);
        }
        match self.cfg.engine {
            DbEngineKind::Postgres => self.run(self.pg.query_command(&self.cfg, &script)?)?,
            DbEngineKind::MySql | DbEngineKind::MariaDb => self
                .run(self.mysql.query_command(&self.cfg, &script)?)
                .map_err(mysql_row_check_error)?,
            _ => {
                return Err(DbError::UnsupportedEngine(
                    self.cfg.engine.display_name().into(),
                ))
            }
        };
        let n = session.build_dml_plan()?.len() as u64;
        session.commit_local();
        Ok(n)
    }
}

/// Explains a failed row check of a MySQL/MariaDB edit script, which the mysql client reports
/// only as "Subquery returns more than 1 row". Only the client's own error line counts: the
/// message of another error may quote cell values, which can contain anything.
fn mysql_row_check_error(err: DbError) -> DbError {
    let is_row_check = |stderr: &str| {
        stderr
            .lines()
            .find(|line| line.starts_with("ERROR "))
            .is_some_and(|line| line.starts_with(MYSQL_ROW_CHECK_ERROR))
    };
    match err {
        DbError::CommandFailed { ref stderr, .. } if is_row_check(stderr) => DbError::EditError(
            "a row was changed or deleted meanwhile, or its key matches several rows; \
                 nothing was saved — reload the table"
                .into(),
        ),
        other => other,
    }
}

fn redis_schema_summary(cfg: &ConnectionConfig, key_count: usize) -> SchemaTree {
    SchemaTree {
        database: format!("db{}", cfg.database.as_deref().unwrap_or("0")),
        schemas: vec!["keys".into()],
        tables: vec![TableSchema {
            schema: "keys".into(),
            name: format!("* ({key_count} keys)"),
            columns: vec![
                ColumnSchema {
                    name: "key".into(),
                    data_type: "STRING".into(),
                    nullable: false,
                    default_value: None,
                    is_primary_key: true,
                    is_auto_increment: false,
                    comment: None,
                },
                ColumnSchema {
                    name: "value".into(),
                    data_type: "ANY".into(),
                    nullable: true,
                    default_value: None,
                    is_primary_key: false,
                    is_auto_increment: false,
                    comment: None,
                },
            ],
            primary_key: vec!["key".into()],
            foreign_keys: vec![],
            indexes: vec![],
            ddl: None,
        }],
        views: vec![],
    }
}

/// A prepared network-engine query that can run on any thread (see
/// [`DatabaseManager::network_jobs`]).
#[derive(Debug, Clone)]
pub struct NetworkQueryJob {
    engine: DbEngineKind,
    sql: String,
    spec: CliCommandSpec,
}

impl NetworkQueryJob {
    pub fn sql(&self) -> &str {
        &self.sql
    }

    /// Runs the CLI client and parses its output.
    pub fn run(&self) -> DbResult<QueryResult> {
        let t0 = Instant::now();
        let out = self.spec.execute_with_secrets(|_| None).map_err(|e| match e {
            DbError::Io(ioe) if ioe.kind() == std::io::ErrorKind::NotFound => {
                DbError::CommandFailed {
                    program: self.spec.program.clone(),
                    stderr: format!(
                        "CLI client `{}` was not found in PATH. Install it to connect to this engine.",
                        self.spec.program
                    ),
                }
            }
            other => other,
        })?;
        let ms = t0.elapsed().as_millis() as u64;
        Ok(match self.engine {
            DbEngineKind::Postgres => PostgresCliAdapter::parse_csv_output(&self.sql, &out, ms),
            DbEngineKind::MySql | DbEngineKind::MariaDb => {
                MySqlCliAdapter::parse_xml_output(&self.sql, &out, ms)
            }
            _ => QueryResult {
                columns: vec!["#".into(), "value".into()],
                rows: out
                    .lines()
                    .enumerate()
                    .map(|(i, line)| {
                        vec![
                            CellValue::Int((i + 1) as i64),
                            CellValue::Text(line.to_string()),
                        ]
                    })
                    .collect(),
                affected_rows: 0,
                elapsed_ms: ms,
                sql: self.sql.trim().to_string(),
            },
        })
    }
}

/// Safe `psql`-backed adapter for PostgreSQL connections.
#[derive(Debug, Clone)]
pub struct PostgresCliAdapter {
    pub psql_bin: String,
}

impl Default for PostgresCliAdapter {
    fn default() -> Self {
        Self {
            psql_bin: "psql".to_string(),
        }
    }
}

impl PostgresCliAdapter {
    pub fn query_command(&self, config: &ConnectionConfig, sql: &str) -> DbResult<CliCommandSpec> {
        if config.engine != DbEngineKind::Postgres {
            return Err(DbError::UnsupportedEngine(
                config.engine.display_name().to_string(),
            ));
        }
        let mut args = vec![
            "-X".to_string(),
            // Never prompt for a password on the terminal the IDE was started from.
            "-w".to_string(),
            "-v".to_string(),
            "ON_ERROR_STOP=1".to_string(),
            "--csv".to_string(),
        ];
        if let Some(host) = &config.host {
            args.push("-h".to_string());
            args.push(host.clone());
        }
        if let Some(port) = config.effective_port() {
            args.push("-p".to_string());
            args.push(port.to_string());
        }
        if let Some(user) = &config.username {
            args.push("-U".to_string());
            args.push(user.clone());
        }
        if let Some(db) = &config.database {
            // psql treats a dbname containing `=` or a URI as a full connection string, which
            // would let a data source override host, password file, sslmode, ...
            if db.contains('=') || db.contains("://") {
                return Err(DbError::InvalidSql(format!(
                    "invalid PostgreSQL database name `{db}`"
                )));
            }
            args.push("-d".to_string());
            args.push(db.clone());
        }
        args.push("-c".to_string());
        args.push(sql.to_string());

        let mut env = BTreeMap::new();
        env.insert(
            "PGSSLMODE".to_string(),
            config.ssl_mode.as_str().to_string(),
        );
        // libpq waits forever for an unreachable host by default.
        env.insert("PGCONNECT_TIMEOUT".to_string(), "10".to_string());
        if config.read_only {
            // Server-side read-only transactions: no statement can write, however it is spelled.
            env.insert(
                "PGOPTIONS".to_string(),
                "-c default_transaction_read_only=on".to_string(),
            );
        }
        if let Some(ca) = &config.ssl_ca_cert {
            env.insert("PGSSLROOTCERT".to_string(), ca.clone());
        }

        let mut env_secret_keys = BTreeMap::new();
        if let Some(secret_key) = &config.password_secret_key {
            env_secret_keys.insert("PGPASSWORD".to_string(), secret_key.clone());
        }

        Ok(CliCommandSpec {
            program: self.psql_bin.clone(),
            args,
            env_secret_keys,
            env,
            stdin: None,
        })
    }

    pub fn explain_command(
        &self,
        config: &ConnectionConfig,
        sql: &str,
    ) -> DbResult<CliCommandSpec> {
        let trimmed = sql.trim().trim_end_matches(';');
        self.query_command(config, &format!("EXPLAIN {trimmed}"))
    }

    pub fn schema_introspection_command(
        &self,
        config: &ConnectionConfig,
    ) -> DbResult<CliCommandSpec> {
        self.query_command(
            config,
            // The last two columns follow MySQL's COLUMN_KEY and EXTRA, which the schema
            // builder reads: an identity column has no `column_default`, but its value comes
            // from the database like an AUTO_INCREMENT one.
            "SELECT table_schema, table_name, column_name, data_type, is_nullable, column_default, \
             NULL AS column_key, \
             CASE WHEN is_identity = 'YES' THEN 'auto_increment' END AS extra \
             FROM information_schema.columns \
             WHERE table_schema NOT IN ('pg_catalog', 'information_schema') \
             ORDER BY table_schema, table_name, ordinal_position",
        )
    }

    /// Parses CSV output emitted by `psql --csv` into a [`QueryResult`].
    ///
    /// Quoted fields may span lines (multi-line text values). psql writes NULL as an empty
    /// *unquoted* field and the empty string as `""`, so the two stay distinct. Every row is
    /// padded/truncated to the header width so consumers can index cells safely.
    pub fn parse_csv_output(sql: &str, csv: &str, elapsed_ms: u64) -> QueryResult {
        let mut records = parse_csv_records(csv).into_iter();
        let columns: Vec<String> = records
            .next()
            .map(|r| r.into_iter().map(|f| f.text).collect())
            .unwrap_or_default();
        let width = columns.len();
        let rows = records
            .filter(|r| !(r.len() == 1 && r[0].text.is_empty() && !r[0].quoted))
            .map(|r| {
                let mut row: Vec<CellValue> = r
                    .into_iter()
                    .map(|f| {
                        if f.text.is_empty() && !f.quoted {
                            CellValue::Null
                        } else {
                            infer_cell(f.text)
                        }
                    })
                    .collect();
                row.resize(width, CellValue::Null);
                row
            })
            .collect();

        QueryResult {
            columns,
            rows,
            affected_rows: 0,
            elapsed_ms,
            sql: sql.to_string(),
        }
    }
}

/// Safe `mysql`-backed adapter for MySQL and MariaDB connections.
#[derive(Debug, Clone)]
pub struct MySqlCliAdapter {
    pub mysql_bin: String,
}

impl Default for MySqlCliAdapter {
    fn default() -> Self {
        Self {
            mysql_bin: "mysql".to_string(),
        }
    }
}

impl MySqlCliAdapter {
    pub fn query_command(&self, config: &ConnectionConfig, sql: &str) -> DbResult<CliCommandSpec> {
        if !matches!(config.engine, DbEngineKind::MySql | DbEngineKind::MariaDb) {
            return Err(DbError::UnsupportedEngine(
                config.engine.display_name().to_string(),
            ));
        }
        // `--xml`, not `--batch`: batch TSV prints both SQL NULL and the text
        // `NULL` as `NULL`, while XML marks SQL NULL with `xsi:nil="true"`.
        let mut args = vec!["--xml".to_string(), "--connect-timeout=10".to_string()];
        if let Some(host) = &config.host {
            args.push(format!("--host={host}"));
        }
        if let Some(port) = config.effective_port() {
            args.push(format!("--port={port}"));
        }
        if let Some(user) = &config.username {
            args.push(format!("--user={user}"));
        }
        let ssl_flag = match config.ssl_mode {
            SslMode::Disable => "DISABLED",
            SslMode::Prefer => "PREFERRED",
            SslMode::Require => "REQUIRED",
            SslMode::VerifyCa => "VERIFY_CA",
            SslMode::VerifyFull => "VERIFY_IDENTITY",
        };
        args.push(format!("--ssl-mode={ssl_flag}"));
        if let Some(ca) = &config.ssl_ca_cert {
            args.push(format!("--ssl-ca={ca}"));
        }
        if let Some(db) = &config.database {
            // `--database=` binds the value: a bare positional `--plugin-dir=...` would be
            // parsed as a client option.
            args.push(format!("--database={db}"));
        }
        if config.read_only {
            args.push("--init-command=SET SESSION TRANSACTION READ ONLY".to_string());
        }
        args.push("-e".to_string());
        args.push(sql.to_string());

        let mut env_secret_keys = BTreeMap::new();
        if let Some(secret_key) = &config.password_secret_key {
            env_secret_keys.insert("MYSQL_PWD".to_string(), secret_key.clone());
        }

        Ok(CliCommandSpec {
            program: self.mysql_bin.clone(),
            args,
            env_secret_keys,
            env: BTreeMap::new(),
            stdin: None,
        })
    }

    /// The `SELECT` list that reads a table with `columns` without loss through `mysql --xml`,
    /// which prints a NUL byte in a value as a space and other bytes as they are: binary
    /// columns as hex (`HEX(c)`) and `BIT` columns as numbers (`c + 0`), both turned into
    /// their values by [`Self::decode_table_result`]. `None` when `*` reads every column as it
    /// is.
    pub fn table_select_list(columns: &[ColumnSchema]) -> Option<String> {
        let mut special = false;
        let list: Vec<String> = columns
            .iter()
            .map(|c| {
                let name = quote_ident_for(DbEngineKind::MySql, &c.name);
                if is_binary_type(&c.data_type) {
                    special = true;
                    format!("HEX({name}) AS {name}")
                } else if is_mysql_bit_type(&c.data_type) {
                    special = true;
                    format!("{name} + 0 AS {name}")
                } else {
                    name
                }
            })
            .collect();
        special.then(|| list.join(", "))
    }

    /// Turns values read with [`Self::table_select_list`] into what they stand for: the hex of
    /// binary columns into bytes, and a `BIT(64)` number above `i64::MAX`, which `infer_cell`
    /// leaves as text, into its eight bytes. Written back as `X'…'`, such a value is exact in an
    /// `INSERT` or `UPDATE` (a quoted number would be taken as its characters' bytes); in a
    /// `WHERE`, MariaDB does not match it, so without a primary key the row check refuses to
    /// change that row rather than changing another.
    pub fn decode_table_result(result: &mut QueryResult, columns: &[ColumnSchema]) {
        for column in columns {
            let binary = is_binary_type(&column.data_type);
            if !binary && !is_mysql_bit_type(&column.data_type) {
                continue;
            }
            let Some(i) = result.column_index(&column.name) else {
                continue;
            };
            for cell in result.rows.iter_mut().filter_map(|row| row.get_mut(i)) {
                let bytes = match &*cell {
                    // `infer_cell` reads hex made only of digits, such as `1234`, as a number.
                    CellValue::Text(s) if binary => decode_hex(s),
                    CellValue::Int(v) if binary => decode_hex(&v.to_string()),
                    CellValue::Text(s) => s.parse::<u64>().ok().map(|v| v.to_be_bytes().to_vec()),
                    _ => None,
                };
                if let Some(bytes) = bytes {
                    *cell = CellValue::Blob(bytes);
                }
            }
        }
    }

    /// Parses XML output emitted by `mysql --xml` into a [`QueryResult`].
    ///
    /// SQL NULL is `<field name="c" xsi:nil="true" />`, so it stays distinct
    /// from the text `NULL` (`<field name="c">NULL</field>`) and from the
    /// empty string (`<field name="c"></field>`), which `--batch` TSV cannot
    /// tell apart. Field text is taken verbatim apart from XML entity decoding,
    /// so values containing tabs or line breaks (including a raw carriage
    /// return, which the client emits as a raw byte, never as `&#13;`)
    /// survive. The client prints a NUL byte in a value as a plain space in XML output (unlike
    /// `--batch`, which escapes it as `\0`) and other bytes as they are: the table editor
    /// reads binary and `BIT` columns through [`Self::table_select_list`] for that, while NUL
    /// bytes in text values are read back as spaces.
    ///
    /// Column names come from the first row's fields: an empty result set
    /// carries no field names in this format, so it yields no columns.
    /// Rows of any further result sets (a script run in one session) are
    /// appended, padded/truncated to the first row's width so consumers can
    /// index cells safely.
    pub fn parse_xml_output(sql: &str, xml: &str, elapsed_ms: u64) -> QueryResult {
        let mut columns: Vec<String> = Vec::new();
        let mut rows: Vec<Vec<CellValue>> = Vec::new();
        // The row being read, and the field being read (name, is SQL NULL, text).
        let mut row: Option<Vec<(String, CellValue)>> = None;
        let mut field: Option<(String, bool, String)> = None;
        let mut rest = xml;
        while let Some(lt) = rest.find('<') {
            if let Some((_, _, text)) = field.as_mut() {
                text.push_str(&decode_xml_entities(&rest[..lt]));
            }
            rest = &rest[lt..];
            if let Some(cdata) = rest.strip_prefix("<![CDATA[") {
                let Some(end) = cdata.find("]]>") else { break };
                if let Some((_, _, text)) = field.as_mut() {
                    text.push_str(&cdata[..end]);
                }
                rest = &cdata[end + 3..];
                continue;
            }
            let Some(tag_len) = xml_tag_len(rest) else {
                break;
            };
            let tag = rest[1..tag_len - 1].trim();
            rest = &rest[tag_len..];
            if tag.starts_with('?') || tag.starts_with('!') {
                continue;
            }
            if let Some(name) = tag.strip_prefix('/') {
                match name.trim() {
                    "field" => {
                        if let (Some((name, nil, text)), Some(r)) = (field.take(), row.as_mut()) {
                            let cell = if nil {
                                CellValue::Null
                            } else {
                                infer_cell(text)
                            };
                            r.push((name, cell));
                        }
                    }
                    "row" => {
                        if let Some(r) = row.take() {
                            if columns.is_empty() {
                                columns = r.iter().map(|(name, _)| name.clone()).collect();
                            }
                            let mut cells: Vec<CellValue> =
                                r.into_iter().map(|(_, cell)| cell).collect();
                            cells.resize(columns.len(), CellValue::Null);
                            rows.push(cells);
                        }
                    }
                    _ => {}
                }
                continue;
            }
            let self_closing = tag.ends_with('/');
            let tag_body = tag.strip_suffix('/').unwrap_or(tag).trim_end();
            match tag_body.split_whitespace().next().unwrap_or_default() {
                "row" if !self_closing => row = Some(Vec::new()),
                "field" => {
                    let name = xml_attribute(tag_body, "name").unwrap_or_default();
                    let nil = xml_attribute(tag_body, "xsi:nil")
                        .or_else(|| xml_attribute(tag_body, "nil"))
                        .is_some_and(|v| v == "true" || v == "1");
                    if self_closing {
                        if let Some(r) = row.as_mut() {
                            let cell = if nil {
                                CellValue::Null
                            } else {
                                infer_cell(String::new())
                            };
                            r.push((name, cell));
                        }
                    } else {
                        field = Some((name, nil, String::new()));
                    }
                }
                _ => {}
            }
        }
        QueryResult {
            columns,
            rows,
            affected_rows: 0,
            elapsed_ms,
            sql: sql.to_string(),
        }
    }
}

/// Safe `redis-cli`-backed adapter for Redis connections.
#[derive(Debug, Clone)]
pub struct RedisCliAdapter {
    pub redis_cli_bin: String,
}

impl Default for RedisCliAdapter {
    fn default() -> Self {
        Self {
            redis_cli_bin: "redis-cli".to_string(),
        }
    }
}

impl RedisCliAdapter {
    pub fn command_spec(
        &self,
        config: &ConnectionConfig,
        redis_args: &[&str],
    ) -> DbResult<CliCommandSpec> {
        if config.engine != DbEngineKind::Redis {
            return Err(DbError::UnsupportedEngine(
                config.engine.display_name().to_string(),
            ));
        }
        let mut args = vec!["--raw".to_string()];
        if let Some(host) = &config.host {
            args.push("-h".to_string());
            args.push(host.clone());
        }
        if let Some(port) = config.effective_port() {
            args.push("-p".to_string());
            args.push(port.to_string());
        }
        if let Some(db) = &config.database {
            if db.chars().all(|c| c.is_ascii_digit()) && !db.is_empty() {
                args.push("-n".to_string());
                args.push(db.clone());
            }
        }
        if matches!(
            config.ssl_mode,
            SslMode::Require | SslMode::VerifyCa | SslMode::VerifyFull
        ) {
            args.push("--tls".to_string());
        }
        for arg in redis_args {
            args.push((*arg).to_string());
        }

        let mut env_secret_keys = BTreeMap::new();
        if let Some(secret_key) = &config.password_secret_key {
            env_secret_keys.insert("REDISCLI_AUTH".to_string(), secret_key.clone());
        }

        Ok(CliCommandSpec {
            program: self.redis_cli_bin.clone(),
            args,
            env_secret_keys,
            env: BTreeMap::new(),
            stdin: None,
        })
    }

    pub fn ping_command(&self, config: &ConnectionConfig) -> DbResult<CliCommandSpec> {
        self.command_spec(config, &["PING"])
    }

    pub fn scan_keys_command(
        &self,
        config: &ConnectionConfig,
        pattern: &str,
        count: usize,
    ) -> DbResult<CliCommandSpec> {
        let count_s = count.to_string();
        self.command_spec(config, &["SCAN", "0", "MATCH", pattern, "COUNT", &count_s])
    }
}

/// Builds an `ssh -N -L ...` port-forwarding command spec if the connection
/// uses an SSH tunnel.
pub fn build_ssh_tunnel_command(config: &ConnectionConfig) -> Option<CliCommandSpec> {
    let tunnel = config.ssh_tunnel.as_ref()?;
    let remote_host = config.host.as_deref().unwrap_or("127.0.0.1");
    let remote_port = config.effective_port()?;
    let local_port = tunnel.local_bind_port.unwrap_or(remote_port);

    let mut args = vec![
        "-N".to_string(),
        "-L".to_string(),
        format!("127.0.0.1:{local_port}:{remote_host}:{remote_port}"),
        "-p".to_string(),
        tunnel.port.to_string(),
    ];
    if let Some(identity) = &tunnel.identity_file {
        args.push("-i".to_string());
        args.push(identity.clone());
    }
    args.push(format!("{}@{}", tunnel.username, tunnel.host));

    Some(CliCommandSpec {
        program: "ssh".to_string(),
        args,
        env_secret_keys: BTreeMap::new(),
        env: BTreeMap::new(),
        stdin: None,
    })
}

/// Result of testing a database connection (server info + latency).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionTestResult {
    pub engine: DbEngineKind,
    pub server_info: String,
    pub elapsed_ms: u64,
}

/// Availability of an underlying database driver or CLI client tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbDriverStatus {
    pub engine: DbEngineKind,
    pub driver_name: String,
    pub available: bool,
}

/// Probes availability of embedded SQLite and CLI adapters (`psql`, `mysql`, `redis-cli`).
pub fn probe_db_drivers() -> Vec<DbDriverStatus> {
    let has_bin = |bin: &str| -> bool { glcode_common::find_executable(bin, &[]).is_some() };
    vec![
        DbDriverStatus {
            engine: DbEngineKind::Sqlite,
            driver_name: "rusqlite (embedded)".into(),
            available: true,
        },
        DbDriverStatus {
            engine: DbEngineKind::Postgres,
            driver_name: "psql".into(),
            available: has_bin("psql"),
        },
        DbDriverStatus {
            engine: DbEngineKind::MySql,
            driver_name: "mysql".into(),
            available: has_bin("mysql"),
        },
        DbDriverStatus {
            engine: DbEngineKind::MariaDb,
            driver_name: "mysql / mariadb".into(),
            available: has_bin("mysql") || has_bin("mariadb"),
        },
        DbDriverStatus {
            engine: DbEngineKind::Redis,
            driver_name: "redis-cli".into(),
            available: has_bin("redis-cli"),
        },
    ]
}

/// Unified database connection manager coordinating live SQLite sessions,
/// CLI adapters, cached schema trees, SQL completion, and query history.
pub struct DatabaseManager {
    configs: BTreeMap<String, ConnectionConfig>,
    sqlite_conns: BTreeMap<String, SqliteConnection>,
    connected_network: BTreeSet<String>,
    /// Transient in-memory session passwords keyed by connection_id (NEVER persisted to disk).
    session_passwords: BTreeMap<String, String>,
    /// Optional custom path for the user-private password vault (used in tests).
    secret_store_path: Option<PathBuf>,
    workspace_root: Option<PathBuf>,
    schema_cache: BTreeMap<String, SchemaTree>,
    history: QueryHistory,
    pg_adapter: PostgresCliAdapter,
    mysql_adapter: MySqlCliAdapter,
    redis_adapter: RedisCliAdapter,
}

impl Default for DatabaseManager {
    fn default() -> Self {
        Self::new()
    }
}

impl DatabaseManager {
    pub fn new() -> Self {
        Self {
            configs: BTreeMap::new(),
            sqlite_conns: BTreeMap::new(),
            connected_network: BTreeSet::new(),
            session_passwords: BTreeMap::new(),
            secret_store_path: None,
            workspace_root: None,
            schema_cache: BTreeMap::new(),
            history: QueryHistory::new(500),
            pg_adapter: PostgresCliAdapter::default(),
            mysql_adapter: MySqlCliAdapter::default(),
            redis_adapter: RedisCliAdapter::default(),
        }
    }

    pub fn set_workspace_root(&mut self, root: impl Into<PathBuf>) {
        self.workspace_root = Some(root.into());
    }

    pub fn set_secret_store_path(&mut self, path: impl Into<PathBuf>) {
        self.secret_store_path = Some(path.into());
    }

    pub fn add_connection(&mut self, config: ConnectionConfig) {
        let id = config.id.clone();
        // If connection properties changed, close any stale live SQLite handle so it reopens fresh.
        if self.configs.get(&id).is_some_and(|prev| prev != &config) {
            self.sqlite_conns.remove(&id);
            self.connected_network.remove(&id);
        }
        self.configs.insert(id, config);
    }

    pub fn remove_connection(&mut self, id: &str) -> Option<ConnectionConfig> {
        self.sqlite_conns.remove(id);
        self.connected_network.remove(id);
        self.session_passwords.remove(id);
        self.schema_cache.remove(id);
        self.configs.remove(id)
    }

    pub fn get_connection(&self, id: &str) -> Option<&ConnectionConfig> {
        self.configs.get(id)
    }

    pub fn list_connections(&self) -> Vec<&ConnectionConfig> {
        self.configs.values().collect()
    }

    /// Stores a transient in-memory password for `connection_id` (never serialized).
    pub fn set_session_password(&mut self, connection_id: &str, password: Option<String>) {
        match password.filter(|p| !p.is_empty()) {
            Some(p) => {
                self.session_passwords.insert(connection_id.to_string(), p);
            }
            None => {
                self.session_passwords.remove(connection_id);
            }
        }
    }

    pub fn has_session_password(&self, connection_id: &str) -> bool {
        self.session_passwords.contains_key(connection_id)
    }

    pub fn session_password(&self, connection_id: &str) -> Option<&str> {
        self.session_passwords
            .get(connection_id)
            .map(String::as_str)
    }

    /// Returns `true` if `connection_id` has a persisted password stored under its `keyring:` key.
    pub fn has_saved_password(&self, connection_id: &str) -> bool {
        let Some(key) = self
            .configs
            .get(connection_id)
            .and_then(|c| c.password_secret_key.as_deref())
            .filter(|k| k.starts_with("keyring:"))
        else {
            return false;
        };
        match &self.secret_store_path {
            Some(path) => load_db_password_at(path, key).is_some(),
            None => load_db_password(key).is_some(),
        }
    }

    pub fn is_connected(&self, connection_id: &str) -> bool {
        self.sqlite_conns.contains_key(connection_id)
            || self.connected_network.contains(connection_id)
    }

    pub fn disconnect(&mut self, connection_id: &str) {
        self.sqlite_conns.remove(connection_id);
        self.connected_network.remove(connection_id);
    }

    pub fn cached_schema(&self, connection_id: &str) -> Option<&SchemaTree> {
        self.schema_cache.get(connection_id)
    }

    /// Scans a workspace for `compose.yaml` / `.env` / `.sqlite` datasources
    /// and registers them in this manager.
    pub fn discover_workspace(&mut self, root: &Path) -> Vec<ConnectionConfig> {
        self.workspace_root = Some(root.to_path_buf());
        let found = discover_datasources_from_workspace(root);
        for cfg in &found {
            self.configs
                .entry(cfg.id.clone())
                .or_insert_with(|| cfg.clone());
        }
        found
    }

    pub(crate) fn resolve_secret(&self, connection_id: &str, key: &str) -> Option<String> {
        if let Some(p) = self.session_passwords.get(connection_id) {
            return Some(p.clone());
        }
        if key.starts_with("keyring:") {
            // Only this workspace's own vault entries: the key is derived from the workspace
            // path, so a repository's `datasources.json` could otherwise name another
            // project's entry (`keyring:<hash-of-that-path>/<id>`) and pull its password.
            if let Some(root) = &self.workspace_root {
                let own_prefix = crate::connection::db_secret_key_for(root, "");
                if !key.starts_with(&own_prefix) {
                    return None;
                }
            }
            return match &self.secret_store_path {
                Some(path) => load_db_password_at(path, key),
                None => load_db_password(key),
            };
        }
        if let Some(var) = key.strip_prefix("env:") {
            if let Ok(val) = std::env::var(var) {
                return Some(val);
            }
            if let Some(root) = &self.workspace_root {
                for env_name in [".env", ".env.local", ".env.development"] {
                    if let Ok(raw) = std::fs::read_to_string(root.join(env_name)) {
                        let map = parse_dotenv(&raw);
                        if let Some(v) = map.get(var) {
                            // If the env var is a URL (e.g. DATABASE_URL), extract its password.
                            if v.contains("://") {
                                if let Some(pw) = v
                                    .split_once("://")
                                    .and_then(|(_, r)| r.split('/').next())
                                    .and_then(|a| a.rsplit_once('@').map(|(u, _)| u))
                                    .and_then(|ui| ui.split_once(':').map(|(_, p)| p.to_string()))
                                    .filter(|p| !p.is_empty())
                                {
                                    return Some(pw);
                                }
                            } else {
                                return Some(v.clone());
                            }
                        }
                    }
                }
            }
        }
        None
    }

    fn run_cli_spec(&self, connection_id: &str, mut spec: CliCommandSpec) -> DbResult<String> {
        // Ensure session password is passed via the engine's standard env var even if no secret key was set.
        if self.session_passwords.contains_key(connection_id) && spec.env_secret_keys.is_empty() {
            if let Some(cfg) = self.configs.get(connection_id) {
                let env_var = match cfg.engine {
                    DbEngineKind::Postgres => Some("PGPASSWORD"),
                    DbEngineKind::MySql | DbEngineKind::MariaDb => Some("MYSQL_PWD"),
                    DbEngineKind::Redis => Some("REDISCLI_AUTH"),
                    DbEngineKind::Sqlite => None,
                };
                if let Some(ev) = env_var {
                    spec.env_secret_keys
                        .insert(ev.to_string(), format!("session:{connection_id}"));
                }
            }
        }
        spec.execute_with_secrets(|k| self.resolve_secret(connection_id, k))
            .map_err(|e| match e {
                DbError::Io(ioe) if ioe.kind() == std::io::ErrorKind::NotFound => {
                    DbError::CommandFailed {
                        program: spec.program.clone(),
                        stderr: format!(
                            "CLI client `{}` was not found in PATH. Install it to connect to this engine.",
                            spec.program
                        ),
                    }
                }
                other => other,
            })
    }

    /// Opens (or reuses) a live embedded SQLite connection for `connection_id`.
    pub fn connect_sqlite(&mut self, connection_id: &str) -> DbResult<()> {
        if self.sqlite_conns.contains_key(connection_id) {
            return Ok(());
        }
        let cfg = self
            .configs
            .get(connection_id)
            .ok_or_else(|| DbError::ConnectionNotFound(connection_id.to_string()))?;
        let conn = SqliteConnection::from_config(cfg)?;
        self.sqlite_conns.insert(connection_id.to_string(), conn);
        Ok(())
    }

    /// Tests connectivity to any configured engine and returns server version/info + latency.
    pub fn test_connection(&mut self, connection_id: &str) -> DbResult<ConnectionTestResult> {
        match self.detach(connection_id)? {
            None => {
                let t0 = Instant::now();
                self.connect_sqlite(connection_id)?;
                let res = self
                    .sqlite_conns
                    .get(connection_id)
                    .expect("connected")
                    .execute_query("SELECT sqlite_version()")?;
                let ver = res
                    .rows
                    .first()
                    .and_then(|r| r.first())
                    .map(CellValue::to_display_string)
                    .unwrap_or_else(|| "embedded".into());
                Ok(ConnectionTestResult {
                    engine: DbEngineKind::Sqlite,
                    server_info: format!("SQLite {ver}"),
                    elapsed_ms: t0.elapsed().as_millis() as u64,
                })
            }
            Some(det) => {
                let res = det.test()?;
                self.connected_network.insert(connection_id.to_string());
                Ok(res)
            }
        }
    }

    /// Executes a single SQL statement (or Redis command) against any supported engine.
    pub fn execute_query(&mut self, connection_id: &str, sql: &str) -> DbResult<QueryResult> {
        let cfg = self
            .configs
            .get(connection_id)
            .cloned()
            .ok_or_else(|| DbError::ConnectionNotFound(connection_id.to_string()))?;

        if cfg.read_only && is_mutating_statement(sql, cfg.engine) {
            let err = DbError::EditError(
                "Connection is marked Read-only; mutating statements are blocked.".into(),
            );
            self.history
                .record(connection_id, sql, 0, 0, false, Some(err.to_string()));
            return Err(err);
        }

        let res = match cfg.engine {
            DbEngineKind::Sqlite => {
                self.connect_sqlite(connection_id)?;
                self.sqlite_conns
                    .get(connection_id)
                    .expect("connected above")
                    .execute_query(sql)
            }
            DbEngineKind::Postgres => {
                let t0 = Instant::now();
                let spec = self.pg_adapter.query_command(&cfg, sql)?;
                self.run_cli_spec(connection_id, spec).map(|out| {
                    self.connected_network.insert(connection_id.to_string());
                    PostgresCliAdapter::parse_csv_output(sql, &out, t0.elapsed().as_millis() as u64)
                })
            }
            DbEngineKind::MySql | DbEngineKind::MariaDb => {
                let t0 = Instant::now();
                let spec = self.mysql_adapter.query_command(&cfg, sql)?;
                self.run_cli_spec(connection_id, spec).map(|out| {
                    self.connected_network.insert(connection_id.to_string());
                    MySqlCliAdapter::parse_xml_output(sql, &out, t0.elapsed().as_millis() as u64)
                })
            }
            DbEngineKind::Redis => {
                let t0 = Instant::now();
                let parts: Vec<&str> = sql.split_whitespace().collect();
                if parts.is_empty() {
                    return Err(DbError::InvalidSql("empty Redis command".into()));
                }
                let spec = self.redis_adapter.command_spec(&cfg, &parts)?;
                self.run_cli_spec(connection_id, spec).map(|out| {
                    self.connected_network.insert(connection_id.to_string());
                    let rows: Vec<Vec<CellValue>> = out
                        .lines()
                        .enumerate()
                        .map(|(i, line)| {
                            vec![
                                CellValue::Int((i + 1) as i64),
                                CellValue::Text(line.to_string()),
                            ]
                        })
                        .collect();
                    QueryResult {
                        columns: vec!["#".into(), "value".into()],
                        rows,
                        affected_rows: 0,
                        elapsed_ms: t0.elapsed().as_millis() as u64,
                        sql: sql.trim().to_string(),
                    }
                })
            }
        };

        match &res {
            Ok(qr) => {
                self.history
                    .record(connection_id, sql, qr.elapsed_ms, qr.rows.len(), true, None);
            }
            Err(err) => {
                self.history
                    .record(connection_id, sql, 0, 0, false, Some(err.to_string()));
            }
        }

        res
    }

    /// Prepares the CLI invocations for `script` on a network engine (PostgreSQL, MySQL,
    /// MariaDB, Redis) so they can run on a worker thread; `Ok(None)` for embedded SQLite,
    /// which runs inline. Secrets are resolved here, on the caller's thread; the jobs are
    /// plain data. Read-only connections are checked before anything runs.
    ///
    /// With `as_script` the script is split exactly like [`Self::execute_script`].
    pub fn network_jobs(
        &self,
        connection_id: &str,
        script: &str,
        as_script: bool,
    ) -> DbResult<Option<Vec<NetworkQueryJob>>> {
        let cfg = self
            .configs
            .get(connection_id)
            .cloned()
            .ok_or_else(|| DbError::ConnectionNotFound(connection_id.to_string()))?;
        if cfg.engine == DbEngineKind::Sqlite {
            return Ok(None);
        }
        if cfg.read_only && is_mutating_statement(script, cfg.engine) {
            return Err(DbError::EditError(
                "Connection is marked Read-only; mutating statements are blocked.".into(),
            ));
        }
        if cfg.engine == DbEngineKind::Redis {
            return self.redis_job(connection_id, &cfg, script).map(Some);
        }
        // Each run is a new CLI process, so a transaction cannot span runs: a `BEGIN` run on
        // its own ends with its session, the statements run after it are committed one by
        // one, and a `ROLLBACK` run later has nothing to undo. Refuse instead of pretending.
        let spans = split_sql_statements_for(script, cfg.engine);
        if !spans.is_empty() && spans.iter().all(|s| is_transaction_statement(&s.sql)) {
            let first = strip_leading_sql_comments(&spans[0].sql);
            return Err(DbError::LoneTransactionStatement(
                first.lines().next().unwrap_or_default().trim().to_string(),
            ));
        }
        let statements: Vec<String> = if !as_script {
            vec![script.to_string()]
        } else {
            let spans = split_sql_statements_for(script, cfg.engine);
            if spans.len() > 1 && spans.iter().any(|s| is_session_statement(&s.sql)) {
                vec![script.to_string()]
            } else {
                spans.into_iter().map(|s| s.sql).collect()
            }
        };
        let mut jobs = Vec::with_capacity(statements.len());
        for sql in statements {
            let mut spec = match cfg.engine {
                DbEngineKind::Postgres => self.pg_adapter.query_command(&cfg, &sql)?,
                DbEngineKind::MySql | DbEngineKind::MariaDb => {
                    self.mysql_adapter.query_command(&cfg, &sql)?
                }
                DbEngineKind::Redis | DbEngineKind::Sqlite => unreachable!("handled above"),
            };
            self.resolve_spec_secrets(connection_id, cfg.engine, &mut spec);
            jobs.push(NetworkQueryJob {
                engine: cfg.engine,
                sql,
                spec,
            });
        }
        Ok(Some(jobs))
    }

    /// The job for a run of a Redis console: all its commands, one per line, go to one
    /// `redis-cli` on its standard input. They share one connection, so `MULTI` … `EXEC`,
    /// `WATCH` and `SELECT` work, and `redis-cli` parses each line itself, so a line is never
    /// read as arguments of the one above. Either way (Run Statement on a selection or Execute
    /// All) the result is one job.
    fn redis_job(
        &self,
        connection_id: &str,
        cfg: &ConnectionConfig,
        script: &str,
    ) -> DbResult<Vec<NetworkQueryJob>> {
        let commands: Vec<String> = split_sql_statements_for(script, cfg.engine)
            .into_iter()
            .map(|c| c.sql)
            .collect();
        let Some(first) = commands.first() else {
            return Ok(Vec::new());
        };
        if commands.iter().all(|c| is_redis_transaction_command(c)) {
            return Err(DbError::LoneRedisTransactionCommand(first.clone()));
        }
        let sql = commands.join("\n");
        let mut spec = self.redis_adapter.command_spec(cfg, &[])?;
        spec.stdin = Some(format!("{sql}\n"));
        self.resolve_spec_secrets(connection_id, cfg.engine, &mut spec);
        Ok(vec![NetworkQueryJob {
            engine: cfg.engine,
            sql,
            spec,
        }])
    }

    fn resolve_spec_secrets(
        &self,
        connection_id: &str,
        engine: DbEngineKind,
        spec: &mut CliCommandSpec,
    ) {
        if self.session_passwords.contains_key(connection_id) && spec.env_secret_keys.is_empty() {
            let env_var = match engine {
                DbEngineKind::Postgres => Some("PGPASSWORD"),
                DbEngineKind::MySql | DbEngineKind::MariaDb => Some("MYSQL_PWD"),
                DbEngineKind::Redis => Some("REDISCLI_AUTH"),
                DbEngineKind::Sqlite => None,
            };
            if let Some(ev) = env_var {
                spec.env_secret_keys
                    .insert(ev.to_string(), format!("session:{connection_id}"));
            }
        }
        for (env_var, key) in std::mem::take(&mut spec.env_secret_keys) {
            if let Some(secret) = self.resolve_secret(connection_id, &key) {
                spec.env.insert(env_var, secret);
            }
        }
    }

    /// Records the outcome of jobs from [`Self::network_jobs`] (query history, connection
    /// state). Call on the thread that owns the manager.
    pub fn finish_network_jobs(
        &mut self,
        connection_id: &str,
        results: &[(String, DbResult<QueryResult>)],
    ) {
        for (sql, res) in results {
            match res {
                Ok(qr) => {
                    self.connected_network.insert(connection_id.to_string());
                    self.history.record(
                        connection_id,
                        sql,
                        qr.elapsed_ms,
                        qr.rows.len(),
                        true,
                        None,
                    );
                }
                Err(err) => {
                    self.history
                        .record(connection_id, sql, 0, 0, false, Some(err.to_string()));
                }
            }
        }
    }

    pub fn execute_script(
        &mut self,
        connection_id: &str,
        script: &str,
    ) -> DbResult<Vec<QueryResult>> {
        let engine = self
            .configs
            .get(connection_id)
            .map(|c| c.engine)
            .ok_or_else(|| DbError::ConnectionNotFound(connection_id.to_string()))?;
        if engine == DbEngineKind::Redis {
            let mut results = Vec::new();
            for line in script
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
            {
                results.push(self.execute_query(connection_id, line)?);
            }
            return Ok(results);
        }
        let spans = split_sql_statements_for(script, engine);
        // The PostgreSQL/MySQL adapters start one CLI process per call. Statements that rely
        // on session state — explicit transactions, `SET`, temporary tables, session
        // variables — therefore have to be sent together in a single invocation, otherwise
        // `BEGIN; UPDATE a; UPDATE b; COMMIT;` would autocommit each UPDATE separately.
        let needs_one_session = engine != DbEngineKind::Sqlite
            && spans.len() > 1
            && spans.iter().any(|s| is_session_statement(&s.sql));
        if needs_one_session {
            return Ok(vec![self.execute_query(connection_id, script)?]);
        }
        // A SQLite data source keeps one connection. When a statement fails inside a
        // transaction this script opened, roll it back: otherwise the connection stays in it,
        // later statements join it and the next `BEGIN` fails. A transaction that was open
        // before the script started is left to the user.
        let mut opened_here = false;
        let mut results = Vec::with_capacity(spans.len());
        for span in spans {
            opened_here |= engine == DbEngineKind::Sqlite && self.sqlite_autocommit(connection_id);
            match self.execute_query(connection_id, &span.sql) {
                Ok(r) => results.push(r),
                Err(e) => {
                    if opened_here && !self.sqlite_autocommit(connection_id) {
                        let _ = self.sqlite_conns[connection_id]
                            .conn
                            .execute_batch("ROLLBACK");
                    }
                    return Err(e);
                }
            }
        }
        Ok(results)
    }

    /// Whether the data source's SQLite connection is outside a transaction; also when it
    /// is not open yet.
    fn sqlite_autocommit(&self, connection_id: &str) -> bool {
        self.sqlite_conns
            .get(connection_id)
            .is_none_or(|c| c.conn.is_autocommit())
    }

    pub fn introspect_schema(&mut self, connection_id: &str) -> DbResult<SchemaTree> {
        let tree = match self.detach(connection_id)? {
            None => {
                self.connect_sqlite(connection_id)?;
                self.sqlite_conns
                    .get(connection_id)
                    .expect("connected above")
                    .introspect_schema()?
            }
            Some(det) => {
                let tree = det.introspect()?;
                self.connected_network.insert(connection_id.to_string());
                tree
            }
        };
        self.cache_schema(connection_id, tree.clone());
        Ok(tree)
    }

    /// Stores a schema loaded elsewhere (e.g. by a [`DetachedConnection`] on a worker thread).
    pub fn cache_schema(&mut self, connection_id: &str, tree: SchemaTree) {
        self.schema_cache.insert(connection_id.to_string(), tree);
    }

    /// Records that a network connection answered (status shown in the UI).
    pub fn mark_connected(&mut self, connection_id: &str) {
        self.connected_network.insert(connection_id.to_string());
    }

    /// Records table edits submitted through a [`DetachedConnection`] (on another thread) in
    /// the query history, as [`Self::apply_table_edits`] does for edits it submits itself.
    pub fn record_submitted_edits(
        &mut self,
        connection_id: &str,
        preview_sql: String,
        statements: u64,
    ) {
        self.connected_network.insert(connection_id.to_string());
        self.history.record(
            connection_id,
            preview_sql,
            0,
            statements as usize,
            true,
            None,
        );
    }

    /// A self-contained handle for a network connection (PostgreSQL, MySQL/MariaDB, Redis)
    /// that can run on any thread: configuration, CLI adapters and the resolved password are
    /// copied out, so slow or unreachable servers never block the thread owning the manager.
    /// `Ok(None)` for embedded SQLite.
    pub fn detach(&self, connection_id: &str) -> DbResult<Option<DetachedConnection>> {
        let cfg = self
            .configs
            .get(connection_id)
            .cloned()
            .ok_or_else(|| DbError::ConnectionNotFound(connection_id.to_string()))?;
        if cfg.engine == DbEngineKind::Sqlite {
            return Ok(None);
        }
        let password = self
            .session_passwords
            .get(connection_id)
            .cloned()
            .or_else(|| {
                cfg.password_secret_key
                    .as_deref()
                    .and_then(|k| self.resolve_secret(connection_id, k))
            });
        Ok(Some(DetachedConnection {
            cfg,
            pg: self.pg_adapter.clone(),
            mysql: self.mysql_adapter.clone(),
            redis: self.redis_adapter.clone(),
            password,
        }))
    }

    pub fn apply_table_edits(
        &mut self,
        connection_id: &str,
        session: &mut TableEditSession,
    ) -> DbResult<u64> {
        let cfg = self
            .configs
            .get(connection_id)
            .cloned()
            .ok_or_else(|| DbError::ConnectionNotFound(connection_id.to_string()))?;
        if cfg.read_only {
            return Err(DbError::EditError(
                "Connection is Read-only; edits cannot be submitted.".into(),
            ));
        }

        session.engine = cfg.engine;
        let preview = session.preview_sql()?;
        if preview.is_empty() {
            return Ok(0);
        }

        match cfg.engine {
            DbEngineKind::Sqlite => {
                self.connect_sqlite(connection_id)?;
                let affected = self
                    .sqlite_conns
                    .get_mut(connection_id)
                    .expect("connected above")
                    .apply_table_edits(session)?;
                self.history
                    .record(connection_id, preview, 0, affected as usize, true, None);
                Ok(affected)
            }
            DbEngineKind::Postgres | DbEngineKind::MySql | DbEngineKind::MariaDb => {
                let det = self.detach(connection_id)?.expect("network engine");
                let n = det.apply_table_edits(session)?;
                self.record_submitted_edits(connection_id, preview, n);
                Ok(n)
            }
            DbEngineKind::Redis => Err(DbError::UnsupportedEngine("Redis".into())),
        }
    }

    pub fn explain_query(&mut self, connection_id: &str, sql: &str) -> DbResult<Vec<ExplainNode>> {
        match self.detach(connection_id)? {
            None => {
                self.connect_sqlite(connection_id)?;
                self.sqlite_conns
                    .get(connection_id)
                    .expect("connected above")
                    .explain_query(sql)
            }
            Some(det) => det.explain(sql),
        }
    }

    /// Populates a SQLite datasource with a clean sample schema (users, products, orders, view)
    /// so users can immediately explore the schema tree, table editor, ER diagram, and SQL console.
    pub fn seed_sample_sqlite(&mut self, connection_id: &str) -> DbResult<SchemaTree> {
        let sample = r#"
            CREATE TABLE IF NOT EXISTS users (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                email TEXT NOT NULL UNIQUE,
                full_name TEXT NOT NULL,
                role TEXT NOT NULL DEFAULT 'member',
                active INTEGER NOT NULL DEFAULT 1
            );
            CREATE TABLE IF NOT EXISTS products (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                sku TEXT NOT NULL UNIQUE,
                title TEXT NOT NULL,
                price_cents INTEGER NOT NULL,
                in_stock INTEGER NOT NULL DEFAULT 1
            );
            CREATE TABLE IF NOT EXISTS orders (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                product_id INTEGER NOT NULL REFERENCES products(id) ON DELETE RESTRICT,
                quantity INTEGER NOT NULL DEFAULT 1,
                status TEXT NOT NULL DEFAULT 'paid'
            );
            CREATE INDEX IF NOT EXISTS idx_orders_user ON orders(user_id);
            CREATE VIEW IF NOT EXISTS active_users AS
                SELECT id, email, full_name, role FROM users WHERE active = 1;
            INSERT OR IGNORE INTO users (id, email, full_name, role, active) VALUES
                (1, 'alice@example.com', 'Alice Johnson', 'admin', 1),
                (2, 'bob@example.com', 'Bob Smith', 'member', 1),
                (3, 'carol@example.com', 'Carol White', 'member', 0);
            INSERT OR IGNORE INTO products (id, sku, title, price_cents, in_stock) VALUES
                (1, 'IDE-PRO', 'GLCode Pro License', 14900, 1),
                (2, 'DB-PACK', 'Database Toolkit Pack', 4900, 1),
                (3, 'CLOUD-SYNC', 'Team Sync Add-on', 2900, 1);
            INSERT OR IGNORE INTO orders (id, user_id, product_id, quantity, status) VALUES
                (1, 1, 1, 2, 'paid'),
                (2, 2, 2, 1, 'pending'),
                (3, 1, 3, 1, 'paid');
        "#;
        self.execute_script(connection_id, sample)?;
        self.introspect_schema(connection_id)
    }

    pub fn complete_sql(
        &self,
        connection_id: &str,
        script: &str,
        cursor_byte: usize,
    ) -> Vec<SqlCompletionItem> {
        let default_schema = SchemaTree::default();
        let schema = self
            .schema_cache
            .get(connection_id)
            .unwrap_or(&default_schema);
        complete_sql(script, cursor_byte, schema)
    }

    pub fn build_cli_query_command(
        &self,
        connection_id: &str,
        query: &str,
    ) -> DbResult<CliCommandSpec> {
        let cfg = self
            .configs
            .get(connection_id)
            .ok_or_else(|| DbError::ConnectionNotFound(connection_id.to_string()))?;
        match cfg.engine {
            DbEngineKind::Postgres => self.pg_adapter.query_command(cfg, query),
            DbEngineKind::MySql | DbEngineKind::MariaDb => {
                self.mysql_adapter.query_command(cfg, query)
            }
            DbEngineKind::Redis => {
                let parts: Vec<&str> = query.split_whitespace().collect();
                self.redis_adapter.command_spec(cfg, &parts)
            }
            DbEngineKind::Sqlite => Err(DbError::UnsupportedEngine(
                "SQLite uses embedded rusqlite driver directly".to_string(),
            )),
        }
    }

    pub fn history(&self) -> &QueryHistory {
        &self.history
    }
}

/// Client-side read-only gate (the server-side settings above are the real protection for
/// SQLite/PostgreSQL/MySQL; Redis has no read-only session mode, so this list is all it has).
///
/// Deny by default: a script is allowed only if *every* statement, after leading comments,
/// starts with a known read-only keyword. `WITH` queries are refused when they contain a
/// data-modifying CTE.
/// Whether `sql` holds a statement that is not known to be read-only. A Redis script is
/// checked line by line, as the console runs it: `GET a` above `DEL b` must not let the
/// `DEL` through.
fn is_mutating_statement(sql: &str, engine: DbEngineKind) -> bool {
    const READ_ONLY: &[&str] = &[
        "SELECT",
        "WITH",
        "SHOW",
        "EXPLAIN",
        "DESCRIBE",
        "DESC",
        "VALUES",
        "TABLE",
        "PRAGMA",
        // Redis read commands
        "GET",
        "MGET",
        "EXISTS",
        "TYPE",
        "TTL",
        "PTTL",
        "KEYS",
        "SCAN",
        "HGET",
        "HGETALL",
        "HMGET",
        "HKEYS",
        "HVALS",
        "HLEN",
        "LRANGE",
        "LLEN",
        "LINDEX",
        "SMEMBERS",
        "SCARD",
        "SISMEMBER",
        "ZRANGE",
        "ZCARD",
        "ZSCORE",
        "STRLEN",
        "INFO",
        "PING",
        "DBSIZE",
    ];
    let statements = split_sql_statements_for(sql, engine);
    if statements.is_empty() {
        return false;
    }
    statements.iter().any(|stmt| {
        let body = strip_leading_sql_comments(&stmt.sql);
        let first = body
            .split(|c: char| c.is_whitespace() || c == '(')
            .next()
            .unwrap_or("")
            .to_ascii_uppercase();
        if !READ_ONLY.contains(&first.as_str()) {
            return true;
        }
        let upper = body.to_ascii_uppercase();
        (first == "WITH" || first == "PRAGMA")
            && ["INSERT", "UPDATE", "DELETE", "MERGE", "="]
                .iter()
                .any(|kw| {
                    if *kw == "=" {
                        first == "PRAGMA" && upper.contains('=')
                    } else {
                        upper
                            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                            .any(|w| w == *kw)
                    }
                })
    })
}

fn strip_leading_sql_comments(sql: &str) -> &str {
    let mut rest = sql.trim_start();
    loop {
        if let Some(r) = rest.strip_prefix("--") {
            rest = r
                .split_once('\n')
                .map(|(_, t)| t)
                .unwrap_or("")
                .trim_start();
        } else if let Some(r) = rest.strip_prefix("/*") {
            rest = r
                .split_once("*/")
                .map(|(_, t)| t)
                .unwrap_or("")
                .trim_start();
        } else if let Some(r) = rest.strip_prefix('#') {
            rest = r
                .split_once('\n')
                .map(|(_, t)| t)
                .unwrap_or("")
                .trim_start();
        } else {
            return rest;
        }
    }
}

#[cfg(test)]
mod read_only_tests {
    use super::*;

    #[test]
    fn read_only_gate_is_deny_by_default() {
        for ok in [
            "SELECT 1",
            "  -- c\nSELECT * FROM t",
            "WITH x AS (SELECT 1) SELECT * FROM x",
            "EXPLAIN SELECT 1",
            "GET k",
        ] {
            assert!(!is_mutating_statement(ok, DbEngineKind::Postgres), "{ok}");
        }
        for bad in [
            "-- c\nDELETE FROM t",
            "/*x*/DELETE FROM t",
            "WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d",
            "SELECT 1; DROP TABLE users",
            "GRANT ALL ON t TO x",
            "CALL p()",
            "COPY t FROM '/tmp/x'",
            "PRAGMA journal_mode = DELETE",
            "HSET k f v",
            "EVAL \"return 1\" 0",
        ] {
            assert!(is_mutating_statement(bad, DbEngineKind::Postgres), "{bad}");
        }
    }

    #[test]
    fn sqlite_read_only_is_enforced_by_the_engine() {
        let mut cfg = ConnectionConfig::sqlite_memory("ro", "ro");
        cfg.read_only = true;
        let conn = SqliteConnection::from_config(&cfg).unwrap();
        assert!(conn.execute_query("CREATE TABLE t (x INTEGER)").is_err());
        assert!(conn.execute_query("SELECT 1").is_ok());
    }
}

#[cfg(test)]
mod transaction_statement_tests {
    use super::*;

    #[test]
    fn transaction_statements_are_recognised() {
        for tx in [
            "BEGIN",
            "begin work",
            "-- c\n/* d */ START TRANSACTION READ ONLY",
            "COMMIT",
            "END",
            "ABORT",
            "ROLLBACK TO SAVEPOINT a",
            "SAVEPOINT a",
            "RELEASE SAVEPOINT a",
            "SET autocommit = 0",
            "set @@autocommit=0",
            "SET SESSION autocommit = 0",
            "SET @@session.autocommit = 0",
        ] {
            assert!(is_transaction_statement(tx), "{tx}");
        }
        for other in [
            "COMMIT PREPARED 'tx1'",
            "ROLLBACK PREPARED 'tx1'",
            "SET GLOBAL autocommit = 0",
            "SET search_path = app",
            "UPDATE t SET x = 1",
            "START SLAVE",
            "DO $$ BEGIN PERFORM 1; END $$",
            "",
        ] {
            assert!(!is_transaction_statement(other), "{other}");
        }
        // Execute All sends a script with any of these to one session.
        for session in [
            "-- c\nBEGIN",
            "START\nTRANSACTION",
            "# c\nABORT",
            "/* c */ SET\nsearch_path = app",
            "CREATE TEMP TABLE x (a int)",
            "SELECT 1 INTO @a",
            "USE app",
        ] {
            assert!(is_session_statement(session), "{session}");
        }
        for other in ["UPDATE t SET x = 1", "CREATE TABLE t (a int)", "SELECT 1"] {
            assert!(!is_session_statement(other), "{other}");
        }
    }

    #[test]
    fn network_console_refuses_transaction_statements_run_on_their_own() {
        let mut mgr = DatabaseManager::new();
        for (id, engine) in [("pg", DbEngineKind::Postgres), ("my", DbEngineKind::MySql)] {
            mgr.add_connection(ConnectionConfig::network(
                id,
                id,
                engine,
                "localhost",
                None,
                Some("app".into()),
                Some("app".into()),
                None,
            ));
        }
        mgr.add_connection(ConnectionConfig::sqlite_memory("lite", "lite"));
        let job_count = |mgr: &DatabaseManager, id: &str, sql: &str, as_script: bool| {
            mgr.network_jobs(id, sql, as_script).unwrap().unwrap().len()
        };

        for id in ["pg", "my"] {
            for as_script in [false, true] {
                for sql in [
                    "BEGIN;",
                    "ROLLBACK",
                    "-- undo\nROLLBACK;",
                    "BEGIN; SAVEPOINT a;",
                    "SET autocommit = 0;",
                ] {
                    let res = mgr.network_jobs(id, sql, as_script);
                    assert!(
                        matches!(res, Err(DbError::LoneTransactionStatement(_))),
                        "{id} {sql}"
                    );
                }
                // A whole transaction goes to one session; other statements run as before.
                let whole = "BEGIN; UPDATE t SET x = 1; ROLLBACK;";
                assert_eq!(job_count(&mgr, id, whole, as_script), 1);
                assert_eq!(job_count(&mgr, id, "UPDATE t SET x = 1;", as_script), 1);
                assert_eq!(job_count(&mgr, id, "COMMIT PREPARED 'tx1';", as_script), 1);
            }
            // Comments and line breaks don't split a transaction run with Execute All (the
            // console starts with a comment line): the UPDATE would be committed on its own.
            for script in [
                "-- header\nBEGIN; UPDATE t SET x = 1; SELECT 1;",
                "START\nTRANSACTION; UPDATE t SET x = 1;\n-- undo\nROLLBACK;",
            ] {
                assert_eq!(job_count(&mgr, id, script, true), 1, "{id} {script}");
            }
        }
        // A trailing `#` comment is not a statement of its own on MySQL.
        let res = mgr.network_jobs("my", "ROLLBACK; # undo", false);
        assert!(matches!(res, Err(DbError::LoneTransactionStatement(_))));
        assert_eq!(job_count(&mgr, "my", "SELECT 1; # note", true), 1);
        let err = mgr
            .network_jobs("pg", "-- undo\nROLLBACK;", false)
            .unwrap_err();
        assert!(
            err.to_string().starts_with("`ROLLBACK` was not run"),
            "{err}"
        );
        // SQLite keeps one connection per data source, so `BEGIN` on its own works there.
        assert!(mgr.network_jobs("lite", "BEGIN;", false).unwrap().is_none());
    }

    fn redis_manager(read_only: bool) -> DatabaseManager {
        let mut mgr = DatabaseManager::new();
        let mut cfg = ConnectionConfig::network(
            "rd",
            "rd",
            DbEngineKind::Redis,
            "localhost",
            None,
            Some("2".into()),
            None,
            None,
        );
        cfg.read_only = read_only;
        mgr.add_connection(cfg);
        mgr
    }

    /// A run of a Redis console (#31, #32) is one `redis-cli` reading its commands from
    /// standard input: they share one connection, and a line is never read as arguments of
    /// the line above it.
    #[test]
    fn a_redis_run_is_one_redis_cli_reading_its_commands() {
        let mgr = redis_manager(false);
        for as_script in [false, true] {
            let jobs = mgr
                .network_jobs("rd", "# count\nMULTI\nINCR counter\n\nEXEC", as_script)
                .unwrap()
                .unwrap();
            assert_eq!(jobs.len(), 1);
            let spec = &jobs[0].spec;
            assert_eq!(spec.stdin.as_deref(), Some("MULTI\nINCR counter\nEXEC\n"));
            assert_eq!(
                spec.args,
                ["--raw", "-h", "localhost", "-p", "6379", "-n", "2"]
            );
            assert_eq!(jobs[0].sql(), "MULTI\nINCR counter\nEXEC");
        }
        // Transaction commands on their own cannot affect the next run.
        for alone in ["MULTI", "exec", "WATCH k\nMULTI", "  DISCARD  ", "UNWATCH"] {
            let res = mgr.network_jobs("rd", alone, false);
            assert!(
                matches!(res, Err(DbError::LoneRedisTransactionCommand(_))),
                "{alone}"
            );
        }
        let err = mgr.network_jobs("rd", "MULTI", false).unwrap_err();
        assert!(err.to_string().starts_with("`MULTI` was not run"), "{err}");
        assert!(mgr
            .network_jobs("rd", "# only a comment", true)
            .unwrap()
            .unwrap()
            .is_empty());
    }

    /// The commands of a Redis run reach the client on stdin; a client that reports a failure
    /// on stderr only and exits 0 (`redis-cli` that cannot connect) fails the run.
    #[cfg(unix)]
    #[test]
    fn cli_commands_get_their_stdin_and_report_silent_failures() {
        let sh = |script: &str, stdin: &str| CliCommandSpec {
            program: "sh".into(),
            args: vec!["-c".into(), script.into()],
            env_secret_keys: BTreeMap::new(),
            env: BTreeMap::new(),
            stdin: Some(stdin.into()),
        };
        let echoed = sh("cat", "PING\nGET a\n").execute_with_secrets(|_| None);
        assert_eq!(echoed.unwrap(), "PING\nGET a\n");
        let refused = "echo 'Could not connect' >&2; echo 'Could not connect' >&2";
        let err = sh(refused, "PING\nGET a\n")
            .execute_with_secrets(|_| None)
            .unwrap_err();
        assert!(
            matches!(&err, DbError::CommandFailed { stderr, .. } if stderr == "Could not connect"),
            "{err}"
        );
        // Output with a warning on stderr is a result, as before.
        let warned = sh("echo OK; echo warning >&2", "PING\n").execute_with_secrets(|_| None);
        assert_eq!(warned.unwrap(), "OK\n");
    }

    #[test]
    fn a_read_only_redis_connection_checks_every_line() {
        let mgr = redis_manager(true);
        assert!(mgr.network_jobs("rd", "GET a\nHGETALL h", true).is_ok());
        // A `;` is part of a key, not the end of a statement.
        assert!(mgr
            .network_jobs("rd", "GET session;1\nKEYS user;*", true)
            .is_ok());
        for script in ["GET a\nDEL b", "DEL b\nGET a", "GET a\n  flushall"] {
            let res = mgr.network_jobs("rd", script, false);
            assert!(matches!(res, Err(DbError::EditError(_))), "{script}");
        }
    }
}

/// `is_mariadb`: MariaDB reports the text `NULL` in `COLUMN_DEFAULT` for a
/// nullable column without a default (string defaults are quoted there, so a
/// bare `NULL` is not one); MySQL reports SQL NULL for that and a bare `NULL`
/// for a string default of `'NULL'`, which must be kept.
fn build_schema_tree_from_info_schema(
    database: &str,
    res: &QueryResult,
    is_mariadb: bool,
) -> SchemaTree {
    let mut schemas_set: BTreeSet<String> = BTreeSet::new();
    let mut table_map: BTreeMap<(String, String), Vec<ColumnSchema>> = BTreeMap::new();

    for row in &res.rows {
        if row.len() < 4 {
            continue;
        }
        let schema = row[0].to_display_string();
        let table = row[1].to_display_string();
        let col_name = row[2].to_display_string();
        let data_type = row[3].to_display_string();
        let nullable = row
            .get(4)
            .map(|c| c.to_display_string().eq_ignore_ascii_case("YES"))
            .unwrap_or(true);
        let default_value = row.get(5).and_then(|c| match c {
            CellValue::Null => None,
            other => {
                let s = other.to_display_string();
                (!s.is_empty() && !(is_mariadb && s == "NULL")).then_some(s)
            }
        });
        let is_pk = row
            .get(6)
            .map(|c| c.to_display_string().eq_ignore_ascii_case("PRI"))
            .unwrap_or(false);
        let is_auto = row
            .get(7)
            .map(|c| {
                c.to_display_string()
                    .to_ascii_lowercase()
                    .contains("auto_increment")
            })
            .unwrap_or(false);
        schemas_set.insert(schema.clone());
        table_map
            .entry((schema, table))
            .or_default()
            .push(ColumnSchema {
                name: col_name,
                data_type,
                nullable,
                default_value,
                is_primary_key: is_pk,
                is_auto_increment: is_auto,
                comment: None,
            });
    }

    let tables = table_map
        .into_iter()
        .map(|((schema, name), columns)| {
            let primary_key = columns
                .iter()
                .filter(|c| c.is_primary_key)
                .map(|c| c.name.clone())
                .collect();
            TableSchema {
                schema,
                name,
                columns,
                primary_key,
                foreign_keys: vec![],
                indexes: vec![],
                ddl: None,
            }
        })
        .collect();

    SchemaTree {
        database: database.to_string(),
        schemas: schemas_set.into_iter().collect(),
        tables,
        views: vec![],
    }
}

/// Byte length of the XML tag at the start of `s` (which starts with `<`),
/// including the closing `>`. Quoted attribute values may contain `>`.
fn xml_tag_len(s: &str) -> Option<usize> {
    let mut quote: Option<char> = None;
    for (i, ch) in s.char_indices().skip(1) {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => {}
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch == '>' => return Some(i + 1),
            None => {}
        }
    }
    None
}

/// Value of attribute `attr` in a tag body such as `field name="c" xsi:nil="true"`,
/// with XML entities decoded.
fn xml_attribute(tag_body: &str, attr: &str) -> Option<String> {
    let mut rest = tag_body.trim_start();
    // Skip the tag name.
    rest = rest[rest.find(char::is_whitespace).unwrap_or(rest.len())..].trim_start();
    while !rest.is_empty() {
        let name_end = rest
            .find(|c: char| c.is_whitespace() || c == '=')
            .unwrap_or(rest.len());
        let name = &rest[..name_end];
        rest = rest[name_end..].trim_start();
        let value = if let Some(after_eq) = rest.strip_prefix('=') {
            rest = after_eq.trim_start();
            match rest.chars().next() {
                Some(q @ ('"' | '\'')) => {
                    let inner = &rest[q.len_utf8()..];
                    let end = inner.find(q).unwrap_or(inner.len());
                    let value = &inner[..end];
                    rest = inner[end..].strip_prefix(q).unwrap_or_default();
                    value
                }
                _ => {
                    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
                    let value = &rest[..end];
                    rest = &rest[end..];
                    value
                }
            }
        } else {
            ""
        };
        if name == attr {
            return Some(decode_xml_entities(value));
        }
        rest = rest.trim_start();
    }
    None
}

/// Decodes the predefined XML entities and numeric character references;
/// anything else after `&` is left as written.
fn decode_xml_entities(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_string();
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        let decoded = rest.find(';').filter(|&semi| semi <= 12).and_then(|semi| {
            let entity = &rest[1..semi];
            let ch = match entity {
                "lt" => Some('<'),
                "gt" => Some('>'),
                "amp" => Some('&'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ => entity
                    .strip_prefix("#x")
                    .or_else(|| entity.strip_prefix("#X"))
                    .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                    .or_else(|| {
                        entity
                            .strip_prefix('#')
                            .and_then(|dec| dec.parse::<u32>().ok())
                    })
                    .and_then(char::from_u32),
            };
            ch.map(|ch| (ch, semi))
        });
        match decoded {
            Some((ch, semi)) => {
                out.push(ch);
                rest = &rest[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The first three words of a statement after its leading comments, upper-cased; `""` for
/// missing words. Words are split at anything but letters, digits and `_`, so
/// `SET @@SESSION.autocommit` gives `SET`, `SESSION`, `AUTOCOMMIT`.
fn leading_words(sql: &str) -> [String; 3] {
    let mut words = strip_leading_sql_comments(sql)
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_uppercase);
    std::array::from_fn(|_| words.next().unwrap_or_default())
}

/// Statements that start or end a transaction or switch autocommit (`BEGIN`, `COMMIT`,
/// `ROLLBACK TO`, `SAVEPOINT`, PostgreSQL `END`/`ABORT`, MySQL `SET autocommit`): on their own
/// they only affect later statements of the same session. PostgreSQL `COMMIT PREPARED` /
/// `ROLLBACK PREPARED` finish a prepared transaction from any session and are not included,
/// nor is `SET GLOBAL autocommit`, which outlives the session.
fn is_transaction_statement(sql: &str) -> bool {
    let [first, second, third] = leading_words(sql);
    match (first.as_str(), second.as_str(), third.as_str()) {
        ("COMMIT" | "ROLLBACK", "PREPARED", _) => false,
        ("BEGIN" | "COMMIT" | "ROLLBACK" | "SAVEPOINT" | "RELEASE" | "END" | "ABORT", _, _) => true,
        ("START", "TRANSACTION", _) => true,
        // `SET autocommit = 0`, `SET @@autocommit = 0`, `SET SESSION autocommit = 0`, ...
        ("SET", "AUTOCOMMIT", _) | ("SET", "SESSION" | "LOCAL", "AUTOCOMMIT") => true,
        _ => false,
    }
}

/// Redis commands that only make sense together with the commands after them on the same
/// connection.
fn is_redis_transaction_command(command: &str) -> bool {
    let first = command.split_whitespace().next().unwrap_or("");
    ["MULTI", "EXEC", "DISCARD", "WATCH", "UNWATCH"]
        .iter()
        .any(|c| first.eq_ignore_ascii_case(c))
}

/// Statements whose effect lasts for the rest of the session/connection.
fn is_session_statement(sql: &str) -> bool {
    let [first, second, _] = leading_words(sql);
    is_transaction_statement(sql)
        || matches!(
            first.as_str(),
            "SET" | "LOCK" | "DECLARE" | "PREPARE" | "USE"
        )
        || first == "CREATE" && matches!(second.as_str(), "TEMP" | "TEMPORARY")
        || first == "SELECT"
            && strip_leading_sql_comments(sql)
                .to_ascii_uppercase()
                .contains(" INTO @")
}

/// Maps CLI text output to a cell value without losing information: only canonical integer
/// and float spellings become numbers (`"00123"`, `"1.50"`, `"+5"` or a 30-digit numeric stay
/// text), so editing a row never rewrites `'00123'` as `123` or rounds a big NUMERIC.
fn infer_cell(val: String) -> CellValue {
    if let Ok(i) = val.parse::<i64>() {
        if i.to_string() == val {
            return CellValue::Int(i);
        }
    }
    if val.contains('.') {
        if let Ok(f) = val.parse::<f64>() {
            if f.is_finite() && f.to_string() == val {
                return CellValue::Float(f);
            }
        }
    }
    CellValue::Text(val)
}

struct CsvField {
    text: String,
    quoted: bool,
}

/// RFC 4180 parser: quoted fields may contain `,`, `""` and line breaks.
fn parse_csv_records(csv: &str) -> Vec<Vec<CsvField>> {
    let mut records = Vec::new();
    let mut record: Vec<CsvField> = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut in_quotes = false;
    let mut chars = csv.chars().peekable();
    let mut any = false;
    while let Some(ch) = chars.next() {
        any = true;
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(ch);
            }
            continue;
        }
        match ch {
            '"' => {
                in_quotes = true;
                quoted = true;
            }
            ',' => record.push(CsvField {
                text: std::mem::take(&mut field),
                quoted: std::mem::replace(&mut quoted, false),
            }),
            '\r' if chars.peek() == Some(&'\n') => {}
            '\n' => {
                record.push(CsvField {
                    text: std::mem::take(&mut field),
                    quoted: std::mem::replace(&mut quoted, false),
                });
                records.push(std::mem::take(&mut record));
                any = false;
            }
            _ => field.push(ch),
        }
    }
    if any {
        record.push(CsvField {
            text: field,
            quoted,
        });
        records.push(record);
    }
    records
}

#[cfg(test)]
mod cli_output_tests {
    use super::*;

    #[test]
    fn psql_csv_keeps_multiline_values_null_vs_empty_and_leading_zeros() {
        let csv =
            "id,body,code,note\n1,\"line1\nline2\",00123,\n2,\"a,\"\"b\"\"\",42,\"\"\n3,short\n";
        let r = PostgresCliAdapter::parse_csv_output("q", csv, 0);
        assert_eq!(r.columns, vec!["id", "body", "code", "note"]);
        assert_eq!(r.rows.len(), 3);
        assert_eq!(r.rows[0][1], CellValue::Text("line1\nline2".into()));
        assert_eq!(r.rows[0][2], CellValue::Text("00123".into()));
        assert_eq!(r.rows[0][3], CellValue::Null);
        assert_eq!(r.rows[1][1], CellValue::Text("a,\"b\"".into()));
        assert_eq!(r.rows[1][2], CellValue::Int(42));
        assert_eq!(r.rows[1][3], CellValue::Text(String::new()));
        // Short rows are padded so cell indexing never panics.
        assert_eq!(r.rows[2].len(), 4);
        assert_eq!(r.rows[2][3], CellValue::Null);
    }

    #[test]
    fn mysql_xml_keeps_text_null_sql_null_and_empty_string_apart() {
        // Shape of `mysql --xml` output for
        // `SELECT a, b FROM t` over (1, 'NULL'), (2, NULL), (3, '').
        let xml = "<?xml version=\"1.0\"?>\n\
            <resultset statement=\"SELECT a, b FROM t WHERE b &lt;&gt; '&gt;'\" \
            xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\">\n\
            <row>\n<field name=\"a\">1</field>\n<field name=\"b\">NULL</field>\n</row>\n\
            <row>\n<field name=\"a\">2</field>\n<field name=\"b\" xsi:nil=\"true\" />\n</row>\n\
            <row>\n<field name=\"a\">3</field>\n<field name=\"b\"></field>\n</row>\n\
            </resultset>\n";
        let r = MySqlCliAdapter::parse_xml_output("SELECT a, b FROM t", xml, 0);
        assert_eq!(r.columns, vec!["a", "b"]);
        assert_eq!(
            r.rows,
            vec![
                vec![CellValue::Int(1), CellValue::Text("NULL".into())],
                vec![CellValue::Int(2), CellValue::Null],
                vec![CellValue::Int(3), CellValue::Text(String::new())],
            ]
        );
    }

    #[test]
    fn mysql_xml_decodes_entities_and_preserves_whitespace_and_names() {
        let xml = "<resultset statement=\"q\" \
            xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\">\n\
            <row><field name=\"a&quot;b\">x &lt;y&gt; &amp; &#65;&#x42;</field>\
            <field name=\"body\">line1\nline2\tcol \\N</field>\
            <field name=\"code\">00123</field></row>\n</resultset>\n";
        let r = MySqlCliAdapter::parse_xml_output("q", xml, 0);
        assert_eq!(r.columns, vec!["a\"b", "body", "code"]);
        assert_eq!(r.rows[0][0], CellValue::Text("x <y> & AB".into()));
        assert_eq!(
            r.rows[0][1],
            CellValue::Text("line1\nline2\tcol \\N".into())
        );
        // Canonical-spelling inference still applies to XML field text.
        assert_eq!(r.rows[0][2], CellValue::Text("00123".into()));
    }

    #[test]
    fn mysql_xml_empty_result_set_has_no_rows_or_columns() {
        // `mysql --xml` names fields only on rows, so an empty result set
        // (and a statement with no result set at all) yields neither.
        let xml = "<?xml version=\"1.0\"?>\n<resultset statement=\"SELECT a FROM t\" \
            xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\">\n</resultset>\n";
        let r = MySqlCliAdapter::parse_xml_output("SELECT a FROM t", xml, 0);
        assert!(r.columns.is_empty());
        assert!(r.rows.is_empty());
        let r = MySqlCliAdapter::parse_xml_output("UPDATE t SET a = 1", "", 0);
        assert!(r.columns.is_empty());
        assert!(r.rows.is_empty());
    }

    #[test]
    fn mysql_table_reads_binary_and_bit_columns_without_loss() {
        let col = |name: &str, data_type: &str| ColumnSchema {
            name: name.into(),
            data_type: data_type.into(),
            nullable: true,
            default_value: None,
            is_primary_key: name == "k",
            is_auto_increment: false,
            comment: None,
        };
        let columns = vec![
            col("k", "binary(5)"),
            col("v", "varbinary(10)"),
            col("bl", "blob"),
            col("flag", "bit(1)"),
            col("t", "varchar(10)"),
            col("wide", "bit(64)"),
        ];
        assert_eq!(
            MySqlCliAdapter::table_select_list(&columns).as_deref(),
            Some(
                "HEX(`k`) AS `k`, HEX(`v`) AS `v`, HEX(`bl`) AS `bl`, `flag` + 0 AS `flag`, `t`, \
                 `wide` + 0 AS `wide`"
            )
        );
        assert_eq!(
            MySqlCliAdapter::table_select_list(&[col("id", "int"), col("t", "text")]),
            None
        );

        // MySQL 8.4 output for that list over ('abc', X'00FF01', X'1234', b'0', 'z', ~0),
        // (X'0102030405', NULL, '', b'1', 'NULL', 5). Without HEX the key read `abc  `.
        let xml = "<?xml version=\"1.0\"?>\n<resultset statement=\"SELECT ...\" \
            xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\">\n  <row>\n\
            \t<field name=\"k\">6162630000</field>\n\t<field name=\"v\">00FF01</field>\n\
            \t<field name=\"bl\">1234</field>\n\t<field name=\"flag\">0</field>\n\
            \t<field name=\"t\">z</field>\n\t<field name=\"wide\">18446744073709551615</field>\n\
            </row>\n  <row>\n\
            \t<field name=\"k\">0102030405</field>\n\t<field name=\"v\" xsi:nil=\"true\" />\n\
            \t<field name=\"bl\"></field>\n\t<field name=\"flag\">1</field>\n\
            \t<field name=\"t\">NULL</field>\n\t<field name=\"wide\">5</field>\n  </row>\n\
            </resultset>\n";
        let mut r = MySqlCliAdapter::parse_xml_output("SELECT ...", xml, 0);
        MySqlCliAdapter::decode_table_result(&mut r, &columns);
        assert_eq!(
            r.rows[0],
            vec![
                CellValue::Blob(b"abc\0\0".to_vec()),
                CellValue::Blob(vec![0, 0xFF, 1]),
                CellValue::Blob(vec![0x12, 0x34]),
                CellValue::Int(0),
                CellValue::Text("z".into()),
                // Above i64::MAX: written back as X'FFFFFFFFFFFFFFFF', not as a quoted number.
                CellValue::Blob(vec![0xFF; 8]),
            ]
        );
        assert_eq!(
            r.rows[1],
            vec![
                CellValue::Blob(vec![1, 2, 3, 4, 5]),
                CellValue::Null,
                CellValue::Blob(Vec::new()),
                CellValue::Int(1),
                CellValue::Text("NULL".into()),
                CellValue::Int(5),
            ]
        );
        // The key goes back as the same bytes.
        assert_eq!(
            r.rows[0][0].to_sql_literal_for(DbEngineKind::MySql),
            "X'6162630000'"
        );
    }

    #[test]
    fn mariadb_bare_null_column_default_means_no_default() {
        // MariaDB: nullable column without a default -> text `NULL`; a string
        // default of 'NULL' is quoted. MySQL: no default -> SQL NULL, and a
        // bare `NULL` is the string default, which must be kept.
        let res = QueryResult {
            columns: vec![],
            rows: vec![
                vec![
                    CellValue::Text("db".into()),
                    CellValue::Text("t".into()),
                    CellValue::Text("a".into()),
                    CellValue::Text("varchar(10)".into()),
                    CellValue::Text("YES".into()),
                    CellValue::Text("NULL".into()),
                    CellValue::Text(String::new()),
                    CellValue::Text(String::new()),
                ],
                vec![
                    CellValue::Text("db".into()),
                    CellValue::Text("t".into()),
                    CellValue::Text("b".into()),
                    CellValue::Text("varchar(10)".into()),
                    CellValue::Text("YES".into()),
                    CellValue::Text("'NULL'".into()),
                    CellValue::Text(String::new()),
                    CellValue::Text(String::new()),
                ],
            ],
            affected_rows: 0,
            elapsed_ms: 0,
            sql: String::new(),
        };
        let maria = build_schema_tree_from_info_schema("db", &res, true);
        assert_eq!(maria.tables[0].columns[0].default_value, None);
        assert_eq!(
            maria.tables[0].columns[1].default_value.as_deref(),
            Some("'NULL'")
        );
        let mysql = build_schema_tree_from_info_schema("db", &res, false);
        assert_eq!(
            mysql.tables[0].columns[0].default_value.as_deref(),
            Some("NULL")
        );
    }

    /// PostgreSQL's introspection query marks identity columns like MySQL's EXTRA does, so
    /// Add Row leaves them to the database (#36).
    #[test]
    fn postgres_identity_columns_count_as_auto_increment() {
        let row = |col: &str, default: CellValue, extra: CellValue| {
            vec![
                CellValue::Text("public".into()),
                CellValue::Text("things".into()),
                CellValue::Text(col.into()),
                CellValue::Text("integer".into()),
                CellValue::Text("NO".into()),
                default,
                CellValue::Null,
                extra,
            ]
        };
        let res = QueryResult {
            columns: Vec::new(),
            rows: vec![
                row(
                    "id",
                    CellValue::Null,
                    CellValue::Text("auto_increment".into()),
                ),
                row(
                    "n",
                    CellValue::Text("nextval('n_seq'::regclass)".into()),
                    CellValue::Null,
                ),
            ],
            affected_rows: 0,
            elapsed_ms: 0,
            sql: String::new(),
        };
        let tree = build_schema_tree_from_info_schema("postgres", &res, false);
        let cols = &tree.tables[0].columns;
        assert!(cols[0].is_auto_increment && cols[0].default_value.is_none());
        assert!(!cols[1].is_auto_increment && cols[1].default_value.is_some());
        let sql = PostgresCliAdapter::default()
            .schema_introspection_command(&ConnectionConfig::network(
                "pg",
                "pg",
                DbEngineKind::Postgres,
                "localhost",
                None,
                Some("app".into()),
                None,
                None,
            ))
            .unwrap()
            .args
            .join(" ");
        assert!(sql.contains("is_identity = 'YES'"), "{sql}");
    }

    #[test]
    fn numbers_are_only_inferred_from_canonical_spellings() {
        assert_eq!(infer_cell("7".into()), CellValue::Int(7));
        assert_eq!(infer_cell("007".into()), CellValue::Text("007".into()));
        assert_eq!(infer_cell("1.5".into()), CellValue::Float(1.5));
        assert_eq!(infer_cell("1.50".into()), CellValue::Text("1.50".into()));
        assert_eq!(infer_cell("1e3".into()), CellValue::Text("1e3".into()));
        assert_eq!(
            infer_cell("123456789012345678901234567890".into()),
            CellValue::Text("123456789012345678901234567890".into())
        );
    }
}

#[cfg(test)]
mod stale_edit_tests {
    use super::*;
    use crate::connection::DbEngineKind;

    #[test]
    fn sqlite_edit_of_a_row_deleted_meanwhile_is_rolled_back() {
        let mut conn = SqliteConnection::open_in_memory().unwrap();
        conn.execute_script(
            "CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT); INSERT INTO t VALUES (1,'a'),(2,'b');",
        )
        .unwrap();
        let res = conn.execute_query("SELECT * FROM t ORDER BY id").unwrap();
        let mut session = TableEditSession::new("t", vec!["id".into()], res);
        session
            .stage_cell_edit(0, "v", CellValue::Text("x".into()))
            .unwrap();
        session
            .stage_cell_edit(1, "v", CellValue::Text("y".into()))
            .unwrap();
        // Someone else deletes row 2 before we submit.
        conn.execute_query("DELETE FROM t WHERE id = 2").unwrap();
        assert!(conn.apply_table_edits(&mut session).is_err());
        // Row 1 must not have been changed either (all-or-nothing).
        let after = conn.execute_query("SELECT v FROM t WHERE id = 1").unwrap();
        assert_eq!(after.rows[0][0], CellValue::Text("a".into()));
    }

    #[test]
    fn sqlite_failed_script_does_not_leave_a_transaction_open() {
        let conn = SqliteConnection::open_in_memory().unwrap();
        conn.execute_script("CREATE TABLE t (id INTEGER PRIMARY KEY);")
            .unwrap();
        assert!(conn
            .execute_script("BEGIN; INSERT INTO t VALUES (1); INSERT INTO nope VALUES (1);")
            .is_err());
        assert!(conn.conn.is_autocommit());
        let n = conn.execute_query("SELECT count(*) FROM t").unwrap();
        assert_eq!(n.rows[0][0], CellValue::Int(0));
    }

    #[test]
    fn failed_console_script_rolls_back_the_transaction_it_opened() {
        let mut mgr = DatabaseManager::new();
        mgr.add_connection(ConnectionConfig::sqlite_memory("mem", "In-Memory SQLite"));
        let count = |mgr: &mut DatabaseManager| {
            mgr.execute_query("mem", "SELECT count(*) FROM t")
                .unwrap()
                .rows[0][0]
                .clone()
        };
        let in_transaction = |mgr: &DatabaseManager| !mgr.sqlite_conns["mem"].conn.is_autocommit();
        mgr.execute_script("mem", "CREATE TABLE t (x);").unwrap();

        let script = "BEGIN; INSERT INTO t VALUES (1); INSERT INTO nope VALUES (1);";
        assert!(mgr.execute_script("mem", script).is_err());
        assert!(!in_transaction(&mgr));
        assert_eq!(count(&mut mgr), CellValue::Int(0));

        // A transaction opened before the script is left open, with what the script ran in it.
        mgr.execute_query("mem", "BEGIN").unwrap();
        mgr.execute_query("mem", "INSERT INTO t VALUES (2)")
            .unwrap();
        let script = "INSERT INTO t VALUES (3); INSERT INTO nope VALUES (1);";
        assert!(mgr.execute_script("mem", script).is_err());
        assert!(in_transaction(&mgr));
        assert_eq!(count(&mut mgr), CellValue::Int(2));

        // Unless the script ended it and opened its own.
        let script = "COMMIT; BEGIN; INSERT INTO t VALUES (4); INSERT INTO nope VALUES (1);";
        assert!(mgr.execute_script("mem", script).is_err());
        assert!(!in_transaction(&mgr));
        assert_eq!(count(&mut mgr), CellValue::Int(2));
    }

    #[test]
    fn network_scripts_verify_single_row_statements() {
        let res = QueryResult {
            columns: vec!["id".into(), "v".into()],
            rows: vec![vec![CellValue::Int(1), CellValue::Text("a".into())]],
            affected_rows: 0,
            elapsed_ms: 0,
            sql: String::new(),
        };
        let mut s =
            TableEditSession::new("t", vec!["id".into()], res).with_engine(DbEngineKind::Postgres);
        s.stage_cell_edit(0, "v", CellValue::Text("b".into()))
            .unwrap();
        let pg = s.checked_script().unwrap();
        assert!(
            pg.starts_with("DO $glcode$") && pg.contains("GET DIAGNOSTICS n = ROW_COUNT"),
            "{pg}"
        );
        // ROW_COUNT() of a MySQL UPDATE is 0 both for a rewritten value and for a missing
        // row, so the row is counted and locked first.
        let my = s.with_engine(DbEngineKind::MySql).checked_script().unwrap();
        assert_eq!(
            my,
            "START TRANSACTION;\n\
             SELECT IF(COUNT(*) = 1, 1, (SELECT 1 UNION SELECT 2)) AS glcode_row_check \
             FROM `t` WHERE `id` = 1 FOR UPDATE;\n\
             UPDATE `t` SET `v` = 'b' WHERE `id` = 1;\n\
             SELECT IF(ROW_COUNT() <= 1, 1, (SELECT 1 UNION SELECT 2)) AS glcode_row_check;\n\
             COMMIT;"
        );
    }

    #[test]
    fn mysql_row_check_failure_is_explained() {
        let failed = |stderr: &str| DbError::CommandFailed {
            program: "mysql".into(),
            stderr: stderr.into(),
        };
        let err = mysql_row_check_error(failed(
            "ERROR 1242 (21000) at line 2: Subquery returns more than 1 row",
        ));
        assert!(
            matches!(&err, DbError::EditError(m) if m.contains("changed or deleted meanwhile")),
            "{err}"
        );
        let err = mysql_row_check_error(failed(
            "mysql: [Warning] some client warning\n\
             ERROR 1242 (21000) at line 2: Subquery returns more than 1 row",
        ));
        assert!(matches!(err, DbError::EditError(_)), "{err}");
        // Other errors stay as they are, also when they quote a value that looks like the check.
        for stderr in [
            "ERROR 1146 (42S02) at line 2: Table doesn't exist",
            "ERROR 1062 (23000) at line 3: Duplicate entry 'ERROR 1242 (21000)' for key 'PRIMARY'",
            "ERROR 1062 (23000) at line 3: Duplicate entry 'a\nERROR 1242 (21000)' for key 'PRIMARY'",
        ] {
            let err = mysql_row_check_error(failed(stderr));
            assert!(matches!(err, DbError::CommandFailed { .. }), "{err}");
        }
    }
}
