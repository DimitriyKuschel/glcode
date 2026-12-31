//! Conversations of the agent chat view, kept per project across restarts.
//!
//! A [`ChatSession`] holds the settings of one conversation with an agent CLI and its
//! transcript: the user's messages and the agent's [`AgentEvent`]s (streamed text pieces and
//! running usage totals are left out). Each turn is a new headless run that resumes the CLI's
//! own session ([`ChatSession::next_turn`]).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::agent_run::{Access, AgentEvent, Effort, RunSpec};
use crate::agents::HarnessKind;

/// Longest tool output kept in a transcript; the rest is cut off.
pub const MAX_TOOL_OUTPUT_BYTES: usize = 32 * 1024;

/// One entry of a transcript.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "from", rename_all = "snake_case")]
pub enum ChatEntry {
    User { text: String },
    Agent { event: AgentEvent },
}

/// A conversation with one agent CLI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatSession {
    pub id: String,
    pub title: String,
    pub harness: HarnessKind,
    pub model: Option<String>,
    pub effort: Option<Effort>,
    #[serde(default)]
    pub access: Access,
    /// Where the agent works: the project or a worktree of it.
    pub cwd: PathBuf,
    /// Branch of the worktree the agent works in, if any.
    #[serde(default)]
    pub branch: Option<String>,
    /// The CLI's session to resume on the next turn.
    #[serde(default)]
    pub cli_session: Option<String>,
    /// Unix time in seconds.
    pub created_at: i64,
    #[serde(default)]
    pub entries: Vec<ChatEntry>,
}

impl ChatSession {
    pub fn new(id: impl Into<String>, harness: HarnessKind, cwd: impl Into<PathBuf>) -> Self {
        Self {
            id: id.into(),
            title: String::new(),
            harness,
            model: None,
            effort: None,
            access: Access::default(),
            cwd: cwd.into(),
            branch: None,
            cli_session: None,
            created_at: chrono::Utc::now().timestamp(),
            entries: Vec::new(),
        }
    }

    /// Adds the user's message and returns the run for it. The first message also names the
    /// conversation.
    pub fn next_turn(&mut self, text: &str) -> RunSpec {
        if self.title.is_empty() {
            self.title = title_from(text);
        }
        self.entries.push(ChatEntry::User { text: text.into() });
        RunSpec {
            harness: self.harness,
            prompt: text.into(),
            cwd: self.cwd.clone(),
            model: self.model.clone(),
            effort: self.effort,
            access: self.access,
            resume: self.cli_session.clone(),
            add_dirs: Vec::new(),
        }
    }

    /// Records an event of the running turn.
    pub fn record(&mut self, event: &AgentEvent) {
        match event {
            AgentEvent::Session { id } => self.cli_session = Some(id.clone()),
            AgentEvent::TextDelta { .. } | AgentEvent::Usage(_) => {}
            AgentEvent::Thinking { text } => {
                if let Some(ChatEntry::Agent {
                    event: AgentEvent::Thinking { text: last },
                }) = self.entries.last_mut()
                {
                    last.push_str(text);
                } else {
                    self.push(event.clone());
                }
            }
            AgentEvent::ToolEnd { id, output, error } if output.len() > MAX_TOOL_OUTPUT_BYTES => {
                let mut cut = MAX_TOOL_OUTPUT_BYTES;
                while !output.is_char_boundary(cut) {
                    cut -= 1;
                }
                self.push(AgentEvent::ToolEnd {
                    id: id.clone(),
                    output: format!("{}\n…", &output[..cut]),
                    error: *error,
                });
            }
            _ => self.push(event.clone()),
        }
    }

    fn push(&mut self, event: AgentEvent) {
        self.entries.push(ChatEntry::Agent { event });
    }
}

/// First line of `text`, cut to 60 characters.
fn title_from(text: &str) -> String {
    const MAX: usize = 60;
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default();
    if line.chars().count() > MAX {
        let mut t: String = line.chars().take(MAX - 1).collect();
        t.push('…');
        t
    } else {
        line.to_string()
    }
}

/// Short stable name of the project at `root` for its files in GLCode's data directory.
pub(crate) fn project_key(root: &Path) -> String {
    hex::encode(&Sha256::digest(root.to_string_lossy().as_bytes())[..8])
}

/// The saved conversations of one project: a JSON file per conversation in the user's data
/// directory, outside the project so nothing ends up in its repository.
#[derive(Debug, Clone)]
pub struct ChatStore {
    dir: PathBuf,
}

impl ChatStore {
    /// The store of the project at `root`, under `data_dir/agent-chats/`.
    pub fn for_project(data_dir: &Path, root: &Path) -> Self {
        Self {
            dir: data_dir.join("agent-chats").join(project_key(root)),
        }
    }

