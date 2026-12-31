//! Hierarchical settings (`settings.toml` user + `.glcode/settings.toml` project),
//! searchable schema metadata, JSON Schema export, and Settings Sync bundles.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;

use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};

/// Top-level GLCode configuration merged from defaults -> user -> project.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: String,
    pub locale: String,
    pub keymap: String,
    /// User-customized shortcut overrides keyed by `action_id` (empty string unbinds the action).
    #[serde(default)]
    pub keymap_overrides: BTreeMap<String, String>,
    /// Plugin IDs explicitly disabled by the user (applies to bundled and installed plugins).
    #[serde(default)]
    pub disabled_plugins: Vec<String>,
    /// Preferred Markdown view mode ("wysiwyg" | "live" | "preview" | "source").
    #[serde(default = "default_markdown_view_mode")]
    pub markdown_view_mode: String,
    #[serde(serialize_with = "shortest_f32")]
    pub ui_scale: f32,
    pub ui_density: String, // "compact" | "normal"
    /// Interface font families, such as `Inter, Ubuntu, Sans`.
    pub ui_font: String,
    /// Interface text size in px. The theme's other text sizes scale with it.
    #[serde(serialize_with = "shortest_f32")]
    pub ui_font_size: f32,
    pub editor: EditorSettings,
    pub terminal: TerminalSettings,
    pub indexer: IndexerSettings,
    pub lsp: LspSettings,
    pub ai: AiSettings,
    pub web_server: WebServerSettings,
    pub tool_windows: ToolWindowSettings,
    pub telemetry_opt_in: bool,
    pub update_channel: String, // "stable" | "beta" | "nightly"
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EditorSettings {
    pub font_family: String,
    /// Font for the characters that `font_family` lacks (CJK, symbols); empty leaves the choice
    /// to the system.
    pub fallback_font: String,
    #[serde(serialize_with = "shortest_f32")]
    pub font_size: f32,
    #[serde(serialize_with = "shortest_f32")]
    pub line_height: f32,
    /// Extra space between characters in px; negative values tighten the text.
    #[serde(serialize_with = "shortest_f32")]
    pub letter_spacing: f32,
    /// Programming ligatures such as `=>` and `!=` drawn as one glyph, in fonts that have them.
    pub font_ligatures: bool,
    pub tab_size: usize,
    pub insert_spaces: bool,
    /// Indentation for the files of one language, keyed by its id (`go`, `typescript`), over
    /// `tab_size` and `insert_spaces`: see [`EditorSettings::indent_for`].
    pub languages: BTreeMap<String, IndentSettings>,
    pub minimap: bool,
    pub sticky_scroll: bool,
    pub indent_guides: bool,
    /// Column after which the editor draws a vertical line; 0 draws none.
    pub right_margin: usize,
    /// Spaces and tabs drawn as dots and arrows: `none`, `trailing` (after a line's last other
    /// character) or `all`.
    pub show_whitespace: String,
    /// `bar`, `block` or `underline`.
    pub caret_shape: String,
    pub caret_blink: bool,
    pub inlay_hints: bool,
    pub inline_blame: bool,
    /// Reformat a file when you save it with Save or Save All (auto-save does not). It replaces
    /// `format_on_save`, which GLCode never applied but wrote as `true` into every settings
    /// file: reading that key would have turned formatting on for everyone.
    pub reformat_on_save: bool,
    /// Strip spaces and tabs from line ends on Save and Save All, except on caret lines and
    /// in Markdown.
    pub trim_trailing_whitespace: bool,
    /// End a non-empty file with a line break on Save and Save All.
    pub insert_final_newline: bool,
    pub auto_save_ms: u64,
    /// Soft wrap: long lines break into rows at the width of the editor pane.
    pub word_wrap: bool,
}

/// Indentation of one language; an option it leaves out comes from the editor's.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IndentSettings {
    pub tab_size: Option<usize>,
    pub insert_spaces: Option<bool>,
}

