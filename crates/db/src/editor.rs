//! Tabular query results, transactional table data editor with sorting,
//! filtering, pending edits, SQL preview, and CSV/JSON/SQL exporters
//!.

use crate::connection::DbEngineKind;
use crate::error::{DbError, DbResult};
use crate::schema::{qualified_table_ident, quote_ident_for};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::cmp::Ordering;
use std::collections::BTreeMap;

/// Typed value inside a database result cell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum CellValue {
    Null,
    Int(i64),
    Float(f64),
    Text(String),
    Blob(Vec<u8>),
}

impl CellValue {
    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    pub fn to_display_string(&self) -> String {
        match self {
            Self::Null => "NULL".to_string(),
            Self::Int(v) => v.to_string(),
            Self::Float(v) => v.to_string(),
            Self::Text(s) => s.clone(),
            Self::Blob(bytes) => format!("0x{}", encode_hex(bytes)),
        }
    }

    /// SQL literal in standard-SQL / SQLite syntax. Prefer [`Self::to_sql_literal_for`].
    pub fn to_sql_literal(&self) -> String {
        self.to_sql_literal_for(DbEngineKind::Sqlite)
    }

    /// SQL literal for `engine`.
    ///
    /// MySQL/MariaDB treat `\` as an escape character inside string literals (default
    /// `sql_mode`), so a value like `C:\temp\` must be written as `'C:\\temp\\'`; with only
    /// `'` doubled the literal would end early or change meaning (and could inject SQL).
    /// PostgreSQL byte strings use the `bytea` hex form.
    pub fn to_sql_literal_for(&self, engine: DbEngineKind) -> String {
        match (self, engine) {
            (Self::Text(s), DbEngineKind::MySql | DbEngineKind::MariaDb) => {
                let mut out = String::with_capacity(s.len() + 2);
                out.push('\'');
                for ch in s.chars() {
                    match ch {
                        '\\' => out.push_str("\\\\"),
                        '\'' => out.push_str("\\'"),
                        '\0' => out.push_str("\\0"),
                        '\n' => out.push_str("\\n"),
                        '\r' => out.push_str("\\r"),
                        '\u{1a}' => out.push_str("\\Z"),
                        c => out.push(c),
                    }
                }
                out.push('\'');
                out
            }
            (Self::Blob(bytes), DbEngineKind::Postgres) => {
                format!("'\\x{}'::bytea", encode_hex(bytes))
            }
            _ => self.standard_sql_literal(),
        }
    }

    fn standard_sql_literal(&self) -> String {
        match self {
            Self::Null => "NULL".to_string(),
            Self::Int(v) => v.to_string(),
            Self::Float(v) => {
                if v.is_finite() {
                    v.to_string()
                } else {
                    "NULL".to_string()
                }
            }
            Self::Text(s) => format!("'{}'", s.replace('\'', "''")),
            Self::Blob(bytes) => format!("X'{}'", encode_hex(bytes)),
        }
    }

    pub fn to_json_value(&self) -> Value {
        match self {
            Self::Null => Value::Null,
            Self::Int(v) => Value::from(*v),
            Self::Float(v) => serde_json::Number::from_f64(*v)
                .map(Value::Number)
                .unwrap_or(Value::Null),
            Self::Text(s) => Value::String(s.clone()),
            Self::Blob(bytes) => Value::String(format!("0x{}", encode_hex(bytes))),
        }
    }

    pub fn cmp_values(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Null, Self::Null) => Ordering::Equal,
            (Self::Null, _) => Ordering::Less,
            (_, Self::Null) => Ordering::Greater,
            (Self::Int(a), Self::Int(b)) => a.cmp(b),
            (Self::Float(a), Self::Float(b)) => a.total_cmp(b),
            (Self::Int(a), Self::Float(b)) => (*a as f64).total_cmp(b),
            (Self::Float(a), Self::Int(b)) => a.total_cmp(&(*b as f64)),
            (Self::Text(a), Self::Text(b)) => a.cmp(b),
            (Self::Blob(a), Self::Blob(b)) => a.cmp(b),
            _ => self.to_display_string().cmp(&other.to_display_string()),
        }
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push_str(&format!("{b:02X}"));
    }
    out
}

/// Bytes of an even-length string of hex digits, `None` for anything else.
pub(crate) fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok())
        .collect()
}

