//! Database schema tree, ER diagram generation, schema diffing, and DDL
//! generation.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

use crate::connection::DbEngineKind;

/// Column metadata inside a table or view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnSchema {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub default_value: Option<String>,
    pub is_primary_key: bool,
    pub is_auto_increment: bool,
    pub comment: Option<String>,
}

/// Foreign key constraint linking `from_table` to `to_table`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForeignKey {
    pub name: Option<String>,
    pub from_table: String,
    pub from_columns: Vec<String>,
    pub to_table: String,
    pub to_columns: Vec<String>,
    pub on_delete: Option<String>,
    pub on_update: Option<String>,
}

/// Index metadata for a table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexSchema {
    pub name: String,
    pub table_name: String,
    pub columns: Vec<String>,
    pub unique: bool,
    pub where_clause: Option<String>,
}

/// Complete table definition including columns, keys, indexes, and optional raw DDL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableSchema {
    pub schema: String,
    pub name: String,
    pub columns: Vec<ColumnSchema>,
    pub primary_key: Vec<String>,
    pub foreign_keys: Vec<ForeignKey>,
    pub indexes: Vec<IndexSchema>,
    pub ddl: Option<String>,
}

impl TableSchema {
    pub fn column(&self, name: &str) -> Option<&ColumnSchema> {
        self.columns
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(name))
    }

    pub fn primary_key_columns(&self) -> Vec<String> {
        if !self.primary_key.is_empty() {
            return self.primary_key.clone();
        }
        self.columns
            .iter()
            .filter(|c| c.is_primary_key)
            .map(|c| c.name.clone())
            .collect()
    }
}

/// View definition inside a database schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewSchema {
    pub schema: String,
    pub name: String,
    pub definition: String,
    pub columns: Vec<ColumnSchema>,
}

/// Hierarchical database schema tree for navigation, SQL completion, diffing,
/// and ER diagram construction.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaTree {
    pub database: String,
    pub schemas: Vec<String>,
    pub tables: Vec<TableSchema>,
    pub views: Vec<ViewSchema>,
}

impl SchemaTree {
    /// Finds a table by `name` or `schema.name`. With a schema qualifier only that schema is
    /// searched; an exact-case match wins over a case-insensitive one.
    pub fn find_table(&self, name: &str) -> Option<&TableSchema> {
        match name.rsplit_once('.') {
            Some((schema, table)) => self.find_table_in(schema, table),
            None => self.find_table_in("", name),
        }
    }

    /// Finds `table` inside `schema` (any schema when `schema` is empty). Tables with the same
    /// name in different schemas (`public.users` vs `audit.users`) are never confused.
    pub fn find_table_in(&self, schema: &str, table: &str) -> Option<&TableSchema> {
        let schema = schema.trim_matches(['"', '`']);
        let table = table.trim_matches(['"', '`']);
        let in_schema = |t: &&TableSchema| schema.is_empty() || t.schema == schema;
        self.tables
            .iter()
            .filter(in_schema)
            .find(|t| t.name == table)
            .or_else(|| {
                self.tables
                    .iter()
                    .filter(in_schema)
                    .find(|t| t.name.eq_ignore_ascii_case(table))
            })
    }

    pub fn find_view(&self, name: &str) -> Option<&ViewSchema> {
        let stripped = name.rsplit('.').next().unwrap_or(name);
        self.views
            .iter()
            .find(|v| v.name.eq_ignore_ascii_case(stripped))
    }

    pub fn table_names(&self) -> Vec<&str> {
        self.tables.iter().map(|t| t.name.as_str()).collect()
    }

    /// Builds an [`ErDiagram`] from all tables and foreign keys in this schema.
    pub fn to_er_diagram(&self) -> ErDiagram {
        build_er_diagram(self)
    }
}

/// Column summary rendered inside an [`ErNode`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErColumn {
    pub name: String,
    pub data_type: String,
    pub is_primary_key: bool,
    pub is_foreign_key: bool,
    pub nullable: bool,
}

