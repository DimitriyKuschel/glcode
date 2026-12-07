//! Breakpoint model, manager, per-file grouping, and DAP `SourceBreakpoint` serialization.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::session::VerifiedBreakpoint;

/// Unique identifier for a breakpoint within a `BreakpointManager`.
pub type BreakpointId = u64;

/// Classification and trigger parameters for a breakpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BreakpointKind {
    /// Standard unconditional line breakpoint.
    Line,
    /// Suspends execution only when `condition` evaluates to truthy.
    Conditional { condition: String },
    /// Emits `log_message` without halting execution.
    Logpoint { log_message: String },
    /// Suspends execution once the hit count satisfies `hit_condition`.
    HitCount { hit_condition: String },
    /// Breaks when runtime exceptions matching `filters` are thrown.
    Exception { filters: Vec<String> },
}

/// IDE-side breakpoint descriptor managed independently of live debug sessions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Breakpoint {
    pub id: BreakpointId,
    pub file: Option<PathBuf>,
    pub line: Option<u32>,
    pub column: Option<u32>,
    pub kind: BreakpointKind,
    pub enabled: bool,
    pub verified: bool,
    pub verified_line: Option<u32>,
    pub message: Option<String>,
}

/// DAP specification `SourceBreakpoint` payload for `setBreakpoints`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceBreakpoint {
    pub line: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
    #[serde(rename = "hitCondition", skip_serializing_if = "Option::is_none")]
    pub hit_condition: Option<String>,
    #[serde(rename = "logMessage", skip_serializing_if = "Option::is_none")]
    pub log_message: Option<String>,
}

impl Breakpoint {
    /// Converts a source-bound breakpoint into a DAP `SourceBreakpoint`, or `None` for exception breakpoints.
    pub fn to_source_breakpoint(&self) -> Option<SourceBreakpoint> {
        let line = self.line?;
        match &self.kind {
            BreakpointKind::Line => Some(SourceBreakpoint {
                line,
                column: self.column,
                condition: None,
                hit_condition: None,
                log_message: None,
            }),
            BreakpointKind::Conditional { condition } => Some(SourceBreakpoint {
                line,
                column: self.column,
                condition: Some(condition.clone()),
                hit_condition: None,
                log_message: None,
            }),
            BreakpointKind::Logpoint { log_message } => Some(SourceBreakpoint {
                line,
                column: self.column,
                condition: None,
                hit_condition: None,
                log_message: Some(log_message.clone()),
            }),
            BreakpointKind::HitCount { hit_condition } => Some(SourceBreakpoint {
                line,
                column: self.column,
                condition: None,
                hit_condition: Some(hit_condition.clone()),
                log_message: None,
            }),
            BreakpointKind::Exception { .. } => None,
        }
    }
}

/// Stores, groups, toggles, and serializes breakpoints across files and exception filters.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BreakpointManager {
    next_id: BreakpointId,
    breakpoints: BTreeMap<BreakpointId, Breakpoint>,
}

impl BreakpointManager {
    pub fn new() -> Self {
        Self {
            next_id: 1,
            breakpoints: BTreeMap::new(),
        }
    }

    pub fn add_line(&mut self, file: impl Into<PathBuf>, line: u32) -> Breakpoint {
        self.insert(Some(file.into()), Some(line), None, BreakpointKind::Line)
    }

    pub fn add_conditional(
        &mut self,
        file: impl Into<PathBuf>,
        line: u32,
        condition: impl Into<String>,
    ) -> Breakpoint {
        self.insert(
            Some(file.into()),
            Some(line),
            None,
            BreakpointKind::Conditional {
                condition: condition.into(),
            },
        )
    }

    pub fn add_logpoint(
        &mut self,
        file: impl Into<PathBuf>,
        line: u32,
        log_message: impl Into<String>,
    ) -> Breakpoint {
        self.insert(
            Some(file.into()),
            Some(line),
            None,
            BreakpointKind::Logpoint {
                log_message: log_message.into(),
            },
        )
    }

    pub fn add_hit_count(
        &mut self,
        file: impl Into<PathBuf>,
        line: u32,
        hit_condition: impl Into<String>,
    ) -> Breakpoint {
        self.insert(
            Some(file.into()),
            Some(line),
            None,
            BreakpointKind::HitCount {
                hit_condition: hit_condition.into(),
            },
        )
    }

    pub fn add_exception(&mut self, filters: Vec<String>) -> Breakpoint {
        self.insert(None, None, None, BreakpointKind::Exception { filters })
    }

    pub fn add(
        &mut self,
        file: Option<PathBuf>,
        line: Option<u32>,
        column: Option<u32>,
        kind: BreakpointKind,
    ) -> Breakpoint {
        self.insert(file, line, column, kind)
    }

    fn insert(
        &mut self,
        file: Option<PathBuf>,
        line: Option<u32>,
        column: Option<u32>,
        kind: BreakpointKind,
    ) -> Breakpoint {
        if self.next_id == 0 {
            self.next_id = 1;
        }
        let id = self.next_id;
        self.next_id += 1;
        let bp = Breakpoint {
            id,
            file,
            line,
            column,
            kind,
            enabled: true,
            verified: false,
            verified_line: None,
            message: None,
        };
        self.breakpoints.insert(id, bp.clone());
        bp
    }