/// Whether a column of `data_type` holds bytes (`BINARY`, `VARBINARY`, `BLOB` in any size).
/// The table editor shows such values as `0x…` hex and takes them back in the same form.
pub fn is_binary_type(data_type: &str) -> bool {
    let ty = data_type.trim().to_ascii_lowercase();
    let base = ty.split(['(', ' ']).next().unwrap_or_default();
    matches!(
        base,
        "binary" | "varbinary" | "blob" | "tinyblob" | "mediumblob" | "longblob"
    )
}

/// Whether a column of `data_type` is a MySQL/MariaDB `BIT(N)`. PostgreSQL reports its `bit`
/// types without a length, and takes bit strings, not numbers.
pub(crate) fn is_mysql_bit_type(data_type: &str) -> bool {
    data_type.trim().to_ascii_lowercase().starts_with("bit(")
}

/// Tabular output of an executed SQL statement.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<CellValue>>,
    pub affected_rows: u64,
    pub elapsed_ms: u64,
    pub sql: String,
}

impl QueryResult {
    pub fn column_index(&self, name: &str) -> Option<usize> {
        self.columns
            .iter()
            .position(|c| c.eq_ignore_ascii_case(name))
    }
}

/// Sort direction for [`TableEditSession`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SortDirection {
    Ascending,
    Descending,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SortSpec {
    pub column: String,
    pub direction: SortDirection,
}

/// Filter operator applied to table rows in [`TableEditSession`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FilterOp {
    Contains,
    Equals,
    NotEquals,
    GreaterThan,
    LessThan,
    IsNull,
    IsNotNull,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowFilter {
    pub column: String,
    pub op: FilterOp,
    pub value: Option<String>,
}

/// A staged modification to a single cell awaiting transactional commit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingCellEdit {
    pub row_index: usize,
    pub column_index: usize,
    pub column_name: String,
    pub old_value: CellValue,
    pub new_value: CellValue,
    pub primary_key_values: Vec<(String, CellValue)>,
}

fn default_engine() -> DbEngineKind {
    DbEngineKind::Sqlite
}

/// Interactive table editor session supporting sorting, row filtering, pending
/// cell edits/inserts/deletes, and transactional SQL preview.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TableEditSession {
    pub table_name: String,
    pub schema_name: Option<String>,
    #[serde(default = "default_engine")]
    pub engine: DbEngineKind,
    pub primary_key_columns: Vec<String>,
    pub result: QueryResult,
    pub sort: Option<SortSpec>,
    pub filters: Vec<RowFilter>,
    pub pending_edits: Vec<PendingCellEdit>,
    /// New rows, a value per column. `None` leaves the column to its default: it is left out
    /// of the `INSERT`, so a `serial`/identity or `AUTO_INCREMENT` key, `DEFAULT now()` and the
    /// like apply, which an explicit NULL would override.
    pub pending_inserts: Vec<Vec<Option<CellValue>>>,
    pub pending_deletes: Vec<usize>,
}

impl TableEditSession {
    pub fn new(
        table_name: impl Into<String>,
        primary_key_columns: Vec<String>,
        result: QueryResult,
    ) -> Self {
        Self {
            table_name: table_name.into(),
            schema_name: None,
            engine: DbEngineKind::Sqlite,
            primary_key_columns,
            result,
            sort: None,
            filters: Vec::new(),
            pending_edits: Vec::new(),
            pending_inserts: Vec::new(),
            pending_deletes: Vec::new(),
        }
    }

    pub fn with_schema(mut self, schema: impl Into<String>) -> Self {
        self.schema_name = Some(schema.into());
        self
    }

    pub fn with_engine(mut self, engine: DbEngineKind) -> Self {
        self.engine = engine;
        self
    }

    pub fn set_sort(&mut self, column: impl Into<String>, direction: SortDirection) {
        self.sort = Some(SortSpec {
            column: column.into(),
            direction,
        });
    }

    pub fn clear_sort(&mut self) {
        self.sort = None;
    }

    pub fn add_filter(&mut self, filter: RowFilter) {
        self.filters.push(filter);
    }

    pub fn clear_filters(&mut self) {
        self.filters.clear();
    }

    /// Stages a cell edit on `row_index` (referring to the original row index in `self.result`).
    pub fn stage_cell_edit(
        &mut self,
        row_index: usize,
        column_name: &str,
        new_value: CellValue,
    ) -> DbResult<()> {
        let row =
            self.result.rows.get(row_index).ok_or_else(|| {
                DbError::EditError(format!("row index {row_index} out of bounds"))
            })?;
        let col_idx = self.result.column_index(column_name).ok_or_else(|| {
            DbError::EditError(format!("column '{column_name}' not found in result set"))
        })?;
        let old_value = row[col_idx].clone();
        let canonical_col = self.result.columns[col_idx].clone();

        // Remove any prior pending edit for the exact same cell.
        self.pending_edits
            .retain(|e| !(e.row_index == row_index && e.column_index == col_idx));

        // If edited back to the original value, no pending edit remains.
        if old_value == new_value {
            return Ok(());
        }

        let pk_values = self.extract_row_key(row)?;
        self.pending_edits.push(PendingCellEdit {
            row_index,
            column_index: col_idx,
            column_name: canonical_col,
            old_value,
            new_value,
            primary_key_values: pk_values,
        });
        Ok(())
    }