/// Table node in an Entity-Relationship diagram.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErNode {
    pub id: String,
    pub schema: String,
    pub table_name: String,
    pub columns: Vec<ErColumn>,
    pub primary_key: Vec<String>,
}

/// Directed foreign-key edge in an Entity-Relationship diagram.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErEdge {
    pub name: Option<String>,
    pub from_table: String,
    pub from_columns: Vec<String>,
    pub to_table: String,
    pub to_columns: Vec<String>,
    pub on_delete: Option<String>,
    pub on_update: Option<String>,
    /// Cardinality label such as `"N:1"` or `"1:1"`.
    pub cardinality: String,
}

/// Entity-Relationship diagram consisting of table nodes and FK edges.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErDiagram {
    pub nodes: Vec<ErNode>,
    pub edges: Vec<ErEdge>,
}

impl ErDiagram {
    /// Renders the ER diagram as a Mermaid `erDiagram` block.
    pub fn to_mermaid(&self) -> String {
        let mut out = String::from("erDiagram\n");
        for node in &self.nodes {
            out.push_str(&format!("    {} {{\n", node.table_name));
            for col in &node.columns {
                let mut tags = Vec::new();
                if col.is_primary_key {
                    tags.push("PK");
                }
                if col.is_foreign_key {
                    tags.push("FK");
                }
                let ty = if col.data_type.is_empty() {
                    "ANY".to_string()
                } else {
                    col.data_type.replace(' ', "_")
                };
                if tags.is_empty() {
                    out.push_str(&format!("        {ty} {}\n", col.name));
                } else {
                    out.push_str(&format!("        {ty} {} {}\n", col.name, tags.join(",")));
                }
            }
            out.push_str("    }\n");
        }
        for edge in &self.edges {
            let connector = if edge.cardinality == "1:1" {
                "||--||"
            } else {
                "}o--||"
            };
            let label = edge.from_columns.join(",");
            out.push_str(&format!(
                "    {} {connector} {} : \"{label}\"\n",
                edge.from_table, edge.to_table
            ));
        }
        out
    }
}

/// Constructs an [`ErDiagram`] from a [`SchemaTree`].
pub fn build_er_diagram(tree: &SchemaTree) -> ErDiagram {
    let mut nodes = Vec::with_capacity(tree.tables.len());
    let mut edges = Vec::new();

    for table in &tree.tables {
        let fk_cols: BTreeSet<String> = table
            .foreign_keys
            .iter()
            .flat_map(|fk| fk.from_columns.iter().map(|c| c.to_ascii_lowercase()))
            .collect();

        let pk_cols = table.primary_key_columns();
        let unique_col_sets: Vec<Vec<String>> = table
            .indexes
            .iter()
            .filter(|i| i.unique)
            .map(|i| i.columns.clone())
            .collect();

        let columns = table
            .columns
            .iter()
            .map(|c| ErColumn {
                name: c.name.clone(),
                data_type: c.data_type.clone(),
                is_primary_key: c.is_primary_key
                    || pk_cols.iter().any(|pk| pk.eq_ignore_ascii_case(&c.name)),
                is_foreign_key: fk_cols.contains(&c.name.to_ascii_lowercase()),
                nullable: c.nullable,
            })
            .collect();

        nodes.push(ErNode {
            id: if table.schema.is_empty() {
                table.name.clone()
            } else {
                format!("{}.{}", table.schema, table.name)
            },
            schema: table.schema.clone(),
            table_name: table.name.clone(),
            columns,
            primary_key: pk_cols.clone(),
        });

        for fk in &table.foreign_keys {
            let is_one_to_one =
                fk.from_columns == pk_cols || unique_col_sets.iter().any(|u| u == &fk.from_columns);
            edges.push(ErEdge {
                name: fk.name.clone(),
                from_table: fk.from_table.clone(),
                from_columns: fk.from_columns.clone(),
                to_table: fk.to_table.clone(),
                to_columns: fk.to_columns.clone(),
                on_delete: fk.on_delete.clone(),
                on_update: fk.on_update.clone(),
                cardinality: if is_one_to_one {
                    "1:1".to_string()
                } else {
                    "N:1".to_string()
                },
            });
        }
    }

    ErDiagram { nodes, edges }
}