    pub fn remove(&mut self, id: BreakpointId) -> Option<Breakpoint> {
        self.breakpoints.remove(&id)
    }

    pub fn set_enabled(&mut self, id: BreakpointId, enabled: bool) -> bool {
        if let Some(bp) = self.breakpoints.get_mut(&id) {
            bp.enabled = enabled;
            true
        } else {
            false
        }
    }

    pub fn get(&self, id: BreakpointId) -> Option<&Breakpoint> {
        self.breakpoints.get(&id)
    }

    pub fn all(&self) -> Vec<&Breakpoint> {
        self.breakpoints.values().collect()
    }

    /// Groups all file-bound breakpoints by their source path, sorted by line number.
    pub fn grouped_by_file(&self) -> BTreeMap<PathBuf, Vec<&Breakpoint>> {
        let mut grouped: BTreeMap<PathBuf, Vec<&Breakpoint>> = BTreeMap::new();
        for bp in self.breakpoints.values() {
            if let Some(ref file) = bp.file {
                grouped.entry(file.clone()).or_default().push(bp);
            }
        }
        for list in grouped.values_mut() {
            list.sort_by_key(|bp| (bp.line.unwrap_or(0), bp.id));
        }
        grouped
    }

    /// Returns enabled DAP `SourceBreakpoint`s for `file`, sorted by line number.
    pub fn source_breakpoints_for_file(&self, file: &Path) -> Vec<SourceBreakpoint> {
        let mut items: Vec<&Breakpoint> = self
            .breakpoints
            .values()
            .filter(|bp| bp.enabled && bp.file.as_deref() == Some(file))
            .collect();
        items.sort_by_key(|bp| (bp.line.unwrap_or(0), bp.id));
        items
            .into_iter()
            .filter_map(Breakpoint::to_source_breakpoint)
            .collect()
    }

    /// Collects the deduplicated list of enabled exception breakpoint filter names.
    pub fn exception_filters(&self) -> Vec<String> {
        let mut filters = BTreeSet::new();
        for bp in self.breakpoints.values() {
            if !bp.enabled {
                continue;
            }
            if let BreakpointKind::Exception {
                filters: ref bp_filters,
            } = bp.kind
            {
                for f in bp_filters {
                    filters.insert(f.clone());
                }
            }
        }
        filters.into_iter().collect()
    }

    /// Applies DAP verification metadata returned from `setBreakpoints` for `file`.
    pub fn apply_verification(&mut self, file: &Path, verified: &[VerifiedBreakpoint]) {
        let mut ids: Vec<(u32, BreakpointId)> = self
            .breakpoints
            .values()
            .filter(|bp| bp.enabled && bp.file.as_deref() == Some(file) && bp.line.is_some())
            .map(|bp| (bp.line.unwrap_or(0), bp.id))
            .collect();
        ids.sort();

        for ((_, id), v) in ids.into_iter().zip(verified.iter()) {
            if let Some(bp) = self.breakpoints.get_mut(&id) {
                bp.verified = v.verified;
                bp.verified_line = v.line;
                bp.message = v.message.clone();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn breakpoint_manager_groups_and_serializes_source_breakpoints() {
        let mut mgr = BreakpointManager::new();
        let f1 = PathBuf::from("src/main.go");
        let f2 = PathBuf::from("src/service.go");

        let b1 = mgr.add_line(&f1, 42);
        let b2 = mgr.add_conditional(&f1, 10, "count > 5");
        let b3 = mgr.add_logpoint(&f1, 25, "user={user.ID}");
        let _b4 = mgr.add_hit_count(&f2, 8, ">= 3");
        let _b5 = mgr.add_exception(vec!["uncaught".into(), "raised".into()]);

        // Disable b1 to ensure disabled breakpoints are excluded from DAP payload.
        assert!(mgr.set_enabled(b1.id, false));
        assert!(mgr.get(b2.id).unwrap().enabled);
        assert!(mgr.get(b3.id).unwrap().enabled);

        let grouped = mgr.grouped_by_file();
        assert_eq!(grouped.len(), 2);
        assert_eq!(grouped[&f1].len(), 3);
        assert_eq!(grouped[&f2].len(), 1);

        let sbp = mgr.source_breakpoints_for_file(&f1);
        assert_eq!(sbp.len(), 2);
        assert_eq!(sbp[0].line, 10);
        assert_eq!(sbp[0].condition.as_deref(), Some("count > 5"));
        assert_eq!(sbp[1].line, 25);
        assert_eq!(sbp[1].log_message.as_deref(), Some("user={user.ID}"));

        let json = serde_json::to_value(&sbp[1]).expect("serialize");
        assert_eq!(json["line"], 25);
        assert_eq!(json["logMessage"], "user={user.ID}");
        assert!(json.get("condition").is_none());

        let sbp_f2 = mgr.source_breakpoints_for_file(&f2);
        assert_eq!(sbp_f2.len(), 1);
        assert_eq!(sbp_f2[0].hit_condition.as_deref(), Some(">= 3"));

        assert_eq!(
            mgr.exception_filters(),
            vec!["raised".to_string(), "uncaught".to_string()]
        );
    }
}