    /// Stages a new row insertion.
    pub fn stage_insert(&mut self, values: Vec<Option<CellValue>>) -> DbResult<()> {
        if values.len() != self.result.columns.len() {
            return Err(DbError::EditError(format!(
                "insert row has {} values but table has {} columns",
                values.len(),
                self.result.columns.len()
            )));
        }
        self.pending_inserts.push(values);
        Ok(())
    }

    /// Stages deletion of an existing row by original row index.
    pub fn stage_delete(&mut self, row_index: usize) -> DbResult<()> {
        if row_index >= self.result.rows.len() {
            return Err(DbError::EditError(format!(
                "row index {row_index} out of bounds"
            )));
        }
        if !self.pending_deletes.contains(&row_index) {
            self.pending_deletes.push(row_index);
        }
        Ok(())
    }

    pub fn has_pending_changes(&self) -> bool {
        !self.pending_edits.is_empty()
            || !self.pending_inserts.is_empty()
            || !self.pending_deletes.is_empty()
    }

    pub fn discard_changes(&mut self) {
        self.pending_edits.clear();
        self.pending_inserts.clear();
        self.pending_deletes.clear();
    }

    /// Returns rows with pending edits overlaid, pending deletes hidden, and
    /// active filters + sort applied. Each item is `(original_row_index, row_cells)`.
    pub fn visible_rows(&self) -> Vec<(usize, Vec<CellValue>)> {
        let mut rows: Vec<(usize, Vec<CellValue>)> = self
            .result
            .rows
            .iter()
            .enumerate()
            .filter(|(idx, _)| !self.pending_deletes.contains(idx))
            .map(|(idx, r)| {
                let mut cloned = r.clone();
                for edit in self.pending_edits.iter().filter(|e| e.row_index == idx) {
                    if let Some(cell) = cloned.get_mut(edit.column_index) {
                        *cell = edit.new_value.clone();
                    }
                }
                (idx, cloned)
            })
            .filter(|(_, row)| self.matches_filters(row))
            .collect();

        if let Some(sort) = &self.sort {
            if let Some(col_idx) = self.result.column_index(&sort.column) {
                rows.sort_by(|(_, a), (_, b)| {
                    let ord = a[col_idx].cmp_values(&b[col_idx]);
                    match sort.direction {
                        SortDirection::Ascending => ord,
                        SortDirection::Descending => ord.reverse(),
                    }
                });
            }
        }

        rows
    }

    fn matches_filters(&self, row: &[CellValue]) -> bool {
        for f in &self.filters {
            let Some(col_idx) = self.result.column_index(&f.column) else {
                continue;
            };
            let cell = &row[col_idx];
            let matched = match f.op {
                FilterOp::IsNull => cell.is_null(),
                FilterOp::IsNotNull => !cell.is_null(),
                FilterOp::Contains => {
                    let needle = f.value.as_deref().unwrap_or("").to_ascii_lowercase();
                    !cell.is_null()
                        && cell
                            .to_display_string()
                            .to_ascii_lowercase()
                            .contains(&needle)
                }
                FilterOp::Equals => {
                    let target = f.value.as_deref().unwrap_or("");
                    !cell.is_null() && cell.to_display_string() == target
                }
                FilterOp::NotEquals => {
                    let target = f.value.as_deref().unwrap_or("");
                    cell.is_null() || cell.to_display_string() != target
                }
                FilterOp::GreaterThan => compare_cell_to_filter(cell, f.value.as_deref())
                    .map(|o| o == Ordering::Greater)
                    .unwrap_or(false),
                FilterOp::LessThan => compare_cell_to_filter(cell, f.value.as_deref())
                    .map(|o| o == Ordering::Less)
                    .unwrap_or(false),
            };
            if !matched {
                return false;
            }
        }
        true
    }