    /// Every saved conversation, newest first. Unreadable files are skipped.
    pub fn load_all(&self) -> Vec<ChatSession> {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut sessions: Vec<ChatSession> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .filter_map(|p| serde_json::from_slice(&fs::read(p).ok()?).ok())
            .collect();
        sessions.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(b.id.cmp(&a.id)));
        sessions
    }

    pub fn save(&self, session: &ChatSession) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        let json = serde_json::to_vec(session).map_err(io::Error::other)?;
        // Owner-only: transcripts may quote source code and command output.
        glcode_common::write_private(self.path(&session.id), &json)
    }

    pub fn delete(&self, id: &str) -> io::Result<()> {
        match fs::remove_file(self.path(id)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    fn path(&self, id: &str) -> PathBuf {
        // Ids are generated by GLCode; keep a hand-edited one from leaving the directory.
        let safe: String = id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        self.dir.join(format!("{safe}.json"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_run::{RunOutcome, ToolVerb};

    #[test]
    fn turns_resume_the_cli_session_and_record_events() {
        let mut s = ChatSession::new("c1", HarnessKind::ClaudeCode, "/work");
        s.model = Some("opus".into());
        s.access = Access::ReadOnly;
        let first = s.next_turn("\n  Fix the login bug\nwith details");
        assert_eq!(s.title, "Fix the login bug");
        assert_eq!(first.resume, None);
        assert_eq!(first.model.as_deref(), Some("opus"));
        assert_eq!(first.access, Access::ReadOnly);

        for ev in [
            AgentEvent::Session { id: "cli-1".into() },
            AgentEvent::Thinking {
                text: "Let me ".into(),
            },
            AgentEvent::Thinking {
                text: "look".into(),
            },
            AgentEvent::TextDelta { text: "Do".into() },
            AgentEvent::Text {
                text: "Done".into(),
            },
            AgentEvent::Usage(Default::default()),
            AgentEvent::Finished(RunOutcome::default()),
        ] {
            s.record(&ev);
        }
        assert_eq!(s.cli_session.as_deref(), Some("cli-1"));
        assert_eq!(
            s.entries[1..],
            [
                ChatEntry::Agent {
                    event: AgentEvent::Thinking {
                        text: "Let me look".into()
                    }
                },
                ChatEntry::Agent {
                    event: AgentEvent::Text {
                        text: "Done".into()
                    }
                },
                ChatEntry::Agent {
                    event: AgentEvent::Finished(RunOutcome::default())
                },
            ]
        );
        let second = s.next_turn("And the logout one");
        assert_eq!(second.resume.as_deref(), Some("cli-1"));
        assert_eq!(s.title, "Fix the login bug");
    }

    #[test]
    fn long_tool_output_is_cut() {
        let mut s = ChatSession::new("c1", HarnessKind::CodexCli, "/work");
        s.record(&AgentEvent::ToolStart {
            id: "t".into(),
            name: "shell".into(),
            verb: ToolVerb::Run,
            target: "cat big".into(),
            input: serde_json::Value::Null,
        });
        s.record(&AgentEvent::ToolEnd {
            id: "t".into(),
            output: "é".repeat(MAX_TOOL_OUTPUT_BYTES),
            error: false,
        });
        match s.entries.last() {
            Some(ChatEntry::Agent {
                event: AgentEvent::ToolEnd { output, .. },
            }) => {
                assert!(output.len() <= MAX_TOOL_OUTPUT_BYTES + 4);
                assert!(output.ends_with('…'));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn store_saves_loads_and_deletes_per_project() {
        let tmp = std::env::temp_dir().join(format!("glcode-chats-{}", std::process::id()));
        let store = ChatStore::for_project(&tmp, Path::new("/work/a"));
        let other = ChatStore::for_project(&tmp, Path::new("/work/b"));
        let mut old = ChatSession::new("old", HarnessKind::OpenCode, "/work/a");
        old.created_at = 1;
        let mut new = ChatSession::new("new", HarnessKind::AntigravityCli, "/work/a");
        new.created_at = 2;
        new.next_turn("hi");
        store.save(&old).unwrap();
        store.save(&new).unwrap();
        fs::write(store.dir.join("broken.json"), b"{").unwrap();

        let loaded = store.load_all();
        assert_eq!(
            loaded.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            ["new", "old"]
        );
        assert_eq!(loaded[0], new);
        assert!(other.load_all().is_empty());

        store.delete("old").unwrap();
        store.delete("old").unwrap();
        assert_eq!(store.load_all().len(), 1);
        assert!(store.path("../x").starts_with(&store.dir));
        let _ = fs::remove_dir_all(&tmp);
    }
}