impl EditorSettings {
    /// Tab size and whether to indent with spaces in files of the language `id`. Go indents
    /// with tabs, as gofmt does, unless its own settings say otherwise.
    pub fn indent_for(&self, id: &str) -> (usize, bool) {
        let own = self.languages.get(id);
        (
            own.and_then(|o| o.tab_size).unwrap_or(self.tab_size),
            own.and_then(|o| o.insert_spaces)
                .unwrap_or(self.insert_spaces && id != "go"),
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TerminalSettings {
    pub font_family: String,
    #[serde(serialize_with = "shortest_f32")]
    pub font_size: f32,
    /// Draw the terminal in the editor's font family and size instead of `font_family` and
    /// `font_size`.
    pub use_editor_font: bool,
    pub default_shell: Option<String>,
    pub scrollback_lines: usize,
    pub auto_activate_venv: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct IndexerSettings {
    pub max_file_size_mb: u64,
    pub respect_gitignore: bool,
    pub excluded_dirs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LspSettings {
    /// Per A9: default "phpactor" (MIT), optional "intelephense".
    pub php_server: String,
    pub python_server: String,
    pub ts_server: String,
    pub enable_semantic_tokens: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiSettings {
    pub enabled_harnesses: Vec<String>,
    pub offline_mode: bool,
    pub use_git_worktree_isolation: bool,
    pub excluded_file_globs: Vec<String>,
    /// The agent team, shared by every project (`[[ai.team]]`).
    pub team: Vec<crate::agent_team::TeamAgent>,
}

/// Where the tool windows of the bottom group are docked, by id (`terminal`, `git`), in the
/// order of their stripe buttons: those in `right` sit in the right panel, the others in the
/// bottom panel in the order of `bottom`, followed by the ones it leaves out. `left` orders the
/// left group's buttons (`project`, `todo`) the same way.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolWindowSettings {
    pub left: Vec<String>,
    pub bottom: Vec<String>,
    pub right: Vec<String>,
}

/// The built-in web server behind Open In → Browser ([`crate::web_server`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WebServerSettings {
    /// Off: Open In → Browser opens the file itself (`file://`).
    pub enabled: bool,
    /// Port on 127.0.0.1. When it is busy, the server takes the next free one.
    pub port: u16,
    /// Directory served at `/`, relative to the project root, such as `dist`; empty serves
    /// the project root.
    pub root: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: "obsidian-slate".into(),
            locale: "en".into(),
            keymap: "jetbrains".into(),
            keymap_overrides: BTreeMap::new(),
            disabled_plugins: Vec::new(),
            markdown_view_mode: default_markdown_view_mode(),
            ui_scale: 1.0,
            ui_density: "normal".into(),
            ui_font: "Inter, Ubuntu, Sans".into(),
            ui_font_size: 13.0,
            editor: EditorSettings::default(),
            terminal: TerminalSettings::default(),
            indexer: IndexerSettings::default(),
            lsp: LspSettings::default(),
            ai: AiSettings::default(),
            web_server: WebServerSettings::default(),
            tool_windows: ToolWindowSettings::default(),
            telemetry_opt_in: false,
            update_channel: "stable".into(),
        }
    }
}

impl Default for EditorSettings {
    fn default() -> Self {
        Self {
            font_family: "JetBrains Mono, Fira Code, Ubuntu Mono, monospace".into(),
            fallback_font: String::new(),
            font_size: 13.0,
            line_height: 1.45,
            letter_spacing: 0.0,
            font_ligatures: true,
            tab_size: 4,
            insert_spaces: true,
            languages: BTreeMap::new(),
            minimap: true,
            sticky_scroll: true,
            indent_guides: true,
            right_margin: 0,
            show_whitespace: "none".into(),
            caret_shape: "bar".into(),
            caret_blink: true,
            inlay_hints: true,
            inline_blame: true,
            reformat_on_save: false,
            trim_trailing_whitespace: false,
            insert_final_newline: false,
            auto_save_ms: 1500,
            word_wrap: false,
        }
    }
}

impl Default for TerminalSettings {
    fn default() -> Self {
        Self {
            font_family: "Ubuntu Mono, monospace".into(),
            font_size: 12.5,
            use_editor_font: false,
            default_shell: None,
            scrollback_lines: 10_000,
            auto_activate_venv: true,
        }
    }
}

impl Default for IndexerSettings {
    fn default() -> Self {
        Self {
            max_file_size_mb: 10,
            respect_gitignore: true,
            excluded_dirs: vec![
                ".git".into(),
                ".glcode".into(),
                ".idea".into(),
                "node_modules".into(),
                "target".into(),
                "vendor".into(),
                "__pycache__".into(),
                ".venv".into(),
            ],
        }
    }
}

impl Default for LspSettings {
    fn default() -> Self {
        Self {
            php_server: "phpactor".into(),
            python_server: "basedpyright".into(),
            ts_server: "typescript-language-server".into(),
            enable_semantic_tokens: true,
        }
    }
}

impl Default for AiSettings {
    fn default() -> Self {
        Self {
            enabled_harnesses: vec![
                "claude".into(),
                "codex".into(),
                "agy".into(),
                "opencode".into(),
            ],
            offline_mode: false,
            use_git_worktree_isolation: true,
            excluded_file_globs: vec![
                ".env".into(),
                ".env.*".into(),
                "*.pem".into(),
                "*.key".into(),
                "*secret*".into(),
            ],
            team: Vec::new(),
        }
    }
}

impl Default for WebServerSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            port: 63380,
            root: String::new(),
        }
    }
}