    fn extract_row_key(&self, row: &[CellValue]) -> DbResult<Vec<(String, CellValue)>> {
        if !self.primary_key_columns.is_empty() {
            let mut pairs = Vec::with_capacity(self.primary_key_columns.len());
            for pk in &self.primary_key_columns {
                let idx = self.result.column_index(pk).ok_or_else(|| {
                    DbError::EditError(format!("primary key column '{pk}' missing from result set"))
                })?;
                pairs.push((self.result.columns[idx].clone(), row[idx].clone()));
            }
            return Ok(pairs);
        }

        // Fallback when no explicit PK was declared: match all original column values.
        Ok(self
            .result
            .columns
            .iter()
            .zip(row.iter())
            .map(|(c, v)| (c.clone(), v.clone()))
            .collect())
    }

    fn qualified_table_name(&self) -> String {
        qualified_table_ident(
            self.engine,
            self.schema_name.as_deref().unwrap_or(""),
            &self.table_name,
        )
    }

    /// Generates the individual DML statements (`UPDATE`, `INSERT`, `DELETE`)
    /// for all pending changes without the surrounding transaction wrapper.
    pub fn build_dml_statements(&self) -> DbResult<Vec<String>> {
        Ok(self.build_dml_plan()?.into_iter().map(|d| d.sql).collect())
    }

    /// Like [`Self::build_dml_statements`], but tells which statements target exactly one
    /// existing row (row `UPDATE`/`DELETE` by key), so the executor can verify that the row
    /// still exists and was not matched more than once.
    pub fn build_dml_plan(&self) -> DbResult<Vec<DmlStatement>> {
        let table = self.qualified_table_name();
        let engine = self.engine;
        let mut stmts = Vec::new();

        // Group updates per row for concise, atomic row updates.
        let mut edits_by_row: BTreeMap<usize, Vec<&PendingCellEdit>> = BTreeMap::new();
        for edit in &self.pending_edits {
            if !self.pending_deletes.contains(&edit.row_index) {
                edits_by_row.entry(edit.row_index).or_default().push(edit);
            }
        }

        for (_row_idx, edits) in edits_by_row {
            let set_clauses: Vec<String> = edits
                .iter()
                .map(|e| {
                    format!(
                        "{} = {}",
                        quote_ident_for(engine, &e.column_name),
                        e.new_value.to_sql_literal_for(engine)
                    )
                })
                .collect();
            let where_clause = format_where_clause(engine, &edits[0].primary_key_values);
            stmts.push(DmlStatement {
                sql: format!(
                    "UPDATE {table} SET {} WHERE {where_clause};",
                    set_clauses.join(", ")
                ),
                single_row: SingleRow::Update,
                where_clause: Some(where_clause),
            });
        }

        for row in &self.pending_inserts {
            let (cols, vals): (Vec<String>, Vec<String>) = self
                .result
                .columns
                .iter()
                .zip(row)
                .filter_map(|(c, v)| {
                    let v = v.as_ref()?;
                    Some((quote_ident_for(engine, c), v.to_sql_literal_for(engine)))
                })
                .unzip();
            let sql = if !cols.is_empty() {
                format!(
                    "INSERT INTO {table} ({}) VALUES ({});",
                    cols.join(", "),
                    vals.join(", ")
                )
            } else if matches!(engine, DbEngineKind::MySql | DbEngineKind::MariaDb) {
                format!("INSERT INTO {table} () VALUES ();")
            } else {
                format!("INSERT INTO {table} DEFAULT VALUES;")
            };
            stmts.push(DmlStatement {
                sql,
                single_row: SingleRow::No,
                where_clause: None,
            });
        }

        for &row_idx in &self.pending_deletes {
            let row = self.result.rows.get(row_idx).ok_or_else(|| {
                DbError::EditError(format!("deleted row index {row_idx} out of bounds"))
            })?;
            let key = self.extract_row_key(row)?;
            let where_clause = format_where_clause(engine, &key);
            stmts.push(DmlStatement {
                sql: format!("DELETE FROM {table} WHERE {where_clause};"),
                single_row: SingleRow::Delete,
                where_clause: Some(where_clause),
            });
        }

        Ok(stmts)
    }