/// Difference detected on an existing column.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnModification {
    pub column_name: String,
    pub old_type: String,
    pub new_type: String,
    pub old_nullable: bool,
    pub new_nullable: bool,
    pub old_default: Option<String>,
    pub new_default: Option<String>,
}

/// Per-table structural differences between two schema snapshots.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableDiff {
    pub table_name: String,
    pub added_columns: Vec<ColumnSchema>,
    pub removed_columns: Vec<ColumnSchema>,
    pub modified_columns: Vec<ColumnModification>,
    pub added_foreign_keys: Vec<ForeignKey>,
    pub removed_foreign_keys: Vec<ForeignKey>,
    pub added_indexes: Vec<IndexSchema>,
    pub removed_indexes: Vec<IndexSchema>,
}

impl TableDiff {
    pub fn is_empty(&self) -> bool {
        self.added_columns.is_empty()
            && self.removed_columns.is_empty()
            && self.modified_columns.is_empty()
            && self.added_foreign_keys.is_empty()
            && self.removed_foreign_keys.is_empty()
            && self.added_indexes.is_empty()
            && self.removed_indexes.is_empty()
    }
}

/// Differences between two [`SchemaTree`] snapshots.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaDiff {
    pub added_tables: Vec<TableSchema>,
    pub removed_tables: Vec<TableSchema>,
    pub modified_tables: Vec<TableDiff>,
    pub added_views: Vec<ViewSchema>,
    pub removed_views: Vec<ViewSchema>,
}

impl SchemaDiff {
    pub fn is_empty(&self) -> bool {
        self.added_tables.is_empty()
            && self.removed_tables.is_empty()
            && self.modified_tables.is_empty()
            && self.added_views.is_empty()
            && self.removed_views.is_empty()
    }

    /// Generates best-effort SQL migration statements representing this diff.
    pub fn to_migration_sql(&self) -> Vec<String> {
        let mut stmts = Vec::new();
        for table in &self.added_tables {
            stmts.push(generate_ddl(table));
        }
        for tdiff in &self.modified_tables {
            for col in &tdiff.added_columns {
                stmts.push(format!(
                    "ALTER TABLE {} ADD COLUMN {};",
                    quote_ident(&tdiff.table_name),
                    format_column_def(col, false, DbEngineKind::Sqlite)
                ));
            }
            for col in &tdiff.removed_columns {
                stmts.push(format!(
                    "ALTER TABLE {} DROP COLUMN {};",
                    quote_ident(&tdiff.table_name),
                    quote_ident(&col.name)
                ));
            }
        }
        for table in &self.removed_tables {
            stmts.push(format!("DROP TABLE {};", quote_ident(&table.name)));
        }
        stmts
    }
}

/// Computes structural differences between `old` and `new` database schemas.
pub fn diff_schemas(old: &SchemaTree, new: &SchemaTree) -> SchemaDiff {
    let old_tables: BTreeMap<String, &TableSchema> = old
        .tables
        .iter()
        .map(|t| (t.name.to_ascii_lowercase(), t))
        .collect();
    let new_tables: BTreeMap<String, &TableSchema> = new
        .tables
        .iter()
        .map(|t| (t.name.to_ascii_lowercase(), t))
        .collect();

    let mut diff = SchemaDiff::default();

    for (key, new_t) in &new_tables {
        if let Some(old_t) = old_tables.get(key) {
            let tdiff = diff_table(old_t, new_t);
            if !tdiff.is_empty() {
                diff.modified_tables.push(tdiff);
            }
        } else {
            diff.added_tables.push((*new_t).clone());
        }
    }

    for (key, old_t) in &old_tables {
        if !new_tables.contains_key(key) {
            diff.removed_tables.push((*old_t).clone());
        }
    }

    let old_views: BTreeMap<String, &ViewSchema> = old
        .views
        .iter()
        .map(|v| (v.name.to_ascii_lowercase(), v))
        .collect();
    let new_views: BTreeMap<String, &ViewSchema> = new
        .views
        .iter()
        .map(|v| (v.name.to_ascii_lowercase(), v))
        .collect();

    for (key, v) in &new_views {
        if !old_views.contains_key(key) {
            diff.added_views.push((*v).clone());
        }
    }
    for (key, v) in &old_views {
        if !new_views.contains_key(key) {
            diff.removed_views.push((*v).clone());
        }
    }

    diff
}

