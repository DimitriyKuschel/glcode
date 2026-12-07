use serde::{Deserialize, Serialize};

/// Visual prominence hint for an [`UiNode::ActionButton`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ButtonStyle {
    Primary,
    #[default]
    Secondary,
    Danger,
    Ghost,
}

/// Semantic severity/status tone for an [`UiNode::Badge`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BadgeTone {
    #[default]
    Neutral,
    Info,
    Success,
    Warning,
    Error,
}

/// Node inside a [`UiNode::Tree`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeItem {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_id: Option<String>,
    #[serde(default)]
    pub expanded: bool,
    #[serde(default)]
    pub children: Vec<TreeItem>,
}

/// Row inside a [`UiNode::List`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListItem {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub badge: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_id: Option<String>,
}

/// Pair inside a [`UiNode::KeyValue`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyValueEntry {
    pub key: String,
    pub value: String,
}

/// Declarative, toolkit-agnostic UI-DSL tree.
///
/// Plugins emit `UiNode` JSON payloads to build IDE tool panels without coupling
/// to GPUI, GTK, or any native widget toolkit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UiNode {
    Panel {
        id: String,
        title: String,
        #[serde(default)]
        children: Vec<UiNode>,
    },
    Toolbar {
        id: String,
        #[serde(default)]
        items: Vec<UiNode>,
    },
    Tree {
        id: String,
        #[serde(default)]
        nodes: Vec<TreeItem>,
    },
    Table {
        id: String,
        columns: Vec<String>,
        #[serde(default)]
        rows: Vec<Vec<String>>,
    },
    List {
        id: String,
        #[serde(default)]
        items: Vec<ListItem>,
    },
    Markdown {
        id: String,
        content: String,
    },
    Diff {
        id: String,
        title: String,
        old_label: String,
        new_label: String,
        unified_diff: String,
    },
    ActionButton {
        id: String,
        label: String,
        action_id: String,
        #[serde(default)]
        style: ButtonStyle,
        #[serde(default)]
        disabled: bool,
    },
    Badge {
        id: String,
        text: String,
        #[serde(default)]
        tone: BadgeTone,
    },
    KeyValue {
        id: String,
        #[serde(default)]
        entries: Vec<KeyValueEntry>,
    },
}

impl UiNode {
    /// Unique identifier of this UI node within its panel.
    pub fn id(&self) -> &str {
        match self {
            UiNode::Panel { id, .. }
            | UiNode::Toolbar { id, .. }
            | UiNode::Tree { id, .. }
            | UiNode::Table { id, .. }
            | UiNode::List { id, .. }
            | UiNode::Markdown { id, .. }
            | UiNode::Diff { id, .. }
            | UiNode::ActionButton { id, .. }
            | UiNode::Badge { id, .. }
            | UiNode::KeyValue { id, .. } => id,
        }
    }

    /// Count total `UiNode` instances in this subtree.
    pub fn node_count(&self) -> usize {
        match self {
            UiNode::Panel { children, .. } => {
                1 + children.iter().map(UiNode::node_count).sum::<usize>()
            }
            UiNode::Toolbar { items, .. } => {
                1 + items.iter().map(UiNode::node_count).sum::<usize>()
            }
            _ => 1,
        }
    }

    /// Serialize this UI tree to JSON for crossing the plugin/UI boundary.
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    /// Deserialize a `UiNode` tree from JSON.
    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_dsl_all_variants_json_roundtrip() {
        let root = UiNode::Panel {
            id: "gitlab-mr".to_string(),
            title: "GitLab Merge Request !42".to_string(),
            children: vec![
                UiNode::Toolbar {
                    id: "mr-toolbar".to_string(),
                    items: vec![
                        UiNode::ActionButton {
                            id: "btn-approve".to_string(),
                            label: "Approve".to_string(),
                            action_id: "gitlab.mr.approve".to_string(),
                            style: ButtonStyle::Primary,
                            disabled: false,
                        },
                        UiNode::Badge {
                            id: "pipeline-badge".to_string(),
                            text: "passed".to_string(),
                            tone: BadgeTone::Success,
                        },
                    ],
                },
                UiNode::KeyValue {
                    id: "mr-meta".to_string(),
                    entries: vec![
                        KeyValueEntry {
                            key: "Author".to_string(),
                            value: "alice".to_string(),
                        },
                        KeyValueEntry {
                            key: "Target".to_string(),
                            value: "main".to_string(),
                        },
                    ],
                },
                UiNode::Tree {
                    id: "changed-files".to_string(),
                    nodes: vec![TreeItem {
                        id: "dir-src".to_string(),
                        label: "src".to_string(),
                        icon: Some("folder".to_string()),
                        action_id: None,
                        expanded: true,
                        children: vec![TreeItem {
                            id: "file-main".to_string(),
                            label: "main.go".to_string(),
                            icon: Some("go".to_string()),
                            action_id: Some("editor.open:src/main.go".to_string()),
                            expanded: false,
                            children: vec![],
                        }],
                    }],
                },
                UiNode::Table {
                    id: "jobs-table".to_string(),
                    columns: vec!["Stage".into(), "Job".into(), "Status".into()],
                    rows: vec![vec!["test".into(), "cargo-test".into(), "passed".into()]],
                },
                UiNode::List {
                    id: "discussions".to_string(),
                    items: vec![ListItem {
                        id: "thread-1".to_string(),
                        label: "Check error handling".to_string(),
                        detail: Some("src/main.go:42".to_string()),
                        badge: Some("unresolved".to_string()),
                        action_id: Some("gitlab.thread.open:1".to_string()),
                    }],
                },
                UiNode::Markdown {
                    id: "mr-desc".to_string(),
                    content: "## Summary\nAdds remote RPC framing.".to_string(),
                },
                UiNode::Diff {
                    id: "mr-diff".to_string(),
                    title: "src/main.go".to_string(),
                    old_label: "a/src/main.go".to_string(),
                    new_label: "b/src/main.go".to_string(),
                    unified_diff: "@@ -1,1 +1,2 @@\n package main\n+// ok\n".to_string(),
                },
            ],
        };

        assert_eq!(root.id(), "gitlab-mr");
        assert_eq!(root.node_count(), 10);

        let json = root.to_json().expect("serialize ui dsl");
        let parsed = UiNode::from_json(&json).expect("deserialize ui dsl");
        assert_eq!(parsed, root);
    }
}