    /// One transaction script for network engines that fails (and rolls back everything) when
    /// a row `UPDATE`/`DELETE` does not hit exactly one row — the row was changed or deleted
    /// concurrently, or the key matched several rows. On MySQL/MariaDB the failure shows up
    /// as `MYSQL_ROW_CHECK_ERROR`.
    pub fn checked_script(&self) -> DbResult<String> {
        let plan = self.build_dml_plan()?;
        if plan.is_empty() {
            return Ok(String::new());
        }
        let mut out = String::new();
        match self.engine {
            DbEngineKind::Postgres => {
                out.push_str("DO $glcode$\nDECLARE n bigint;\nBEGIN\n");
                for (i, d) in plan.iter().enumerate() {
                    out.push_str(&d.sql);
                    out.push('\n');
                    if d.single_row != SingleRow::No {
                        out.push_str(&format!(
                            "GET DIAGNOSTICS n = ROW_COUNT;\nIF n <> 1 THEN RAISE EXCEPTION \
                             'GLCode: statement {} affected % rows instead of 1 (row changed or \
                             deleted meanwhile); nothing was saved', n; END IF;\n",
                            i + 1
                        ));
                    }
                }
                out.push_str("END\n$glcode$;");
            }
            DbEngineKind::MySql | DbEngineKind::MariaDb => {
                // `(SELECT 1 UNION SELECT 2)` as a scalar raises "Subquery returns more than
                // 1 row" (`MYSQL_ROW_CHECK_ERROR`), which stops the mysql client; the open
                // transaction is rolled back on disconnect. MySQL's ROW_COUNT() counts
                // *changed* rows, so an UPDATE that rewrites a value with itself reports 0,
                // just like an UPDATE of a row deleted meanwhile: the row is counted and
                // locked before the UPDATE instead.
                let table = self.qualified_table_name();
                out.push_str("START TRANSACTION;\n");
                for d in &plan {
                    if let (SingleRow::Update, Some(cond)) = (d.single_row, &d.where_clause) {
                        out.push_str(&format!(
                            "SELECT IF(COUNT(*) = 1, 1, (SELECT 1 UNION SELECT 2)) AS \
                             glcode_row_check FROM {table} WHERE {cond} FOR UPDATE;\n"
                        ));
                    }
                    out.push_str(&d.sql);
                    out.push('\n');
                    let ok = match d.single_row {
                        SingleRow::Update => "ROW_COUNT() <= 1",
                        SingleRow::Delete => "ROW_COUNT() = 1",
                        SingleRow::No => continue,
                    };
                    out.push_str(&format!(
                        "SELECT IF({ok}, 1, (SELECT 1 UNION SELECT 2)) AS glcode_row_check;\n"
                    ));
                }
                out.push_str("COMMIT;");
            }
            _ => {
                out.push_str("BEGIN;\n");
                for d in &plan {
                    out.push_str(&d.sql);
                    out.push('\n');
                }
                out.push_str("COMMIT;");
            }
        }
        Ok(out)
    }

    /// Generates a transactional SQL script preview (`BEGIN; ... COMMIT;`) for
    /// all pending cell edits, inserts, and deletes.
    pub fn preview_sql(&self) -> DbResult<String> {
        let dml = self.build_dml_statements()?;
        if dml.is_empty() {
            return Ok(String::new());
        }
        let mut out = String::from("BEGIN;\n");
        for stmt in dml {
            out.push_str(&stmt);
            out.push('\n');
        }
        out.push_str("COMMIT;");
        Ok(out)
    }

    /// Commits staged edits into the in-memory `self.result` buffer after the
    /// underlying database transaction succeeds.
    pub fn commit_local(&mut self) {
        for edit in &self.pending_edits {
            if let Some(row) = self.result.rows.get_mut(edit.row_index) {
                if let Some(cell) = row.get_mut(edit.column_index) {
                    *cell = edit.new_value.clone();
                }
            }
        }

        let mut deletes = self.pending_deletes.clone();
        deletes.sort_unstable();
        deletes.dedup();
        for idx in deletes.into_iter().rev() {
            if idx < self.result.rows.len() {
                self.result.rows.remove(idx);
            }
        }

        // The database chose the defaulted values; the table is reloaded after a commit.
        for row in self.pending_inserts.drain(..) {
            let row = row.into_iter().map(|v| v.unwrap_or(CellValue::Null));
            self.result.rows.push(row.collect());
        }

        self.pending_edits.clear();
        self.pending_deletes.clear();
    }
}

/// Whether a generated DML statement must affect exactly one existing row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SingleRow {
    No,
    Update,
    Delete,
}

/// A generated DML statement of a [`TableEditSession`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DmlStatement {
    pub sql: String,
    pub single_row: SingleRow,
    /// The `WHERE` condition that selects the row of a row `UPDATE`/`DELETE`.
    pub where_clause: Option<String>,
}

/// How the mysql client reports a failed row check of [`TableEditSession::checked_script`]:
/// the scalar subquery `(SELECT 1 UNION SELECT 2)` raises `ER_SUBQUERY_NO_1_ROW`.
pub(crate) const MYSQL_ROW_CHECK_ERROR: &str = "ERROR 1242 (21000)";