fn diff_table(old: &TableSchema, new: &TableSchema) -> TableDiff {
    let old_cols: BTreeMap<String, &ColumnSchema> = old
        .columns
        .iter()
        .map(|c| (c.name.to_ascii_lowercase(), c))
        .collect();
    let new_cols: BTreeMap<String, &ColumnSchema> = new
        .columns
        .iter()
        .map(|c| (c.name.to_ascii_lowercase(), c))
        .collect();

    let mut tdiff = TableDiff {
        table_name: new.name.clone(),
        ..Default::default()
    };

    for (k, new_c) in &new_cols {
        match old_cols.get(k) {
            None => tdiff.added_columns.push((*new_c).clone()),
            Some(old_c) => {
                if !old_c.data_type.eq_ignore_ascii_case(&new_c.data_type)
                    || old_c.nullable != new_c.nullable
                    || old_c.default_value != new_c.default_value
                {
                    tdiff.modified_columns.push(ColumnModification {
                        column_name: new_c.name.clone(),
                        old_type: old_c.data_type.clone(),
                        new_type: new_c.data_type.clone(),
                        old_nullable: old_c.nullable,
                        new_nullable: new_c.nullable,
                        old_default: old_c.default_value.clone(),
                        new_default: new_c.default_value.clone(),
                    });
                }
            }
        }
    }

    for (k, old_c) in &old_cols {
        if !new_cols.contains_key(k) {
            tdiff.removed_columns.push((*old_c).clone());
        }
    }

    for fk in &new.foreign_keys {
        if !old.foreign_keys.contains(fk) {
            tdiff.added_foreign_keys.push(fk.clone());
        }
    }
    for fk in &old.foreign_keys {
        if !new.foreign_keys.contains(fk) {
            tdiff.removed_foreign_keys.push(fk.clone());
        }
    }

    for idx in &new.indexes {
        if !old.indexes.contains(idx) {
            tdiff.added_indexes.push(idx.clone());
        }
    }
    for idx in &old.indexes {
        if !new.indexes.contains(idx) {
            tdiff.removed_indexes.push(idx.clone());
        }
    }

    tdiff
}

/// Generates clean SQL DDL (`CREATE TABLE` and `CREATE INDEX`) for a [`TableSchema`]
/// using standard double-quoted identifiers (SQLite / PostgreSQL).
pub fn generate_ddl(table: &TableSchema) -> String {
    generate_ddl_for(table, DbEngineKind::Sqlite)
}