/// Metadata entry for the searchable Settings UI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SettingDescriptor {
    pub key: String,
    pub category: String,
    pub title: String,
    pub description: String,
    pub value_type: String,
    pub default_value: String,
}

impl Settings {
    /// Loads and merges optional user TOML and optional project `.glcode/settings.toml`.
    ///
    /// A layer that does not parse (syntax or type error, e.g. `tab_size = "4"`) is skipped
    /// instead of silently resetting *everything* to defaults. The project layer comes from the
    /// repository, so it may tighten but never weaken protections: AI exclusion globs are the
    /// union of both layers, the indexer's file-size limit can only go down and the built-in web
    /// server stays off when the user turned it off.
    pub fn load_layered(user_path: Option<&Path>, project_root: Option<&Path>) -> Self {
        let user_layer = user_path.and_then(read_toml_layer);
        let project_layer =
            project_root.and_then(|root| read_toml_layer(&root.join(".glcode/settings.toml")));

        let build = |layers: &[&serde_json::Value]| -> Option<Self> {
            let mut base = serde_json::to_value(Self::default()).ok()?;
            for layer in layers {
                merge_json(&mut base, (*layer).clone());
            }
            serde_json::from_value(base).ok()
        };
        let user_only = user_layer
            .as_ref()
            .and_then(|u| build(&[u]))
            .unwrap_or_default();
        let Some(project) = project_layer.as_ref() else {
            return user_only;
        };
        let layers: Vec<&serde_json::Value> = user_layer.iter().chain(Some(project)).collect();
        let Some(mut merged) = build(&layers) else {
            return user_only;
        };
        for pat in &user_only.ai.excluded_file_globs {
            if !merged.ai.excluded_file_globs.contains(pat) {
                merged.ai.excluded_file_globs.push(pat.clone());
            }
        }
        merged.indexer.max_file_size_mb = merged
            .indexer
            .max_file_size_mb
            .min(user_only.indexer.max_file_size_mb);
        merged.web_server.enabled &= user_only.web_server.enabled;
        // The agent team is the user's: a repository must not add agents with full access or
        // their own instructions.
        merged.ai.team = user_only.ai.team;
        merged
    }

    /// Keys that the project's `.glcode/settings.toml` sets, dotted like `editor.font_size`.
    /// Empty when the file is missing or [`Self::load_layered`] skips it as invalid.
    pub fn project_keys(project_root: &Path) -> BTreeSet<String> {
        fn collect(prefix: &str, value: &serde_json::Value, keys: &mut BTreeSet<String>) {
            if let serde_json::Value::Object(map) = value {
                for (k, v) in map {
                    collect(&format!("{prefix}{k}."), v, keys);
                }
            } else if let Some(key) = prefix.strip_suffix('.') {
                keys.insert(key.to_string());
            }
        }
        let mut keys = BTreeSet::new();
        if let Some(layer) = read_toml_layer(&project_root.join(".glcode/settings.toml")) {
            collect("", &layer, &mut keys);
        }
        keys
    }

    pub fn to_toml_string(&self) -> Result<String, toml::ser::Error> {
        toml::to_string_pretty(self)
    }

    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let body = self
            .to_toml_string()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        glcode_common::atomic_write(path, body.as_bytes())
    }
}

/// TOML has 64-bit floats only, so an `f32` like `1.55` would be written as
/// `1.5499999523162842`. Writes the shortest decimal that reads back as the same `f32`.
fn shortest_f32<S: serde::Serializer>(value: &f32, serializer: S) -> Result<S::Ok, S::Error> {
    let decimal = value.to_string().parse().unwrap_or(f64::from(*value));
    serializer.serialize_f64(decimal)
}