fn format_where_clause(engine: DbEngineKind, keys: &[(String, CellValue)]) -> String {
    keys.iter()
        .map(|(col, val)| match val {
            CellValue::Null => format!("{} IS NULL", quote_ident_for(engine, col)),
            _ => format!(
                "{} = {}",
                quote_ident_for(engine, col),
                val.to_sql_literal_for(engine)
            ),
        })
        .collect::<Vec<_>>()
        .join(" AND ")
}

fn compare_cell_to_filter(cell: &CellValue, target: Option<&str>) -> Option<Ordering> {
    let target = target?;
    match cell {
        CellValue::Null => None,
        CellValue::Int(v) => {
            if let Ok(t) = target.parse::<i64>() {
                Some(v.cmp(&t))
            } else if let Ok(t) = target.parse::<f64>() {
                Some((*v as f64).total_cmp(&t))
            } else {
                Some(v.to_string().as_str().cmp(target))
            }
        }
        CellValue::Float(v) => target.parse::<f64>().ok().map(|t| v.total_cmp(&t)),
        CellValue::Text(s) => Some(s.as_str().cmp(target)),
        CellValue::Blob(_) => Some(cell.to_display_string().as_str().cmp(target)),
    }
}

/// Exports a [`QueryResult`] as RFC 4180 CSV.
pub fn export_csv(result: &QueryResult) -> String {
    let mut out = String::new();
    let header: Vec<String> = result.columns.iter().map(|c| escape_csv_field(c)).collect();
    out.push_str(&header.join(","));
    out.push('\n');

    for row in &result.rows {
        let fields: Vec<String> = row
            .iter()
            .map(|cell| match cell {
                CellValue::Null => String::new(),
                _ => escape_csv_field(&cell.to_display_string()),
            })
            .collect();
        out.push_str(&fields.join(","));
        out.push('\n');
    }
    out
}

fn escape_csv_field(field: &str) -> String {
    if field.contains(',') || field.contains('"') || field.contains('\n') || field.contains('\r') {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_string()
    }
}

/// Exports a [`QueryResult`] as a pretty-printed JSON array of row objects.
pub fn export_json(result: &QueryResult) -> DbResult<String> {
    let mut objects = Vec::with_capacity(result.rows.len());
    for row in &result.rows {
        let mut map = Map::with_capacity(result.columns.len());
        for (col, cell) in result.columns.iter().zip(row.iter()) {
            map.insert(col.clone(), cell.to_json_value());
        }
        objects.push(Value::Object(map));
    }
    Ok(serde_json::to_string_pretty(&Value::Array(objects))?)
}

/// Exports a [`QueryResult`] as SQL `INSERT INTO ... VALUES (...);` statements
/// using standard double-quoted identifiers.
pub fn export_sql_inserts(table_name: &str, result: &QueryResult) -> String {
    export_sql_inserts_for(table_name, result, DbEngineKind::Sqlite)
}

/// Exports a [`QueryResult`] as dialect-aware SQL `INSERT INTO ... VALUES (...);` statements.
pub fn export_sql_inserts_for(
    table_name: &str,
    result: &QueryResult,
    engine: DbEngineKind,
) -> String {
    if result.columns.is_empty() || result.rows.is_empty() {
        return String::new();
    }
    let table_q = quote_ident_for(engine, table_name);
    let cols_q: Vec<String> = result
        .columns
        .iter()
        .map(|c| quote_ident_for(engine, c))
        .collect();
    let cols_joined = cols_q.join(", ");

    let mut out = String::new();
    for row in &result.rows {
        let vals: Vec<String> = row.iter().map(|v| v.to_sql_literal_for(engine)).collect();
        out.push_str(&format!(
            "INSERT INTO {table_q} ({cols_joined}) VALUES ({});\n",
            vals.join(", ")
        ));
    }
    out
}