/// Generates clean dialect-aware SQL DDL (`CREATE TABLE` and `CREATE INDEX`) for a [`TableSchema`].
/// Uses backticks and `AUTO_INCREMENT` for MySQL / MariaDB, and double quotes otherwise.
pub fn generate_ddl_for(table: &TableSchema, engine: DbEngineKind) -> String {
    let pk_cols = table.primary_key_columns();
    let inline_single_pk = pk_cols.len() == 1;
    let q = |ident: &str| quote_ident_for(engine, ident);

    let mut lines: Vec<String> = Vec::new();
    for col in &table.columns {
        let is_inline_pk = inline_single_pk
            && pk_cols
                .first()
                .map(|pk| pk.eq_ignore_ascii_case(&col.name))
                .unwrap_or(false);
        lines.push(format!(
            "    {}",
            format_column_def(col, is_inline_pk, engine)
        ));
    }

    if pk_cols.len() > 1 {
        let quoted: Vec<String> = pk_cols.iter().map(|c| q(c)).collect();
        lines.push(format!("    PRIMARY KEY ({})", quoted.join(", ")));
    }

    for fk in &table.foreign_keys {
        let from_cols: Vec<String> = fk.from_columns.iter().map(|c| q(c)).collect();
        let to_cols: Vec<String> = fk.to_columns.iter().map(|c| q(c)).collect();
        let mut clause = String::from("    ");
        if let Some(name) = &fk.name {
            clause.push_str(&format!("CONSTRAINT {} ", q(name)));
        }
        clause.push_str(&format!(
            "FOREIGN KEY ({}) REFERENCES {} ({})",
            from_cols.join(", "),
            q(&fk.to_table),
            to_cols.join(", ")
        ));
        if let Some(on_del) = &fk.on_delete {
            if !on_del.eq_ignore_ascii_case("NO ACTION") {
                clause.push_str(&format!(" ON DELETE {on_del}"));
            }
        }
        if let Some(on_upd) = &fk.on_update {
            if !on_upd.eq_ignore_ascii_case("NO ACTION") {
                clause.push_str(&format!(" ON UPDATE {on_upd}"));
            }
        }
        lines.push(clause);
    }

    let table_ident = qualified_table_ident(engine, &table.schema, &table.name);

    let mut ddl = format!("CREATE TABLE {table_ident} (\n{}\n);", lines.join(",\n"));

    for idx in &table.indexes {
        if idx.name.starts_with("sqlite_autoindex_") {
            continue;
        }
        let unique = if idx.unique { "UNIQUE " } else { "" };
        let cols: Vec<String> = idx.columns.iter().map(|c| q(c)).collect();
        ddl.push_str(&format!(
            "\nCREATE {unique}INDEX {} ON {} ({})",
            q(&idx.name),
            table_ident,
            cols.join(", ")
        ));
        if let Some(where_clause) = &idx.where_clause {
            ddl.push_str(&format!(" WHERE {where_clause}"));
        }
        ddl.push(';');
    }

    ddl
}

fn format_column_def(col: &ColumnSchema, inline_pk: bool, engine: DbEngineKind) -> String {
    let mut parts = vec![quote_ident_for(engine, &col.name)];
    if !col.data_type.is_empty() {
        parts.push(col.data_type.clone());
    }
    if inline_pk {
        parts.push("PRIMARY KEY".to_string());
        if col.is_auto_increment {
            let kw = if matches!(engine, DbEngineKind::MySql | DbEngineKind::MariaDb) {
                "AUTO_INCREMENT"
            } else {
                "AUTOINCREMENT"
            };
            parts.push(kw.to_string());
        }
    }
    if !col.nullable && !inline_pk {
        parts.push("NOT NULL".to_string());
    }
    if let Some(def) = &col.default_value {
        parts.push(format!("DEFAULT {def}"));
    }
    parts.join(" ")
}

/// Quotes an SQL identifier according to the target database dialect:
/// backticks for MySQL/MariaDB, double quotes for PostgreSQL/SQLite.
pub fn quote_ident_for(engine: DbEngineKind, ident: &str) -> String {
    match engine {
        DbEngineKind::MySql | DbEngineKind::MariaDb => {
            format!("`{}`", ident.replace('`', "``"))
        }
        _ => format!("\"{}\"", ident.replace('"', "\"\"")),
    }
}

/// Formats an optionally schema-qualified table identifier for `engine`.
pub fn qualified_table_ident(engine: DbEngineKind, schema: &str, table: &str) -> String {
    if schema.is_empty() || schema == "main" {
        quote_ident_for(engine, table)
    } else {
        format!(
            "{}.{}",
            quote_ident_for(engine, schema),
            quote_ident_for(engine, table)
        )
    }
}

pub(crate) fn quote_ident(ident: &str) -> String {
    quote_ident_for(DbEngineKind::Sqlite, ident)
}
