//! Workspace state persistence in SQLite (`rusqlite`) + Project Trust Restricted Mode.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::Duration;

use chrono::Utc;
use rusqlite::{params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};

/// Trust status for a project root.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProjectTrustState {
    /// First open: tasks, hooks, node_modules LSP, run configs, and devcontainers are blocked.
    Restricted,
    /// Explicitly approved by the user.
    Trusted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bookmark {
    pub workspace_root: String,
    pub rel_path: String,
    /// 1-based line number (`0` for a file-level bookmark).
    pub line: u32,
    /// Optional JetBrains mnemonic character (`'0'..='9'` or `'A'..='Z'`).
    #[serde(default)]
    pub mnemonic: Option<char>,
    /// Optional user description / label for the bookmark.
    pub label: String,
    /// Bookmark list name (default `"Default"`).
    #[serde(default = "default_bookmark_list")]
    pub list_name: String,
}

fn default_bookmark_list() -> String {
    "Default".to_string()
}

impl Bookmark {
    pub fn is_valid_mnemonic(ch: char) -> bool {
        ch.is_ascii_digit() || ch.is_ascii_uppercase()
    }

    pub fn normalize_mnemonic(ch: char) -> Option<char> {
        let up = ch.to_ascii_uppercase();
        Self::is_valid_mnemonic(up).then_some(up)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentProject {
    pub path: String,
    pub name: String,
    #[serde(default)]
    pub custom_title: Option<String>,
    pub last_opened_utc: String,
}

impl RecentProject {
    /// Effective display title: user-defined custom title when non-empty, otherwise directory name.
    pub fn display_name(&self) -> &str {
        self.custom_title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedTabGroup {
    pub id: String,
    pub name: String,
    pub color: String,
    #[serde(default)]
    pub collapsed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedWorkspaceLayout {
    pub open_tabs: Vec<String>,
    pub active_tab: Option<String>,
    pub left_panel: Option<String>,
    pub bottom_panel: Option<String>,
    pub right_panel: Option<String>,
    #[serde(default)]
    pub pinned_tabs: Vec<String>,
    #[serde(default)]
    pub tab_groups: Vec<SavedTabGroup>,
    #[serde(default)]
    pub tab_group_assignments: BTreeMap<String, String>,
}

/// SQLite-backed IDE workspace state store.
pub struct WorkspaceStateDb {
    conn: Connection,
}

impl WorkspaceStateDb {
    pub fn open(db_path: &Path) -> Result<Self, rusqlite::Error> {
        if let Some(parent) = db_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let conn = Connection::open(db_path)?;
        let _ = conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA busy_timeout = 5000;");
        let store = Self { conn };
        store.init_schema()?;
        Ok(store)
    }

    /// Opens a database that already exists, for a quick lookup on the GUI thread before the
    /// first frame. Unlike [`Self::open`] it never creates the file or the schema (a lookup on
    /// a database without the schema finds nothing) and waits at most 150 ms for a lock.
    pub fn open_existing(db_path: &Path) -> Result<Self, rusqlite::Error> {
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(db_path, flags)?;
        conn.busy_timeout(Duration::from_millis(150))?;
        Ok(Self { conn })
    }

    pub fn open_in_memory() -> Result<Self, rusqlite::Error> {
        let conn = Connection::open_in_memory()?;
        let store = Self { conn };
        store.init_schema()?;
        Ok(store)
    }

    fn init_schema(&self) -> Result<(), rusqlite::Error> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS trusted_projects (
                path TEXT PRIMARY KEY,
                trusted_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS recent_projects (
                path TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                custom_title TEXT,
                last_opened_utc TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS workspace_layouts (
                workspace_root TEXT PRIMARY KEY,
                layout_json TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS bookmarks (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                workspace_root TEXT NOT NULL,
                rel_path TEXT NOT NULL,
                line INTEGER NOT NULL,
                label TEXT NOT NULL,
                mnemonic TEXT,
                list_name TEXT NOT NULL DEFAULT 'Default'
            );",
        )?;
        // Backwards-compatible migrations for existing SQLite databases.
        let _ = self
            .conn
            .execute("ALTER TABLE bookmarks ADD COLUMN mnemonic TEXT", []);
        let _ = self.conn.execute(
            "ALTER TABLE bookmarks ADD COLUMN list_name TEXT NOT NULL DEFAULT 'Default'",
            [],
        );
        let _ = self.conn.execute(
            "ALTER TABLE recent_projects ADD COLUMN custom_title TEXT",
            [],
        );
        Ok(())
    }

    pub fn trust_state(&self, workspace_root: &Path) -> ProjectTrustState {
        let key = workspace_root.to_string_lossy();
        let exists: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(1) FROM trusted_projects WHERE path = ?1",
                params![key.as_ref()],
                |r| r.get(0),
            )
            .unwrap_or(0);
        if exists > 0 {
            ProjectTrustState::Trusted
        } else {
            ProjectTrustState::Restricted
        }
    }

    pub fn set_trusted(&self, workspace_root: &Path, trusted: bool) -> Result<(), rusqlite::Error> {
        let key = workspace_root.to_string_lossy();
        if trusted {
            self.conn.execute(
                "INSERT OR REPLACE INTO trusted_projects (path, trusted_at) VALUES (?1, ?2)",
                params![key.as_ref(), Utc::now().to_rfc3339()],
            )?;
        } else {
            self.conn.execute(
                "DELETE FROM trusted_projects WHERE path = ?1",
                params![key.as_ref()],
            )?;
        }
        Ok(())
    }

    /// Checks whether executing a privileged workspace action is allowed under trust policy.
    pub fn ensure_trusted_for_execution(
        &self,
        workspace_root: &Path,
        action: &str,
    ) -> Result<(), String> {
        match self.trust_state(workspace_root) {
            ProjectTrustState::Trusted => Ok(()),
            ProjectTrustState::Restricted => Err(format!(
                "Project `{}` is in Restricted Mode; `{action}` is blocked until you trust this project",
                workspace_root.display()
            )),
        }
    }

    pub fn record_recent_project(&self, workspace_root: &Path) -> Result<(), rusqlite::Error> {
        let key = workspace_root.to_string_lossy().to_string();
        let name = workspace_root
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("workspace")
            .to_string();
        self.conn.execute(
            "INSERT INTO recent_projects (path, name, last_opened_utc) VALUES (?1, ?2, ?3)
             ON CONFLICT(path) DO UPDATE SET name = excluded.name, last_opened_utc = excluded.last_opened_utc",
            params![key, name, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    /// Removes a specific project entry from the recent projects list (does not touch files on disk).
    pub fn remove_recent_project(&self, workspace_root: &Path) -> Result<bool, rusqlite::Error> {
        let key = workspace_root.to_string_lossy();
        let rows = self.conn.execute(
            "DELETE FROM recent_projects WHERE path = ?1",
            params![key.as_ref()],
        )?;
        Ok(rows > 0)
    }

    /// Sets or clears (`None` / empty) a custom display title for `workspace_root`.
    pub fn set_project_title(
        &self,
        workspace_root: &Path,
        title: Option<&str>,
    ) -> Result<(), rusqlite::Error> {
        let key = workspace_root.to_string_lossy().to_string();
        let default_name = workspace_root
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("workspace")
            .to_string();
        let cleaned = title.map(str::trim).filter(|s| !s.is_empty());
        self.conn.execute(
            "INSERT INTO recent_projects (path, name, custom_title, last_opened_utc) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(path) DO UPDATE SET custom_title = excluded.custom_title",
            params![key, default_name, cleaned, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    /// Returns the user-defined custom display title for `workspace_root`, if any.
    pub fn project_title(&self, workspace_root: &Path) -> Option<String> {
        let key = workspace_root.to_string_lossy();
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT custom_title FROM recent_projects WHERE path = ?1",
                params![key.as_ref()],
                |r| r.get(0),
            )
            .ok()?;
        raw.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    }

    pub fn list_recent_projects(
        &self,
        limit: usize,
    ) -> Result<Vec<RecentProject>, rusqlite::Error> {
        let mut stmt = self.conn.prepare(
            "SELECT path, name, custom_title, last_opened_utc FROM recent_projects ORDER BY last_opened_utc DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            let custom_title: Option<String> = r.get(2)?;
            Ok(RecentProject {
                path: r.get(0)?,
                name: r.get(1)?,
                custom_title: custom_title
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty()),
                last_opened_utc: r.get(3)?,
            })
        })?;
        rows.collect()
    }

    pub fn save_layout(
        &self,
        workspace_root: &Path,
        layout: &SavedWorkspaceLayout,
    ) -> Result<(), rusqlite::Error> {
        let json = serde_json::to_string(layout).unwrap_or_default();
        self.conn.execute(
            "INSERT OR REPLACE INTO workspace_layouts (workspace_root, layout_json) VALUES (?1, ?2)",
            params![workspace_root.to_string_lossy().as_ref(), json],
        )?;
        Ok(())
    }

    pub fn load_layout(&self, workspace_root: &Path) -> Option<SavedWorkspaceLayout> {
        let json: String = self
            .conn
            .query_row(
                "SELECT layout_json FROM workspace_layouts WHERE workspace_root = ?1",
                params![workspace_root.to_string_lossy().as_ref()],
                |r| r.get(0),
            )
            .ok()?;
        serde_json::from_str(&json).ok()
    }

    pub fn add_bookmark(&self, bm: &Bookmark) -> Result<(), rusqlite::Error> {
        let mnemonic_str = bm
            .mnemonic
            .and_then(Bookmark::normalize_mnemonic)
            .map(|c| c.to_string());
        if let Some(ref m) = mnemonic_str {
            // JetBrains behavior: a mnemonic is unique per workspace; reassigning moves it.
            self.conn.execute(
                "UPDATE bookmarks SET mnemonic = NULL WHERE workspace_root = ?1 AND mnemonic = ?2",
                params![bm.workspace_root, m],
            )?;
        }
        // Replace existing bookmark at same (workspace_root, rel_path, line).
        self.conn.execute(
            "DELETE FROM bookmarks WHERE workspace_root = ?1 AND rel_path = ?2 AND line = ?3",
            params![bm.workspace_root, bm.rel_path, bm.line],
        )?;
        let list = if bm.list_name.trim().is_empty() {
            "Default"
        } else {
            bm.list_name.as_str()
        };
        self.conn.execute(
            "INSERT INTO bookmarks (workspace_root, rel_path, line, label, mnemonic, list_name) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![bm.workspace_root, bm.rel_path, bm.line, bm.label, mnemonic_str, list],
        )?;
        Ok(())
    }

    /// Toggles an anonymous bookmark at `(rel_path, line)`. Returns `true` if added, `false` if removed.
    pub fn toggle_bookmark(
        &self,
        workspace_root: &Path,
        rel_path: &str,
        line: u32,
        default_label: &str,
    ) -> Result<bool, rusqlite::Error> {
        let ws = workspace_root.to_string_lossy().to_string();
        let existing: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(1) FROM bookmarks WHERE workspace_root = ?1 AND rel_path = ?2 AND line = ?3",
                params![ws, rel_path, line],
                |r| r.get(0),
            )
            .unwrap_or(0);
        if existing > 0 {
            self.conn.execute(
                "DELETE FROM bookmarks WHERE workspace_root = ?1 AND rel_path = ?2 AND line = ?3",
                params![ws, rel_path, line],
            )?;
            Ok(false)
        } else {
            self.add_bookmark(&Bookmark {
                workspace_root: ws,
                rel_path: rel_path.to_string(),
                line,
                mnemonic: None,
                label: default_label.to_string(),
                list_name: "Default".to_string(),
            })?;
            Ok(true)
        }
    }

    /// Sets or updates a mnemonic bookmark (`0-9`, `A-Z`) at `(rel_path, line)`.
    /// If the same location already has the same mnemonic, removes it (toggle semantics).
    pub fn toggle_mnemonic_bookmark(
        &self,
        workspace_root: &Path,
        rel_path: &str,
        line: u32,
        mnemonic: char,
        default_label: &str,
    ) -> Result<bool, rusqlite::Error> {
        let Some(norm) = Bookmark::normalize_mnemonic(mnemonic) else {
            return Ok(false);
        };
        let ws = workspace_root.to_string_lossy().to_string();
        let m_str = norm.to_string();
        let same: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(1) FROM bookmarks WHERE workspace_root = ?1 AND rel_path = ?2 AND line = ?3 AND mnemonic = ?4",
                params![ws, rel_path, line, m_str],
                |r| r.get(0),
            )
            .unwrap_or(0);
        if same > 0 {
            self.conn.execute(
                "DELETE FROM bookmarks WHERE workspace_root = ?1 AND rel_path = ?2 AND line = ?3",
                params![ws, rel_path, line],
            )?;
            return Ok(false);
        }
        self.add_bookmark(&Bookmark {
            workspace_root: ws,
            rel_path: rel_path.to_string(),
            line,
            mnemonic: Some(norm),
            label: default_label.to_string(),
            list_name: "Default".to_string(),
        })?;
        Ok(true)
    }

    pub fn remove_bookmark(
        &self,
        workspace_root: &Path,
        rel_path: &str,
        line: u32,
    ) -> Result<usize, rusqlite::Error> {
        let ws = workspace_root.to_string_lossy();
        self.conn.execute(
            "DELETE FROM bookmarks WHERE workspace_root = ?1 AND rel_path = ?2 AND line = ?3",
            params![ws.as_ref(), rel_path, line],
        )
    }

    pub fn update_bookmark_label(
        &self,
        workspace_root: &Path,
        rel_path: &str,
        line: u32,
        label: &str,
    ) -> Result<usize, rusqlite::Error> {
        let ws = workspace_root.to_string_lossy();
        self.conn.execute(
            "UPDATE bookmarks SET label = ?4 WHERE workspace_root = ?1 AND rel_path = ?2 AND line = ?3",
            params![ws.as_ref(), rel_path, line, label],
        )
    }

    pub fn remap_bookmarks_path(
        &self,
        workspace_root: &Path,
        old_rel: &str,
        new_rel: &str,
    ) -> Result<(), rusqlite::Error> {
        let ws = workspace_root.to_string_lossy();
        self.conn.execute(
            "UPDATE bookmarks SET rel_path = ?3 WHERE workspace_root = ?1 AND rel_path = ?2",
            params![ws.as_ref(), old_rel, new_rel],
        )?;
        Ok(())
    }

    pub fn list_bookmarks(&self, workspace_root: &Path) -> Result<Vec<Bookmark>, rusqlite::Error> {
        let mut stmt = self.conn.prepare(
            "SELECT workspace_root, rel_path, line, label, mnemonic, list_name FROM bookmarks WHERE workspace_root = ?1 ORDER BY CASE WHEN mnemonic IS NULL THEN 1 ELSE 0 END, mnemonic, rel_path, line",
        )?;
        let rows = stmt.query_map(params![workspace_root.to_string_lossy().as_ref()], |r| {
            let mnemonic_raw: Option<String> = r.get(4)?;
            let list_raw: Option<String> = r.get(5)?;
            Ok(Bookmark {
                workspace_root: r.get(0)?,
                rel_path: r.get(1)?,
                line: r.get(2)?,
                label: r.get(3)?,
                mnemonic: mnemonic_raw.and_then(|s| s.chars().next()),
                list_name: list_raw.unwrap_or_else(default_bookmark_list),
            })
        })?;
        rows.collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_existing_reads_trust_without_creating_anything() {
        let dir =
            std::env::temp_dir().join(format!("glcode-state-existing-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("state.sqlite");
        let ws = Path::new("/tmp/sample-ws");

        assert!(WorkspaceStateDb::open_existing(&db_path).is_err());
        assert!(!db_path.exists());

        // An empty file, as the loader thread leaves it before it creates the schema.
        fs::write(&db_path, b"").unwrap();
        let empty = WorkspaceStateDb::open_existing(&db_path).unwrap();
        assert_eq!(empty.trust_state(ws), ProjectTrustState::Restricted);
        drop(empty);

        WorkspaceStateDb::open(&db_path)
            .unwrap()
            .set_trusted(ws, true)
            .unwrap();
        let existing = WorkspaceStateDb::open_existing(&db_path).unwrap();
        assert_eq!(existing.trust_state(ws), ProjectTrustState::Trusted);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn enforces_restricted_mode_and_persists_layouts_and_bookmarks() {
        let db = WorkspaceStateDb::open_in_memory().unwrap();
        let ws = Path::new("/tmp/sample-ws");
        assert_eq!(db.trust_state(ws), ProjectTrustState::Restricted);
        assert!(db.ensure_trusted_for_execution(ws, "run config").is_err());

        db.set_trusted(ws, true).unwrap();
        assert_eq!(db.trust_state(ws), ProjectTrustState::Trusted);
        assert!(db.ensure_trusted_for_execution(ws, "run config").is_ok());

        db.record_recent_project(ws).unwrap();
        assert_eq!(db.list_recent_projects(5).unwrap().len(), 1);
        assert_eq!(
            db.list_recent_projects(5).unwrap()[0].display_name(),
            "sample-ws"
        );

        // Custom project title persists across subsequent record_recent_project calls and can be reset/removed.
        db.set_project_title(ws, Some("Billing API")).unwrap();
        db.record_recent_project(ws).unwrap();
        assert_eq!(db.project_title(ws).as_deref(), Some("Billing API"));
        assert_eq!(
            db.list_recent_projects(5).unwrap()[0].display_name(),
            "Billing API"
        );
        db.set_project_title(ws, Some("  ")).unwrap();
        assert_eq!(db.project_title(ws), None);
        assert_eq!(
            db.list_recent_projects(5).unwrap()[0].display_name(),
            "sample-ws"
        );
        assert!(db.remove_recent_project(ws).unwrap());
        assert!(db.list_recent_projects(5).unwrap().is_empty());

        let layout = SavedWorkspaceLayout {
            open_tabs: vec!["main.go".into()],
            active_tab: Some("main.go".into()),
            left_panel: Some("project".into()),
            bottom_panel: Some("terminal".into()),
            right_panel: None,
            pinned_tabs: vec!["main.go".into()],
            tab_groups: vec![SavedTabGroup {
                id: "g1".into(),
                name: "Backend".into(),
                color: "#4E9AF1".into(),
                collapsed: false,
            }],
            tab_group_assignments: BTreeMap::from([("main.go".into(), "g1".into())]),
        };
        db.save_layout(ws, &layout).unwrap();
        assert_eq!(db.load_layout(ws).unwrap(), layout);

        db.add_bookmark(&Bookmark {
            workspace_root: ws.display().to_string(),
            rel_path: "main.go".into(),
            line: 12,
            mnemonic: Some('1'),
            label: "Entry point".into(),
            list_name: "Default".into(),
        })
        .unwrap();
        let list = db.list_bookmarks(ws).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].mnemonic, Some('1'));

        // Reassigning mnemonic '1' to another line clears it from the old bookmark.
        assert!(db
            .toggle_mnemonic_bookmark(ws, "other.go", 5, '1', "Other")
            .unwrap());
        let list = db.list_bookmarks(ws).unwrap();
        assert_eq!(list.len(), 2);
        assert!(list
            .iter()
            .any(|b| b.rel_path == "other.go" && b.mnemonic == Some('1')));
        assert!(list
            .iter()
            .any(|b| b.rel_path == "main.go" && b.mnemonic.is_none()));

        // Toggling anonymous bookmark adds and then removes it.
        assert!(db.toggle_bookmark(ws, "main.go", 40, "Line 40").unwrap());
        assert!(!db.toggle_bookmark(ws, "main.go", 40, "Line 40").unwrap());
    }
}