/// Converts text typed into a table-editor cell into a value for a column of SQL type
/// `column_type` (`None` when the type is unknown).
///
/// - text is kept verbatim, including leading zeros (`007`), spaces, the empty string and
///   the word `NULL`: SQL NULL is never typed, the table editor sets it with an explicit
///   action, so any string can be stored;
/// - integer columns get an integer, `float`/`real`/`double` columns a float;
/// - `numeric`/`decimal` stay text so no precision is lost (the server casts the literal);
/// - in a numeric column an empty value or `NULL` (any case) is SQL NULL: neither is a number;
/// - with an unknown type only canonical integers (`42`, not `007`) become numbers.
pub fn parse_cell_input(raw: &str, column_type: Option<&str>) -> CellValue {
    let ty = column_type.unwrap_or("").to_ascii_lowercase();
    let trimmed = raw.trim();
    let is_bit_type = is_mysql_bit_type(&ty);
    if is_binary_type(&ty) || is_bit_type {
        // The form binary values are shown in; anything else is stored as the text's bytes.
        let hex = trimmed
            .strip_prefix("0x")
            .or_else(|| trimmed.strip_prefix("0X"));
        if let Some(bytes) = hex.and_then(decode_hex) {
            return CellValue::Blob(bytes);
        }
    }
    // `BIT(N)` is shown as a number; a quoted '1' would be stored as the byte 0x31.
    let is_int_type = (["int", "serial"].iter().any(|k| ty.contains(k))
        && !ty.contains("interval"))
        || is_bit_type;
    let is_float_type = ["float", "real", "double"].iter().any(|k| ty.contains(k));
    let is_numeric_type =
        is_int_type || is_float_type || ty.contains("numeric") || ty.contains("decimal");
    if is_numeric_type && (trimmed.is_empty() || trimmed.eq_ignore_ascii_case("NULL")) {
        return CellValue::Null;
    }
    if is_int_type {
        if let Ok(i) = trimmed.parse::<i64>() {
            return CellValue::Int(i);
        }
        // A `BIT(64)` value above `i64::MAX`, kept as its bytes like the ones that are read.
        if let Some(v) = trimmed.parse::<u64>().ok().filter(|_| is_bit_type) {
            return CellValue::Blob(v.to_be_bytes().to_vec());
        }
    } else if is_float_type {
        if let Ok(f) = trimmed.parse::<f64>() {
            if f.is_finite() {
                return CellValue::Float(f);
            }
        }
    } else if ty.is_empty() {
        if let Ok(i) = trimmed.parse::<i64>() {
            if i.to_string() == raw {
                return CellValue::Int(i);
            }
        }
    }
    CellValue::Text(raw.to_string())
}

#[cfg(test)]
mod cell_input_tests {
    use super::*;

    #[test]
    fn binary_columns_take_hex_as_bytes() {
        assert_eq!(
            parse_cell_input("0x6162630000", Some("binary(5)")),
            CellValue::Blob(b"abc\0\0".to_vec())
        );
        assert_eq!(
            parse_cell_input(" 0XfF00 ", Some("VARBINARY(10)")),
            CellValue::Blob(vec![0xFF, 0])
        );
        assert_eq!(
            parse_cell_input("0x", Some("longblob")),
            CellValue::Blob(Vec::new())
        );
        // Not hex: the text's bytes, as before.
        assert_eq!(
            parse_cell_input("0x123", Some("blob")),
            CellValue::Text("0x123".into())
        );
        assert_eq!(
            parse_cell_input("abc", Some("binary(5)")),
            CellValue::Text("abc".into())
        );
        // Hex in a text column stays text.
        assert_eq!(
            parse_cell_input("0x41", Some("varchar(10)")),
            CellValue::Text("0x41".into())
        );
        assert_eq!(
            parse_cell_input("0x41", Some("BLOB(16)")),
            CellValue::Blob(vec![0x41])
        );
        assert_eq!(
            parse_cell_input("0x41", Some("binary_float")),
            CellValue::Text("0x41".into())
        );
    }

    #[test]
    fn mysql_bit_columns_take_numbers() {
        assert_eq!(parse_cell_input("1", Some("bit(1)")), CellValue::Int(1));
        assert_eq!(
            parse_cell_input(" 165 ", Some("bit(8)")),
            CellValue::Int(165)
        );
        assert_eq!(parse_cell_input("", Some("bit(1)")), CellValue::Null);
        assert_eq!(
            parse_cell_input("0xFFFFFFFFFFFFFFFF", Some("bit(64)")),
            CellValue::Blob(vec![0xFF; 8])
        );
        assert_eq!(
            parse_cell_input("18446744073709551615", Some("bit(64)")),
            CellValue::Blob(vec![0xFF; 8])
        );
        // PostgreSQL bit strings are text.
        assert_eq!(
            parse_cell_input("101", Some("bit varying")),
            CellValue::Text("101".into())
        );
    }

