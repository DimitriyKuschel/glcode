//! `glcode-db`: Database console, embedded SQLite (`rusqlite`) + CLI adapters
//! for PostgreSQL/MySQL/MariaDB/Redis, schema introspection, ER diagrams,
//! schema diffing, SQL splitting/completion/EXPLAIN, transactional table
//! editing, CSV/JSON/SQL exports, and workspace datasource auto-discovery
//!.

pub mod connection;
pub mod driver;
pub mod editor;
pub mod error;
pub mod schema;
pub mod sql;

pub use connection::{
    db_secret_key_for, default_db_secret_store_path, delete_db_password, delete_db_password_at,
    discover_datasources_from_workspace, load_db_password, load_db_password_at,
    load_saved_datasources, parse_connection_url, parse_dotenv, parse_user_connection_url,
    save_datasources, save_db_password, save_db_password_at, ConnectionConfig, DbEngineKind,
    SshTunnelConfig, SslMode,
};
pub use driver::{
    build_ssh_tunnel_command, probe_db_drivers, CliCommandSpec, ConnectionTestResult,
    DatabaseManager, DbDriverStatus, MySqlCliAdapter, NetworkQueryJob, PostgresCliAdapter,
    RedisCliAdapter, SqliteConnection,
};
pub use editor::{
    export_csv, export_json, export_sql_inserts, export_sql_inserts_for, CellValue, DmlStatement,
    FilterOp, PendingCellEdit, QueryResult, RowFilter, SingleRow, SortDirection, SortSpec,
    TableEditSession,
};
pub use error::{DbError, DbResult};
pub use schema::{
    build_er_diagram, diff_schemas, generate_ddl, generate_ddl_for, qualified_table_ident,
    quote_ident_for, ColumnModification, ColumnSchema, ErColumn, ErDiagram, ErEdge, ErNode,
    ForeignKey, IndexSchema, SchemaDiff, SchemaTree, TableDiff, TableSchema, ViewSchema,
};
pub use sql::{
    complete_sql, is_single_sql_expression, parse_explain_rows, split_sql_statements,
    split_sql_statements_for, statement_at_offset, statement_at_offset_for, ExplainNode,
    QueryHistory, QueryHistoryEntry, SqlCompletionItem, SqlCompletionKind, SqlStatementSpan,
};

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn create_temp_dir(prefix: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("glcode_db_{prefix}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn sqlite_live_schema_er_diff_ddl_and_explain() {
        let mut mgr = DatabaseManager::new();
        mgr.add_connection(ConnectionConfig::sqlite_memory("mem", "In-Memory SQLite"));

        let init_script = r#"
            -- Create core tables with foreign keys and indexes
            CREATE TABLE users (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                email TEXT NOT NULL UNIQUE,
                name TEXT NOT NULL,
                active INTEGER NOT NULL DEFAULT 1
            );
            CREATE TABLE orders (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                total_cents INTEGER NOT NULL,
                status TEXT NOT NULL DEFAULT 'pending'
            );
            CREATE INDEX idx_orders_user_id ON orders(user_id);
            CREATE VIEW active_users AS SELECT id, email, name FROM users WHERE active = 1;
            INSERT INTO users (email, name) VALUES ('alice@example.com', 'Alice;Admin');
            INSERT INTO users (email, name, active) VALUES ('bob@example.com', 'Bob', 0);
            INSERT INTO orders (user_id, total_cents, status) VALUES (1, 4999, 'paid');
        "#;

        let results = mgr.execute_script("mem", init_script).unwrap();
        assert_eq!(results.len(), 7);
        assert_eq!(mgr.history().entries().len(), 7);

        // Introspect SchemaTree
        let schema_v1 = mgr.introspect_schema("mem").unwrap();
        assert_eq!(schema_v1.tables.len(), 2);
        assert_eq!(schema_v1.views.len(), 1);

        let orders = schema_v1.find_table("orders").unwrap();
        assert_eq!(orders.foreign_keys.len(), 1);
        assert_eq!(orders.foreign_keys[0].to_table, "users");
        assert_eq!(orders.foreign_keys[0].from_columns, vec!["user_id"]);
        assert_eq!(orders.foreign_keys[0].on_delete.as_deref(), Some("CASCADE"));

        // DDL generation
        let ddl = generate_ddl(orders);
        assert!(ddl.contains("CREATE TABLE \"orders\""));
        assert!(ddl
            .contains("FOREIGN KEY (\"user_id\") REFERENCES \"users\" (\"id\") ON DELETE CASCADE"));
        assert!(ddl.contains("CREATE INDEX \"idx_orders_user_id\""));

        // ER diagram
        let er = schema_v1.to_er_diagram();
        assert_eq!(er.nodes.len(), 2);
        assert_eq!(er.edges.len(), 1);
        assert_eq!(er.edges[0].from_table, "orders");
        assert_eq!(er.edges[0].to_table, "users");
        assert_eq!(er.edges[0].cardinality, "N:1");
        assert!(er.to_mermaid().contains("orders }o--|| users"));

        // Schema diff after adding a column and a new table
        mgr.execute_script(
            "mem",
            r#"
            ALTER TABLE users ADD COLUMN role TEXT NOT NULL DEFAULT 'member';
            CREATE TABLE audit_log (
                id INTEGER PRIMARY KEY,
                message TEXT NOT NULL
            );
            "#,
        )
        .unwrap();
        let schema_v2 = mgr.introspect_schema("mem").unwrap();
        let diff = diff_schemas(&schema_v1, &schema_v2);
        assert!(!diff.is_empty());
        assert_eq!(diff.added_tables.len(), 1);
        assert_eq!(diff.added_tables[0].name, "audit_log");
        assert_eq!(diff.modified_tables.len(), 1);
        assert_eq!(diff.modified_tables[0].table_name, "users");
        assert_eq!(diff.modified_tables[0].added_columns.len(), 1);
        assert_eq!(diff.modified_tables[0].added_columns[0].name, "role");
        let migration_sql = diff.to_migration_sql();
        assert!(migration_sql
            .iter()
            .any(|s| s.contains("CREATE TABLE \"audit_log\"")));
        assert!(migration_sql
            .iter()
            .any(|s| s.contains("ALTER TABLE \"users\" ADD COLUMN \"role\"")));

        // EXPLAIN QUERY PLAN
        let plan = mgr
            .explain_query("mem", "SELECT * FROM orders WHERE user_id = 1")
            .unwrap();
        assert!(!plan.is_empty());
        assert!(plan[0].detail.contains("orders"));
    }

    #[test]
    fn sql_splitter_completion_and_history_search() {
        let script = r#"
            -- Statement 1 with semicolon inside string and block comment /* ; */
            SELECT 'hello;world' AS greeting;
            SELECT u.email, o.total_cents
            FROM users u
            JOIN orders o ON o.user_id = u.id
            WHERE u.email LIKE '%@example.com';
        "#;

        let stmts = split_sql_statements(script);
        assert_eq!(stmts.len(), 2);
        assert!(stmts[0].sql.contains("'hello;world'"));
        assert!(stmts[1].sql.starts_with("SELECT u.email"));

        let offset_in_second = script.find("JOIN orders").unwrap();
        let active = statement_at_offset(script, offset_in_second).unwrap();
        assert_eq!(active, stmts[1]);

        // Schema-aware SQL autocomplete
        let conn = SqliteConnection::open_in_memory().unwrap();
        conn.execute_script(
            "CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT NOT NULL, full_name TEXT);\
             CREATE TABLE orders (id INTEGER PRIMARY KEY, user_id INTEGER, total_cents INTEGER);",
        )
        .unwrap();
        let schema = conn.introspect_schema().unwrap();

        // 1. Aliased qualified column completion (`u.em`)
        let q1 = "SELECT u.em FROM users u";
        let cursor1 = q1.find("u.em").unwrap() + 4;
        let comps1 = complete_sql(q1, cursor1, &schema);
        assert_eq!(comps1.len(), 1);
        assert_eq!(comps1[0].label, "email");
        assert_eq!(comps1[0].kind, SqlCompletionKind::Column);

        // 2. Table name completion after FROM
        let q2 = "SELECT * FROM or";
        let comps2 = complete_sql(q2, q2.len(), &schema);
        assert_eq!(comps2[0].label, "orders");
        assert_eq!(comps2[0].kind, SqlCompletionKind::Table);

        // 3. Referenced table column completion in WHERE clause
        let q3 = "SELECT * FROM orders o WHERE tot";
        let comps3 = complete_sql(q3, q3.len(), &schema);
        assert_eq!(comps3[0].label, "total_cents");
        assert_eq!(comps3[0].kind, SqlCompletionKind::Column);

        // QueryHistory search + JSON roundtrip
        let mut history = QueryHistory::new(10);
        history.record("pg-main", "SELECT * FROM users", 12, 5, true, None);
        history.record("pg-main", "SELECT * FROM orders", 8, 2, true, None);
        let found = history.search("orders");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].sql, "SELECT * FROM orders");
        let serialized = history.to_json().unwrap();
        let restored = QueryHistory::from_json(&serialized).unwrap();
        assert_eq!(restored.entries().len(), 2);
    }

    #[test]
    fn transactional_table_editor_and_exporters() {
        let mut conn = SqliteConnection::open_in_memory().unwrap();
        conn.execute_script(
            "CREATE TABLE products (id INTEGER PRIMARY KEY, sku TEXT NOT NULL, price INTEGER NOT NULL, note TEXT);\
             INSERT INTO products VALUES (1, 'A-100', 1500, 'Basic, \"starter\"');\
             INSERT INTO products VALUES (2, 'B-200', 3200, NULL);\
             INSERT INTO products VALUES (3, 'C-300', 900, 'Sale');",
        )
        .unwrap();

        let res = conn
            .execute_query("SELECT id, sku, price, note FROM products ORDER BY id")
            .unwrap();
        let mut session = TableEditSession::new("products", vec!["id".to_string()], res);

        // Sorting & filtering
        session.set_sort("price", SortDirection::Descending);
        let sorted = session.visible_rows();
        assert_eq!(sorted[0].1[1], CellValue::Text("B-200".to_string()));
        assert_eq!(sorted[2].1[1], CellValue::Text("C-300".to_string()));

        session.add_filter(RowFilter {
            column: "price".to_string(),
            op: FilterOp::GreaterThan,
            value: Some("1000".to_string()),
        });
        assert_eq!(session.visible_rows().len(), 2);
        session.clear_filters();
        session.clear_sort();

        // Stage cell edits + insert + delete and inspect transactional SQL preview
        session
            .stage_cell_edit(0, "price", CellValue::Int(1750))
            .unwrap();
        session
            .stage_cell_edit(0, "note", CellValue::Text("Updated's note".to_string()))
            .unwrap();
        session
            .stage_insert(vec![
                Some(CellValue::Int(4)),
                Some(CellValue::Text("D-400".to_string())),
                Some(CellValue::Int(2400)),
                Some(CellValue::Null),
            ])
            .unwrap();
        session.stage_delete(2).unwrap();

        let preview = session.preview_sql().unwrap();
        assert!(preview.starts_with("BEGIN;\n"));
        assert!(preview.ends_with("COMMIT;"));
        assert!(preview.contains(
            "UPDATE \"products\" SET \"price\" = 1750, \"note\" = 'Updated''s note' WHERE \"id\" = 1;"
        ));
        assert!(preview.contains(
            "INSERT INTO \"products\" (\"id\", \"sku\", \"price\", \"note\") VALUES (4, 'D-400', 2400, NULL);"
        ));
        assert!(preview.contains("DELETE FROM \"products\" WHERE \"id\" = 3;"));

        // Apply transactionally against live SQLite
        let affected = conn.apply_table_edits(&mut session).unwrap();
        assert_eq!(affected, 3);
        assert!(!session.has_pending_changes());

        // Verify persisted DB state
        let after = conn
            .execute_query("SELECT id, sku, price, note FROM products ORDER BY id")
            .unwrap();
        assert_eq!(after.rows.len(), 3);
        assert_eq!(after.rows[0][2], CellValue::Int(1750));
        assert_eq!(
            after.rows[0][3],
            CellValue::Text("Updated's note".to_string())
        );
        assert_eq!(after.rows[2][1], CellValue::Text("D-400".to_string()));

        // Verify CSV, JSON, and SQL INSERT exports
        let csv = export_csv(&after);
        assert!(csv.starts_with("id,sku,price,note\n"));
        assert!(csv.contains("1,A-100,1750,Updated's note"));

        let json_str = export_json(&after).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json_str).unwrap();
        assert_eq!(parsed.as_array().unwrap().len(), 3);
        assert_eq!(parsed[0]["price"], 1750);
        assert!(parsed[2]["note"].is_null());

        let inserts = export_sql_inserts("products", &after);
        assert!(inserts.contains(
            "INSERT INTO \"products\" (\"id\", \"sku\", \"price\", \"note\") VALUES (1, 'A-100', 1750, 'Updated''s note');"
        ));
    }

    #[test]
    fn workspace_discovery_and_secret_safety() {
        let dir = create_temp_dir("discover");
        fs::write(
            dir.join(".env"),
            r#"
POSTGRES_DB=app_main
POSTGRES_USER=glcode_user
POSTGRES_PASSWORD=super_secret_pg_password_999
MYSQL_DATABASE=legacy_shop
MYSQL_USER=shop_admin
MYSQL_PASSWORD=super_secret_mysql_password_888
DATABASE_URL=postgres://analytics:super_secret_url_pass@db.internal:5433/metrics?sslmode=require
REDIS_URL=redis://:super_secret_redis_pass@127.0.0.1:6380/2
"#,
        )
        .unwrap();

        fs::write(
            dir.join("compose.yaml"),
            r#"
services:
  postgres:
    image: postgres:16-alpine
    ports:
      - "5432:5432"
    environment:
      POSTGRES_DB: ${POSTGRES_DB}
      POSTGRES_USER: ${POSTGRES_USER}
      POSTGRES_PASSWORD: ${POSTGRES_PASSWORD}
  mysql:
    image: mariadb:11
    ports:
      - "127.0.0.1:3307:3306"
    environment:
      - MARIADB_DATABASE=${MYSQL_DATABASE}
      - MARIADB_USER=${MYSQL_USER}
      - MARIADB_PASSWORD=${MYSQL_PASSWORD}
  cache:
    image: redis:7-alpine
    ports:
      - "6379:6379"
    command: redis-server --requirepass inline_secret_777
"#,
        )
        .unwrap();

        fs::write(dir.join("local.sqlite3"), b"").unwrap();

        let discovered = discover_datasources_from_workspace(&dir);
        let _ = fs::remove_dir_all(&dir);

        // Expect postgres (compose), mariadb (compose), redis (compose), postgres (.env URL), redis (.env URL), sqlite file
        assert!(discovered.iter().any(
            |c| c.engine == DbEngineKind::Postgres && c.database.as_deref() == Some("app_main")
        ));
        assert!(discovered.iter().any(|c| {
            c.engine == DbEngineKind::MariaDb
                && c.port == Some(3307)
                && c.database.as_deref() == Some("legacy_shop")
        }));
        assert!(discovered
            .iter()
            .any(|c| c.engine == DbEngineKind::Redis && c.port == Some(6379)));
        assert!(discovered.iter().any(|c| {
            c.engine == DbEngineKind::Postgres
                && c.host.as_deref() == Some("db.internal")
                && c.port == Some(5433)
                && c.ssl_mode == SslMode::Require
        }));
        assert!(discovered.iter().any(|c| c.engine == DbEngineKind::Sqlite));

        // Security invariant: serialized configs NEVER contain any plaintext password!
        let serialized_all = serde_json::to_string(&discovered).unwrap();
        assert!(!serialized_all.contains("super_secret_pg_password_999"));
        assert!(!serialized_all.contains("super_secret_mysql_password_888"));
        assert!(!serialized_all.contains("super_secret_url_pass"));
        assert!(!serialized_all.contains("super_secret_redis_pass"));
        assert!(!serialized_all.contains("inline_secret_777"));

        // Verify CLI adapters put secrets ONLY in env_secret_keys, never in args.
        let pg_cfg = discovered
            .iter()
            .find(|c| {
                c.engine == DbEngineKind::Postgres && c.database.as_deref() == Some("app_main")
            })
            .unwrap();
        let pg_cmd = PostgresCliAdapter::default()
            .query_command(pg_cfg, "SELECT 1;")
            .unwrap();
        assert_eq!(pg_cmd.program, "psql");
        assert_eq!(
            pg_cmd.env_secret_keys.get("PGPASSWORD").map(String::as_str),
            Some("env:POSTGRES_PASSWORD")
        );

        let maria_cfg = discovered
            .iter()
            .find(|c| c.engine == DbEngineKind::MariaDb)
            .unwrap();
        let mysql_cmd = MySqlCliAdapter::default()
            .query_command(maria_cfg, "SHOW TABLES;")
            .unwrap();
        assert_eq!(mysql_cmd.program, "mysql");
        // `--xml` marks SQL NULL explicitly; `--batch` TSV cannot tell it
        // from the text `NULL`.
        assert!(mysql_cmd.args.contains(&"--xml".to_string()));
        assert!(!mysql_cmd.args.contains(&"--batch".to_string()));
        assert_eq!(
            mysql_cmd
                .env_secret_keys
                .get("MYSQL_PWD")
                .map(String::as_str),
            Some("env:MYSQL_PASSWORD")
        );

        let redis_cfg = discovered
            .iter()
            .find(|c| c.engine == DbEngineKind::Redis && c.port == Some(6380))
            .unwrap();
        let redis_cmd = RedisCliAdapter::default().ping_command(redis_cfg).unwrap();
        assert_eq!(redis_cmd.program, "redis-cli");
        assert_eq!(
            redis_cmd
                .env_secret_keys
                .get("REDISCLI_AUTH")
                .map(String::as_str),
            Some("env:REDIS_URL")
        );
    }

    #[test]
    fn postgres_explain_tree_parsing() {
        let rows = vec![
            vec!["Hash Join  (cost=12.50..48.20 rows=250 width=64)".to_string()],
            vec!["  Hash Cond: (orders.user_id = users.id)".to_string()],
            vec!["  ->  Seq Scan on orders  (cost=0.00..25.00 rows=1000 width=32)".to_string()],
            vec!["  ->  Hash  (cost=10.00..10.00 rows=200 width=32)".to_string()],
            vec!["        ->  Seq Scan on users  (cost=0.00..10.00 rows=200 width=32)".to_string()],
        ];
        let tree = parse_explain_rows(&rows);
        assert_eq!(tree.len(), 1);
        assert_eq!(tree[0].operation, "Hash Join");
        assert_eq!(tree[0].estimated_rows, Some(250));
        assert_eq!(tree[0].children.len(), 3);
        assert_eq!(tree[0].children[2].children.len(), 1);
        assert_eq!(tree[0].children[2].children[0].operation, "Seq Scan");
    }

    #[test]
    fn sqlite_file_db_transactional_rollback_and_cli_parsers() {
        let dir = create_temp_dir("file_tx");
        let db_path = dir.join("app.sqlite");

        let mut conn = SqliteConnection::open_file(&db_path).unwrap();
        conn.execute_script(
            "CREATE TABLE accounts (id INTEGER PRIMARY KEY, code TEXT NOT NULL UNIQUE, balance INTEGER NOT NULL);\
             INSERT INTO accounts VALUES (1, 'ACC-1', 100);\
             INSERT INTO accounts VALUES (2, 'ACC-2', 200);",
        )
        .unwrap();

        let res = conn
            .execute_query("SELECT id, code, balance FROM accounts ORDER BY id")
            .unwrap();
        let mut session = TableEditSession::new("accounts", vec!["id".into()], res);
        // Edit 1 is valid; Edit 2 violates UNIQUE(code) — entire transaction must roll back.
        session
            .stage_cell_edit(0, "balance", CellValue::Int(999))
            .unwrap();
        session
            .stage_cell_edit(1, "code", CellValue::Text("ACC-1".into()))
            .unwrap();

        assert!(conn.apply_table_edits(&mut session).is_err());
        assert!(session.has_pending_changes());

        // Row 1 must still have original balance 100 (atomic rollback verified).
        let after = conn
            .execute_query("SELECT balance FROM accounts WHERE id = 1")
            .unwrap();
        assert_eq!(after.rows[0][0], CellValue::Int(100));

        drop(conn);
        let _ = fs::remove_dir_all(&dir);

        // Dollar-quoted strings and nested block comments in SQL splitter
        let pg_script = "/* outer /* ; */ still comment */ CREATE FUNCTION f() RETURNS int AS $$ BEGIN RETURN 1; END; $$ LANGUAGE plpgsql; SELECT 42;";
        let spans = split_sql_statements(pg_script);
        assert_eq!(spans.len(), 2);
        assert!(spans[0].sql.contains("$$ BEGIN RETURN 1; END; $$"));
        assert_eq!(spans[1].sql, "SELECT 42");

        // SSH tunnel command builder + CLI output parsers
        let mut pg_cfg = ConnectionConfig::network(
            "prod-pg",
            "Prod PG",
            DbEngineKind::Postgres,
            "10.0.0.15",
            Some(5432),
            Some("core".into()),
            Some("readonly".into()),
            Some("keyring:glcode/prod-pg".into()),
        );
        let mut tunnel = SshTunnelConfig::new("bastion.example.com", "ops");
        tunnel.local_bind_port = Some(15432);
        tunnel.identity_file = Some("/home/ops/.ssh/id_ed25519".into());
        pg_cfg.ssh_tunnel = Some(tunnel);

        let ssh_cmd = build_ssh_tunnel_command(&pg_cfg).unwrap();
        assert_eq!(ssh_cmd.program, "ssh");
        assert!(ssh_cmd
            .args
            .contains(&"127.0.0.1:15432:10.0.0.15:5432".to_string()));
        assert!(ssh_cmd
            .args
            .contains(&"ops@bastion.example.com".to_string()));

        let pg_res = PostgresCliAdapter::parse_csv_output(
            "SELECT id, name FROM t",
            "id,name\n1,\"Alice, Inc.\"\n2,\n",
            5,
        );
        assert_eq!(pg_res.rows.len(), 2);
        assert_eq!(pg_res.rows[0][1], CellValue::Text("Alice, Inc.".into()));
        assert_eq!(pg_res.rows[1][1], CellValue::Null);

        let my_res = MySqlCliAdapter::parse_xml_output(
            "SELECT id, note FROM t",
            "<resultset statement=\"SELECT id, note FROM t\" \
             xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\">\n\
             <row><field name=\"id\">1</field><field name=\"note\">hello</field></row>\n\
             <row><field name=\"id\">2</field><field name=\"note\" xsi:nil=\"true\" /></row>\n\
             <row><field name=\"id\">3</field><field name=\"note\">NULL</field></row>\n\
             </resultset>\n",
            3,
        );
        assert_eq!(my_res.rows[0][0], CellValue::Int(1));
        assert_eq!(my_res.rows[1][1], CellValue::Null);
        assert_eq!(my_res.rows[2][1], CellValue::Text("NULL".into()));

        // RFC 4180 CSV export quoting check
        let csv_out = export_csv(&pg_res);
        assert!(csv_out.contains("1,\"Alice, Inc.\""));
    }

    #[test]
    fn datasource_persistence_test_connection_and_sample_schema() {
        let dir = create_temp_dir("persist_ds");
        let (parsed, pw) = parse_user_connection_url(
            "postgres://admin:secret99@db.local:5432/shop?sslmode=require",
        )
        .unwrap();
        assert_eq!(parsed.engine, DbEngineKind::Postgres);
        assert_eq!(parsed.host.as_deref(), Some("db.local"));
        assert_eq!(parsed.port, Some(5432));
        assert_eq!(parsed.database.as_deref(), Some("shop"));
        assert_eq!(parsed.username.as_deref(), Some("admin"));
        assert_eq!(parsed.ssl_mode, SslMode::Require);
        assert_eq!(pw.as_deref(), Some("secret99"));
        assert!(parsed.password_secret_key.is_none());

        save_datasources(&dir, std::slice::from_ref(&parsed)).unwrap();
        let raw_file = fs::read_to_string(dir.join(".glcode/datasources.json")).unwrap();
        assert!(
            !raw_file.contains("secret99"),
            "plaintext password must never be persisted"
        );
        let loaded = load_saved_datasources(&dir);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].host, parsed.host);

        let mut mgr = DatabaseManager::new();
        mgr.add_connection(ConnectionConfig::sqlite_memory("sample", "Sample DB"));
        let test = mgr.test_connection("sample").unwrap();
        assert!(test.server_info.starts_with("SQLite"));
        assert!(mgr.is_connected("sample"));

        let schema = mgr.seed_sample_sqlite("sample").unwrap();
        assert_eq!(schema.tables.len(), 3);
        assert_eq!(schema.views.len(), 1);
        let er = schema.to_er_diagram();
        assert_eq!(er.edges.len(), 2);

        mgr.disconnect("sample");
        assert!(!mgr.is_connected("sample"));
        assert!(!probe_db_drivers().is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mysql_and_mariadb_dialect_quoting_ddl_dml_and_xml_output() {
        assert_eq!(
            quote_ident_for(DbEngineKind::MariaDb, "campaign"),
            "`campaign`"
        );
        assert_eq!(quote_ident_for(DbEngineKind::MySql, "a`b"), "`a``b`");
        assert_eq!(
            quote_ident_for(DbEngineKind::Postgres, "campaign"),
            "\"campaign\""
        );
        assert_eq!(
            qualified_table_ident(DbEngineKind::MariaDb, "player", "campaign"),
            "`player`.`campaign`"
        );
        assert_eq!(
            qualified_table_ident(DbEngineKind::Sqlite, "main", "campaign"),
            "\"campaign\""
        );

        let qr = QueryResult {
            columns: vec!["id".into(), "title".into()],
            rows: vec![vec![CellValue::Int(7), CellValue::Text("Summer".into())]],
            affected_rows: 0,
            elapsed_ms: 1,
            sql: String::new(),
        };
        let mut sess = TableEditSession::new("campaign", vec!["id".into()], qr.clone())
            .with_schema("player")
            .with_engine(DbEngineKind::MariaDb);
        sess.stage_cell_edit(0, "title", CellValue::Text("Autumn".into()))
            .unwrap();
        let dml = sess.preview_sql().unwrap();
        assert!(
            dml.contains("UPDATE `player`.`campaign` SET `title` = 'Autumn' WHERE `id` = 7;"),
            "unexpected MariaDB DML: {dml}"
        );

        let ins = export_sql_inserts_for("campaign", &qr, DbEngineKind::MariaDb);
        assert!(ins.contains("INSERT INTO `campaign` (`id`, `title`) VALUES (7, 'Summer');"));

        let table = TableSchema {
            schema: "player".into(),
            name: "campaign".into(),
            columns: vec![ColumnSchema {
                name: "id".into(),
                data_type: "int(11)".into(),
                nullable: false,
                default_value: None,
                is_primary_key: true,
                is_auto_increment: true,
                comment: None,
            }],
            primary_key: vec!["id".into()],
            foreign_keys: vec![],
            indexes: vec![],
            ddl: None,
        };
        let ddl = generate_ddl_for(&table, DbEngineKind::MariaDb);
        assert!(ddl.contains("CREATE TABLE `player`.`campaign`"));
        assert!(ddl.contains("`id` int(11) PRIMARY KEY AUTO_INCREMENT"));

        // Verify mysql --xml output: multiline / tab cells verbatim, SQL NULL
        // marked with xsi:nil, and the texts `\N` and `NULL` kept as text.
        let parsed = MySqlCliAdapter::parse_xml_output(
            "SELECT id, body FROM notes",
            "<resultset statement=\"SELECT id, body FROM notes\" \
             xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\">\n\
             <row><field name=\"id\">1</field><field name=\"body\">line1\nline2\tcol\\N</field></row>\n\
             <row><field name=\"id\">2</field><field name=\"body\" xsi:nil=\"true\" /></row>\n\
             <row><field name=\"id\">3</field><field name=\"body\">NULL</field></row>\n\
             </resultset>\n",
            2,
        );
        assert_eq!(parsed.rows.len(), 3);
        assert_eq!(
            parsed.rows[0][1],
            CellValue::Text("line1\nline2\tcol\\N".into())
        );
        assert_eq!(parsed.rows[1][1], CellValue::Null);
        assert_eq!(parsed.rows[2][1], CellValue::Text("NULL".into()));
    }

    #[test]
    fn remembers_and_resolves_db_passwords_in_private_vault_without_leaking_to_project_file() {
        let dir = create_temp_dir("vault");
        let vault_path = dir.join("user-private-db-secrets.json");
        let secret_key = db_secret_key_for(&dir, "pg-prod");
        assert!(secret_key.starts_with("keyring:"));

        save_db_password_at(&vault_path, &secret_key, "s3cr3t-pass!").unwrap();
        assert_eq!(
            load_db_password_at(&vault_path, &secret_key).as_deref(),
            Some("s3cr3t-pass!")
        );

        let cfg = ConnectionConfig::network(
            "pg-prod",
            "Postgres Prod",
            DbEngineKind::Postgres,
            "db.internal",
            Some(5432),
            Some("app".into()),
            Some("admin".into()),
            Some(secret_key.clone()),
        );
        save_datasources(&dir, std::slice::from_ref(&cfg)).unwrap();
        let project_json = fs::read_to_string(dir.join(".glcode/datasources.json")).unwrap();
        assert!(!project_json.contains("s3cr3t-pass!"));
        assert!(project_json.contains(&secret_key));

        let mut mgr = DatabaseManager::new();
        mgr.set_workspace_root(&dir);
        mgr.set_secret_store_path(&vault_path);
        mgr.add_connection(cfg);
        assert!(mgr.has_saved_password("pg-prod"));
        assert_eq!(
            mgr.resolve_secret("pg-prod", &secret_key).as_deref(),
            Some("s3cr3t-pass!")
        );

        delete_db_password_at(&vault_path, &secret_key).unwrap();
        assert!(!mgr.has_saved_password("pg-prod"));
        assert_eq!(load_db_password_at(&vault_path, &secret_key), None);

        let _ = fs::remove_dir_all(&dir);
    }
}