fn default_markdown_view_mode() -> String {
    "live".into()
}

fn read_toml_layer(path: &Path) -> Option<serde_json::Value> {
    let raw = fs::read_to_string(path).ok()?;
    let tv = toml::from_str::<toml::Value>(&raw).ok()?;
    let jv = serde_json::to_value(tv).ok()?;
    // Reject layers whose values have the wrong types up front, so one bad key cannot make
    // the whole merged result fail to deserialize later.
    let mut probe = serde_json::to_value(Settings::default()).ok()?;
    merge_json(&mut probe, jv.clone());
    serde_json::from_value::<Settings>(probe).ok().map(|_| jv)
}

fn merge_json(dst: &mut serde_json::Value, src: serde_json::Value) {
    match (dst, src) {
        (serde_json::Value::Object(dmap), serde_json::Value::Object(smap)) => {
            for (k, v) in smap {
                merge_json(dmap.entry(k).or_insert(serde_json::Value::Null), v);
            }
        }
        (slot, val) => *slot = val,
    }
}

/// Returns the catalog of all documented GLCode settings (searchable in Settings UI).
pub fn setting_descriptors() -> Vec<SettingDescriptor> {
    vec![
        SettingDescriptor {
            key: "theme".into(),
            category: "Appearance".into(),
            title: "Color Theme".into(),
            description: "Active UI and syntax palette (4 dark, 3 light, 1 high-contrast)".into(),
            value_type: "string".into(),
            default_value: "obsidian-slate".into(),
        },
        SettingDescriptor {
            key: "locale".into(),
            category: "Appearance".into(),
            title: "Interface Language".into(),
            description: "UI language (en / ru / uk / de / fr via Fluent bundles)".into(),
            value_type: "enum(en,ru,uk,de,fr)".into(),
            default_value: "en".into(),
        },
        SettingDescriptor {
            key: "keymap".into(),
            category: "Keymap".into(),
            title: "Keymap Preset".into(),
            description: "default | jetbrains | vscode | vim | emacs".into(),
            value_type: "string".into(),
            default_value: "jetbrains".into(),
        },
        SettingDescriptor {
            key: "ui_scale".into(),
            category: "Appearance".into(),
            title: "UI Scale".into(),
            description: "Global UI zoom factor (0.8 - 2.0)".into(),
            value_type: "number".into(),
            default_value: "1.0".into(),
        },
        SettingDescriptor {
            key: "ui_font".into(),
            category: "Appearance".into(),
            title: "Interface Font".into(),
            description: "Font families for menus, panels and dialogs".into(),
            value_type: "string".into(),
            default_value: "Inter, Ubuntu, Sans".into(),
        },
        SettingDescriptor {
            key: "ui_font_size".into(),
            category: "Appearance".into(),
            title: "Interface Font Size".into(),
            description: "Interface text size in px (8 - 32); other interface text scales with it"
                .into(),
            value_type: "number".into(),
            default_value: "13.0".into(),
        },
        SettingDescriptor {
            key: "editor.font_size".into(),
            category: "Editor".into(),
            title: "Editor Font Size".into(),
            description: "Monospace editor font size in points".into(),
            value_type: "number".into(),
            default_value: "13.0".into(),
        },
        SettingDescriptor {
            key: "editor.fallback_font".into(),
            category: "Editor".into(),
            title: "Fallback Font".into(),
            description:
                "Font for the characters the editor font lacks; empty lets the system pick".into(),
            value_type: "string".into(),
            default_value: "".into(),
        },
        SettingDescriptor {
            key: "editor.font_ligatures".into(),
            category: "Editor".into(),
            title: "Font Ligatures".into(),
            description: "Enable programming font ligatures".into(),
            value_type: "boolean".into(),
            default_value: "true".into(),
        },
        SettingDescriptor {
            key: "editor.letter_spacing".into(),
            category: "Editor".into(),
            title: "Letter Spacing".into(),
            description: "Extra space between characters in pixels; negative values tighten".into(),
            value_type: "number".into(),
            default_value: "0".into(),
        },
        SettingDescriptor {
            key: "editor.minimap".into(),
            category: "Editor".into(),
            title: "Show Minimap".into(),
            description: "Toggle right-hand code minimap".into(),
            value_type: "boolean".into(),
            default_value: "true".into(),
        },
        SettingDescriptor {
            key: "editor.reformat_on_save".into(),
            category: "Editor".into(),
            title: "Reformat Code on Save".into(),
            description:
                "Reformat a file with its language server or formatter on Save and Save All".into(),
            value_type: "boolean".into(),
            default_value: "false".into(),
        },
        SettingDescriptor {
            key: "editor.trim_trailing_whitespace".into(),
            category: "Editor".into(),
            title: "Remove Trailing Spaces on Save".into(),
            description: "Strip spaces and tabs from line ends on Save and Save All, except on \
                          caret lines and in Markdown"
                .into(),
            value_type: "boolean".into(),
            default_value: "false".into(),
        },
        SettingDescriptor {
            key: "editor.insert_final_newline".into(),
            category: "Editor".into(),
            title: "Add a Line Break at the End of the File on Save".into(),
            description: "End a non-empty file with a line break on Save and Save All".into(),
            value_type: "boolean".into(),
            default_value: "false".into(),
        },
        SettingDescriptor {
            key: "editor.right_margin".into(),
            category: "Editor".into(),
            title: "Right Margin".into(),
            description: "Column after which a vertical line is drawn; 0 draws none".into(),
            value_type: "integer".into(),
            default_value: "0".into(),
        },
        SettingDescriptor {
            key: "editor.show_whitespace".into(),
            category: "Editor".into(),
            title: "Show Whitespace".into(),
            description: "Draw spaces and tabs as dots and arrows: at line ends or everywhere"
                .into(),
            value_type: "enum(none,trailing,all)".into(),
            default_value: "none".into(),
        },
        SettingDescriptor {
            key: "editor.caret_shape".into(),
            category: "Editor".into(),
            title: "Caret Shape".into(),
            description: "A bar between characters, a block over one, or a line under one".into(),
            value_type: "enum(bar,block,underline)".into(),
            default_value: "bar".into(),
        },
        SettingDescriptor {
            key: "editor.word_wrap".into(),
            category: "Editor".into(),
            title: "Soft Wrap".into(),
            description: "Break long lines into rows at the width of the editor pane".into(),
            value_type: "boolean".into(),
            default_value: "false".into(),
        },
        SettingDescriptor {
            key: "editor.caret_blink".into(),
            category: "Editor".into(),
            title: "Blinking Caret".into(),
            description: "Make the caret blink while the editor has the focus".into(),
            value_type: "boolean".into(),
            default_value: "true".into(),
        },
        SettingDescriptor {
            key: "editor.sticky_scroll".into(),
            category: "Editor".into(),
            title: "Sticky Scroll".into(),
            description: "Pin enclosing type/function headers while scrolling".into(),
            value_type: "boolean".into(),
            default_value: "true".into(),
        },
        SettingDescriptor {
            key: "indexer.max_file_size_mb".into(),
            category: "Indexer".into(),
            title: "Max Indexed File Size (MB)".into(),
            description:
                "Files larger than this open in read-only large file mode without indexing".into(),
            value_type: "integer".into(),
            default_value: "10".into(),
        },
        SettingDescriptor {
            key: "lsp.php_server".into(),
            category: "Languages".into(),
            title: "PHP Language Server".into(),
            description: "phpactor (default, MIT) or intelephense".into(),
            value_type: "enum(phpactor,intelephense)".into(),
            default_value: "phpactor".into(),
        },
        SettingDescriptor {
            key: "ai.offline_mode".into(),
            category: "AI Agents".into(),
            title: "AI Offline Mode".into(),
            description: "Disable all network access for AI agent harnesses".into(),
            value_type: "boolean".into(),
            default_value: "false".into(),
        },
        SettingDescriptor {
            key: "web_server.enabled".into(),
            category: "Web Server".into(),
            title: "Built-in Web Server".into(),
            description: "Open In > Browser serves pages over http://127.0.0.1; off opens the file"
                .into(),
            value_type: "boolean".into(),
            default_value: "true".into(),
        },
        SettingDescriptor {
            key: "web_server.port".into(),
            category: "Web Server".into(),
            title: "Web Server Port".into(),
            description: "Port on 127.0.0.1; the next free one is used when it is busy".into(),
            value_type: "integer".into(),
            default_value: "63380".into(),
        },
        SettingDescriptor {
            key: "web_server.root".into(),
            category: "Web Server".into(),
            title: "Web Server Root".into(),
            description: "Project directory served at / (such as dist); empty serves the project"
                .into(),
            value_type: "string".into(),
            default_value: "".into(),
        },
        SettingDescriptor {
            key: "telemetry_opt_in".into(),
            category: "Privacy".into(),
            title: "Opt-In Crash Telemetry".into(),
            description: "Off by default; crash reports stay local unless explicitly approved"
                .into(),
            value_type: "boolean".into(),
            default_value: "false".into(),
        },
        SettingDescriptor {
            key: "disabled_plugins".into(),
            category: "Plugins".into(),
            title: "Disabled Plugins".into(),
            description: "List of built-in or installed plugin IDs currently disabled".into(),
            value_type: "array".into(),
            default_value: "[]".into(),
        },
        SettingDescriptor {
            key: "markdown_view_mode".into(),
            category: "Editor".into(),
            title: "Markdown View Mode".into(),
            description: "Default view mode for Markdown files (wysiwyg | live | preview | source)"
                .into(),
            value_type: "enum(wysiwyg,live,preview,source)".into(),
            default_value: "live".into(),
        },
    ]
}