    #[test]
    fn respects_column_types() {
        assert_eq!(
            parse_cell_input("007", Some("varchar(10)")),
            CellValue::Text("007".into())
        );
        assert_eq!(parse_cell_input("007", Some("integer")), CellValue::Int(7));
        assert_eq!(
            parse_cell_input("", Some("text")),
            CellValue::Text(String::new())
        );
        assert_eq!(parse_cell_input("", Some("bigint")), CellValue::Null);
        // The word NULL is text; SQL NULL is set with the editor's "Set to NULL" action.
        assert_eq!(
            parse_cell_input("NULL", Some("text")),
            CellValue::Text("NULL".into())
        );
        assert_eq!(
            parse_cell_input("NULL", Some("varchar(10)")),
            CellValue::Text("NULL".into())
        );
        assert_eq!(
            parse_cell_input("NULL", None),
            CellValue::Text("NULL".into())
        );
        assert_eq!(
            parse_cell_input("null", Some("text")),
            CellValue::Text("null".into())
        );
        // A numeric column cannot hold the text, so the word still means SQL NULL there.
        assert_eq!(parse_cell_input("NULL", Some("integer")), CellValue::Null);
        assert_eq!(
            parse_cell_input(" null ", Some("numeric(10,2)")),
            CellValue::Null
        );
        assert_eq!(parse_cell_input("NULL", Some("double")), CellValue::Null);
        assert_eq!(
            parse_cell_input("1.50", Some("numeric(10,2)")),
            CellValue::Text("1.50".into())
        );
        assert_eq!(
            parse_cell_input("1e3", Some("double precision")),
            CellValue::Float(1000.0)
        );
        assert_eq!(parse_cell_input("1e3", None), CellValue::Text("1e3".into()));
        assert_eq!(parse_cell_input("42", None), CellValue::Int(42));
    }
}

#[cfg(test)]
mod insert_default_tests {
    use super::*;

    fn session(engine: DbEngineKind) -> TableEditSession {
        let result = QueryResult {
            columns: vec!["id".into(), "name".into(), "status".into()],
            rows: Vec::new(),
            affected_rows: 0,
            elapsed_ms: 0,
            sql: String::new(),
        };
        TableEditSession::new("users", vec!["id".into()], result).with_engine(engine)
    }

    /// A column left to its default is left out of the INSERT (#36): an explicit NULL would
    /// override `serial`/identity keys and `DEFAULT` values. SQLite does not accept `DEFAULT`
    /// in `VALUES`, and MySQL has no `DEFAULT VALUES`.
    #[test]
    fn defaulted_columns_are_left_out_of_the_insert() {
        for (engine, some, none) in [
            (
                DbEngineKind::Postgres,
                r#"INSERT INTO "users" ("name", "status") VALUES ('x', NULL);"#,
                r#"INSERT INTO "users" DEFAULT VALUES;"#,
            ),
            (
                DbEngineKind::Sqlite,
                r#"INSERT INTO "users" ("name", "status") VALUES ('x', NULL);"#,
                r#"INSERT INTO "users" DEFAULT VALUES;"#,
            ),
            (
                DbEngineKind::MySql,
                "INSERT INTO `users` (`name`, `status`) VALUES ('x', NULL);",
                "INSERT INTO `users` () VALUES ();",
            ),
        ] {
            let mut s = session(engine);
            s.stage_insert(vec![
                None,
                Some(CellValue::Text("x".into())),
                Some(CellValue::Null),
            ])
            .unwrap();
            s.stage_insert(vec![None, None, None]).unwrap();
            assert_eq!(
                s.build_dml_statements().unwrap(),
                [some, none],
                "{engine:?}"
            );

            // Until the table is reloaded, a defaulted cell shows as NULL.
            s.commit_local();
            assert_eq!(s.result.rows[0][0], CellValue::Null);
            assert_eq!(s.result.rows[0][1], CellValue::Text("x".into()));
        }
    }
}

#[cfg(test)]
mod literal_tests {
    use super::*;

    #[test]
    fn mysql_literals_escape_backslashes() {
        let v = CellValue::Text("C:\\temp\\".into());
        assert_eq!(
            v.to_sql_literal_for(DbEngineKind::MySql),
            "'C:\\\\temp\\\\'"
        );
        let inj = CellValue::Text("x\\'; DROP TABLE t; -- ".into());
        assert_eq!(
            inj.to_sql_literal_for(DbEngineKind::MySql),
            "'x\\\\\\'; DROP TABLE t; -- '"
        );
        // Standard SQL: backslash is literal, quote doubled.
        assert_eq!(v.to_sql_literal_for(DbEngineKind::Postgres), "'C:\\temp\\'");
        assert_eq!(
            CellValue::Text("it's".into()).to_sql_literal_for(DbEngineKind::Sqlite),
            "'it''s'"
        );
        assert_eq!(
            CellValue::Blob(vec![0xde, 0xad]).to_sql_literal_for(DbEngineKind::Postgres),
            "'\\xDEAD'::bytea"
        );
    }
}