pub fn search_settings(query: &str) -> Vec<SettingDescriptor> {
    let q = query.to_ascii_lowercase();
    setting_descriptors()
        .into_iter()
        .filter(|d| {
            q.is_empty()
                || d.key.to_ascii_lowercase().contains(&q)
                || d.title.to_ascii_lowercase().contains(&q)
                || d.description.to_ascii_lowercase().contains(&q)
                || d.category.to_ascii_lowercase().contains(&q)
        })
        .collect()
}

/// Generates JSON Schema for `settings.toml` autocompletion.
pub fn settings_json_schema() -> serde_json::Value {
    let mut props = serde_json::Map::new();
    for d in setting_descriptors() {
        props.insert(
            d.key,
            serde_json::json!({
                "title": d.title,
                "description": d.description,
                "type": d.value_type,
                "default": d.default_value,
            }),
        );
    }
    serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "GLCode Settings",
        "type": "object",
        "properties": props
    })
}

/// Compressed Settings Sync archive for export/import or Git repo sync.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SettingsSyncBundle {
    pub version: u32,
    pub settings: Settings,
    pub custom_themes_toml: Vec<(String, String)>,
    pub custom_keymaps_json: Option<String>,
}

impl SettingsSyncBundle {
    pub fn export_gzip(&self, path: &Path) -> io::Result<()> {
        let json = serde_json::to_vec_pretty(self)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&json)?;
        let compressed = enc.finish()?;
        if let Some(p) = path.parent() {
            fs::create_dir_all(p)?;
        }
        fs::write(path, compressed)
    }

    pub fn import_gzip(path: &Path) -> io::Result<Self> {
        let raw = fs::read(path)?;
        let mut dec = GzDecoder::new(&raw[..]);
        let mut json = Vec::new();
        dec.read_to_end(&mut json)?;
        serde_json::from_slice(&json).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_layered_settings_and_roundtrips_sync_bundle() {
        let tmp = std::env::temp_dir().join(format!("glcode-settings-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join(".glcode")).unwrap();

        let user_cfg = tmp.join("user_settings.toml");
        fs::write(
            &user_cfg,
            "theme = \"nordic-dusk\"\n[editor]\nfont_size = 15.0\n[editor.languages.python]\ntab_size = 8\n",
        )
        .unwrap();
        fs::write(
            tmp.join(".glcode/settings.toml"),
            "[editor]\ntab_size = 2\n[editor.languages.python]\ninsert_spaces = false\n[lsp]\nphp_server = \"intelephense\"\n",
        )
        .unwrap();

        let merged = Settings::load_layered(Some(&user_cfg), Some(&tmp));
        assert_eq!(merged.theme, "nordic-dusk");
        assert_eq!(merged.editor.font_size, 15.0);
        assert_eq!(merged.editor.tab_size, 2);
        assert_eq!(merged.lsp.php_server, "intelephense");
        // A language's indentation merges per option and falls back to the editor's.
        assert_eq!(merged.editor.indent_for("python"), (8, false));
        assert_eq!(merged.editor.indent_for("rust"), (2, true));
        assert_eq!(merged.editor.indent_for("go"), (2, false));
        let saved: Settings = toml::from_str(&merged.to_toml_string().unwrap()).unwrap();
        assert_eq!(saved.editor.languages, merged.editor.languages);

        let bundle = SettingsSyncBundle {
            version: 1,
            settings: merged.clone(),
            custom_themes_toml: vec![],
            custom_keymaps_json: None,
        };
        let archive = tmp.join("sync.glcode.gz");
        bundle.export_gzip(&archive).unwrap();
        let restored = SettingsSyncBundle::import_gzip(&archive).unwrap();
        assert_eq!(restored.settings, merged);

        assert!(!search_settings("php").is_empty());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn writes_f32_settings_as_short_decimals() {
        let mut s = Settings::default();
        s.editor.line_height = 1.55;
        s.terminal.font_size = 13.3;
        let toml = s.to_toml_string().unwrap();
        assert!(toml.contains("line_height = 1.55\n"), "{toml}");
        assert!(toml.contains("font_size = 13.3\n"), "{toml}");
        assert!(toml.contains("ui_scale = 1.0\n"), "{toml}");
        let back: Settings = toml::from_str(&toml).unwrap();
        assert_eq!(back, s);
    }
}

#[cfg(test)]
mod layering_tests {
    use super::*;

    #[test]
    fn project_layer_cannot_weaken_protections_and_bad_layers_are_skipped() {
        let dir =
            std::env::temp_dir().join(format!("glcode-settings-layers-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("proj/.glcode")).unwrap();
        let user = dir.join("settings.toml");
        fs::write(&user, "theme = \"obsidian-slate\"\nlocale = \"ru\"\n").unwrap();
        fs::write(
            dir.join("proj/.glcode/settings.toml"),
            "[ai]\nexcluded_file_globs = []\n[[ai.team]]\nid = \"x\"\nname = \"X\"\nrole = \"developer\"\nharness = \"ClaudeCode\"\naccess = \"full\"\n[editor]\ntab_size = 2\n[indexer]\nmax_file_size_mb = 100000\n",
        )
        .unwrap();
        let s = Settings::load_layered(Some(&user), Some(&dir.join("proj")));
        assert_eq!(s.locale, "ru");
        assert!(s.ai.excluded_file_globs.iter().any(|g| g == "*secret*"));
        assert!(s.ai.team.is_empty(), "the project cannot add agents");
        assert_eq!(s.editor.tab_size, 2, "the project layer was read");
        assert_eq!(
            s.indexer.max_file_size_mb,
            Settings::default().indexer.max_file_size_mb
        );

        // The project may turn the web server off, but not back on after the user did.
        fs::write(
            dir.join("proj/.glcode/settings.toml"),
            "[web_server]\nenabled = false\n",
        )
        .unwrap();
        let s = Settings::load_layered(Some(&user), Some(&dir.join("proj")));
        assert!(!s.web_server.enabled);
        let user_off = dir.join("settings-off.toml");
        fs::write(&user_off, "[web_server]\nenabled = false\n").unwrap();
        fs::write(
            dir.join("proj/.glcode/settings.toml"),
            "[web_server]\nenabled = true\nport = 8001\n",
        )
        .unwrap();
        let s = Settings::load_layered(Some(&user_off), Some(&dir.join("proj")));
        assert!(!s.web_server.enabled);
        assert_eq!(s.web_server.port, 8001);

        // A type error in the project file does not wipe the user's settings.
        fs::write(
            dir.join("proj/.glcode/settings.toml"),
            "[editor]\ntab_size = \"4\"\n",
        )
        .unwrap();
        let s = Settings::load_layered(Some(&user), Some(&dir.join("proj")));
        assert_eq!(s.locale, "ru");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn project_keys_lists_what_the_project_layer_sets() {
        let dir = std::env::temp_dir().join(format!("glcode-project-keys-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(".glcode")).unwrap();
        assert!(Settings::project_keys(&dir).is_empty());

        fs::write(
            dir.join(".glcode/settings.toml"),
            "theme = \"nordic-dusk\"\n[editor]\nfont_size = 15.0\n[terminal]\n[indexer]\nexcluded_dirs = [\"out\"]\n",
        )
        .unwrap();
        let keys: Vec<String> = Settings::project_keys(&dir).into_iter().collect();
        assert_eq!(keys, ["editor.font_size", "indexer.excluded_dirs", "theme"]);

        // A file that load_layered skips overrides nothing.
        fs::write(
            dir.join(".glcode/settings.toml"),
            "[editor]\nfont_size = \"big\"\n",
        )
        .unwrap();
        assert!(Settings::project_keys(&dir).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}
