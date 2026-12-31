//! Keymap presets (Default, JetBrains, VS Code, Vim, Emacs), customizable overrides,
//! Double-Shift detector, and built-in Vim modal state machine.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum KeymapPreset {
    Default,
    JetBrains,
    VsCode,
    Vim,
    Emacs,
}

impl KeymapPreset {
    pub fn parse(s: &str) -> Self {
        match s.to_ascii_lowercase().as_str() {
            "jetbrains" | "jb" | "idea" => Self::JetBrains,
            "vscode" | "code" => Self::VsCode,
            "vim" => Self::Vim,
            "emacs" => Self::Emacs,
            _ => Self::Default,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::JetBrains => "jetbrains",
            Self::VsCode => "vscode",
            Self::Vim => "vim",
            Self::Emacs => "emacs",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyBinding {
    pub shortcut: String,
    pub action_id: String,
    pub description: String,
    #[serde(default)]
    pub category: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Keymap {
    pub preset: KeymapPreset,
    pub bindings: Vec<KeyBinding>,
}

/// Normalizes alias action IDs used in different modules to the canonical keymap action ID.
pub fn canonical_action_id(action_id: &str) -> &str {
    match action_id {
        "glcode.gotoDefinition" => "glcode.gotoDeclaration",
        "glcode.contextActions" | "glcode.quickFix" => "glcode.showContextActions",
        "glcode.refactorRename" => "glcode.rename",
        "glcode.refactorChangeSignature" => "glcode.changeSignature",
        "glcode.refactorExtractVariable" => "glcode.extractVariable",
        "glcode.refactorExtractConstant" => "glcode.extractConstant",
        "glcode.refactorExtractMethod" => "glcode.extractMethod",
        "glcode.refactorExtractParameter" => "glcode.extractParameter",
        "glcode.refactorExtractField" => "glcode.extractField",
        "glcode.refactorInline" => "glcode.inlineSymbol",
        "glcode.refactorSafeDelete" => "glcode.safeDelete",
        "glcode.refactorMove" => "glcode.moveSymbol",
        "glcode.refactorCopy" => "glcode.copyClassOrFile",
        "glcode.refactorUnwrap" => "glcode.unwrapStatement",
        "glcode.reformatCode" => "glcode.formatDocument",
        "glcode.insertLiveTemplate" => "glcode.liveTemplate",
        "glcode.toggleBookmarksWindow" => "glcode.toggleBookmarks",
        "glcode.synchronize" => "glcode.reloadFromDisk",
        other => other,
    }
}

/// Formats a key combination into a canonical shortcut string such as `"Ctrl+Alt+Shift+T"`.
pub fn canonicalize_shortcut(ctrl: bool, alt: bool, shift: bool, key: &str) -> String {
    let mut parts = Vec::with_capacity(4);
    if ctrl {
        parts.push("Ctrl");
    }
    if alt {
        parts.push("Alt");
    }
    if shift {
        parts.push("Shift");
    }
    if !key.is_empty() {
        parts.push(key);
    }
    parts.join("+")
}

impl Keymap {
    pub fn for_preset(preset: KeymapPreset) -> Self {
        let mut bindings = jetbrains_catalog();
        match preset {
            KeymapPreset::JetBrains => {}
            KeymapPreset::VsCode => {
                // VS Code ergonomics on top of the full action catalog (keeping zero conflicts).
                let overrides: &[(&str, &str)] = &[
                    ("glcode.actionPalette", "Ctrl+Shift+P"),
                    ("glcode.gotoFile", "Ctrl+P"),
                    ("glcode.parameterInfo", "Ctrl+Shift+Space"),
                    ("glcode.replaceInFiles", "Ctrl+Shift+H"),
                    ("glcode.replaceInFile", "Ctrl+H"),
                    ("glcode.gotoDeclaration", "F12"),
                    ("glcode.gotoImplementation", "Ctrl+F12"),
                    ("glcode.fileStructure", "Ctrl+Shift+O"),
                    ("glcode.rename", "F2"),
                    ("glcode.nextError", "F8"),
                    ("glcode.prevError", "Shift+F8"),
                    ("glcode.toggleTerminal", "Ctrl+`"),
                    ("glcode.toggleProjectTree", "Ctrl+B"),
                    ("glcode.closeTab", "Ctrl+W"),
                    ("glcode.extendSelection", "Alt+Shift+Right"),
                    ("glcode.shrinkSelection", "Alt+Shift+Left"),
                    ("glcode.redo", "Ctrl+Y"),
                    ("glcode.deleteLine", "Ctrl+Shift+K"),
                    ("glcode.selectNextOccurrence", "Ctrl+D"),
                    ("glcode.duplicateLine", "Alt+Shift+Down"),
                    ("glcode.moveLineDown", "Alt+Down"),
                    ("glcode.moveLineUp", "Alt+Up"),
                    ("glcode.nextMethod", ""),
                    ("glcode.prevMethod", ""),
                    ("glcode.formatDocument", "Alt+Shift+F"),
                    ("glcode.showContextActions", "Ctrl+."),
                    ("glcode.openKeymap", "Ctrl+K Ctrl+S"),
                    ("glcode.openSettings", "Ctrl+,"),
                ];
                apply_preset_overrides(&mut bindings, overrides);
            }
            KeymapPreset::Emacs => {
                let overrides: &[(&str, &str)] = &[
                    ("glcode.actionPalette", "Alt+X"),
                    ("glcode.gotoFile", "Ctrl+X Ctrl+F"),
                    ("glcode.saveFile", "Ctrl+X Ctrl+S"),
                    ("glcode.gotoDeclaration", "Alt+."),
                ];
                apply_preset_overrides(&mut bindings, overrides);
            }
            KeymapPreset::Vim | KeymapPreset::Default => {
                let overrides: &[(&str, &str)] = &[("glcode.actionPalette", "Ctrl+Shift+P")];
                apply_preset_overrides(&mut bindings, overrides);
            }
        }
        Self { preset, bindings }
    }

    /// Builds a keymap for `preset` and overlays persisted user overrides (`action_id -> shortcut`).
    pub fn with_overrides(preset: KeymapPreset, overrides: &BTreeMap<String, String>) -> Self {
        let mut km = Self::for_preset(preset);
        for (action_id, shortcut) in overrides {
            km.set_override(action_id, shortcut);
        }
        km
    }

    pub fn resolve(&self, shortcut: &str) -> Option<&str> {
        if shortcut.is_empty() {
            return None;
        }
        self.bindings
            .iter()
            .find(|b| !b.shortcut.is_empty() && b.shortcut.eq_ignore_ascii_case(shortcut))
            .map(|b| b.action_id.as_str())
    }

    pub fn shortcut_for(&self, action_id: &str) -> Option<&str> {
        let canon = canonical_action_id(action_id);
        self.bindings
            .iter()
            .find(|b| b.action_id == canon)
            .map(|b| b.shortcut.as_str())
            .filter(|s| !s.is_empty())
    }

    /// Returns the default shortcut of `action_id` in the active preset (before user overrides).
    pub fn default_shortcut_for(&self, action_id: &str) -> Option<String> {
        let canon = canonical_action_id(action_id);
        Self::for_preset(self.preset)
            .shortcut_for(canon)
            .map(str::to_string)
    }

    /// Returns `true` if `action_id` differs from the active preset's default shortcut.
    pub fn is_customized(&self, action_id: &str) -> bool {
        let canon = canonical_action_id(action_id);
        let cur = self.shortcut_for(canon).unwrap_or("");
        let def = self.default_shortcut_for(canon);
        let def_str = def.as_deref().unwrap_or("");
        !cur.eq_ignore_ascii_case(def_str)
    }

    /// Sets a custom shortcut for `action_id` (empty string unbinds it).
    pub fn set_override(&mut self, action_id: &str, shortcut: &str) {
        let canon = canonical_action_id(action_id);
        if let Some(b) = self.bindings.iter_mut().find(|b| b.action_id == canon) {
            b.shortcut = shortcut.trim().to_string();
        }
    }

    /// Resets `action_id` back to the active preset's default shortcut.
    pub fn reset_action(&mut self, action_id: &str) {
        let canon = canonical_action_id(action_id);
        let def = self.default_shortcut_for(canon).unwrap_or_default();
        self.set_override(canon, &def);
    }

    /// Returns all bindings currently assigned to `shortcut` (for live conflict warnings).
    pub fn actions_for_shortcut(&self, shortcut: &str) -> Vec<&KeyBinding> {
        if shortcut.trim().is_empty() {
            return Vec::new();
        }
        self.bindings
            .iter()
            .filter(|b| !b.shortcut.is_empty() && b.shortcut.eq_ignore_ascii_case(shortcut.trim()))
            .collect()
    }

    /// Detects duplicate non-empty shortcut assignments.
    pub fn find_conflicts(&self) -> Vec<(String, Vec<String>)> {
        let mut by_key: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for b in &self.bindings {
            if b.shortcut.is_empty() {
                continue;
            }
            by_key
                .entry(b.shortcut.to_ascii_lowercase())
                .or_default()
                .push(b.action_id.clone());
        }
        by_key.into_iter().filter(|(_, v)| v.len() > 1).collect()
    }
}

fn apply_preset_overrides(bindings: &mut [KeyBinding], overrides: &[(&str, &str)]) {
    for &(action_id, shortcut) in overrides {
        let canon = canonical_action_id(action_id);
        // If another action in the catalog already owns `shortcut`, unbind it first to avoid conflicts.
        if !shortcut.is_empty() {
            for b in bindings.iter_mut() {
                if b.action_id != canon && b.shortcut.eq_ignore_ascii_case(shortcut) {
                    b.shortcut.clear();
                }
            }
        }
        if let Some(b) = bindings.iter_mut().find(|b| b.action_id == canon) {
            b.shortcut = shortcut.to_string();
        }
    }
}

fn kb(category: &str, shortcut: &str, action_id: &str, description: &str) -> KeyBinding {
    KeyBinding {
        shortcut: shortcut.into(),
        action_id: action_id.into(),
        description: description.into(),
        category: category.into(),
    }
}

fn jetbrains_catalog() -> Vec<KeyBinding> {
    vec![
        // Search & Navigation
        kb(
            "Search & Navigation",
            "Double Shift",
            "glcode.searchEverywhere",
            "Search Everywhere",
        ),
        kb(
            "Search & Navigation",
            "Ctrl+Shift+A",
            "glcode.actionPalette",
            "Find Action",
        ),
        kb(
            "Search & Navigation",
            "Ctrl+Shift+F",
            "glcode.findInFiles",
            "Find in Files",
        ),
        kb(
            "Search & Navigation",
            "Ctrl+Shift+R",
            "glcode.replaceInFiles",
            "Replace in Files",
        ),
        kb(
            "Search & Navigation",
            "Ctrl+F",
            "glcode.findInFile",
            "Find in Current File",
        ),
        kb(
            "Search & Navigation",
            "Ctrl+R",
            "glcode.replaceInFile",
            "Replace in Current File",
        ),
        kb(
            "Search & Navigation",
            "F3",
            "glcode.findNext",
            "Find Next Match",
        ),
        kb(
            "Search & Navigation",
            "Shift+F3",
            "glcode.findPrev",
            "Find Previous Match",
        ),
        kb(
            "Search & Navigation",
            "Ctrl+B",
            "glcode.gotoDeclaration",
            "Go to Declaration or Usages",
        ),
        kb(
            "Search & Navigation",
            "Ctrl+Alt+B",
            "glcode.gotoImplementation",
            "Go to Implementation(s)",
        ),
        kb(
            "Search & Navigation",
            "Ctrl+Shift+B",
            "glcode.gotoTypeDefinition",
            "Go to Type Declaration",
        ),
        kb(
            "Search & Navigation",
            "Alt+F7",
            "glcode.findUsages",
            "Find Usages",
        ),
        kb(
            "Search & Navigation",
            "Ctrl+Alt+F7",
            "glcode.showUsages",
            "Show Usages Popup",
        ),
        kb(
            "Search & Navigation",
            "Ctrl+N",
            "glcode.gotoType",
            "Go to Class / Type",
        ),
        kb(
            "Search & Navigation",
            "Ctrl+Shift+N",
            "glcode.gotoFile",
            "Go to File",
        ),
        kb(
            "Search & Navigation",
            "Ctrl+Alt+Shift+N",
            "glcode.gotoSymbol",
            "Go to Symbol",
        ),
        kb(
            "Search & Navigation",
            "Ctrl+F12",
            "glcode.fileStructure",
            "File Structure Popup",
        ),
        kb(
            "Search & Navigation",
            "Ctrl+E",
            "glcode.recentFiles",
            "Recent Files / Switcher",
        ),
        kb(
            "Search & Navigation",
            "Ctrl+Shift+E",
            "glcode.recentLocations",
            "Recent Locations",
        ),
        kb(
            "Search & Navigation",
            "Ctrl+Alt+Left",
            "glcode.navigateBack",
            "Navigate Back",
        ),
        kb(
            "Search & Navigation",
            "Ctrl+Alt+Right",
            "glcode.navigateForward",
            "Navigate Forward",
        ),
        kb(
            "Search & Navigation",
            "Ctrl+Shift+Backspace",
            "glcode.lastEditLocation",
            "Last Edit Location",
        ),
        kb(
            "Search & Navigation",
            "Ctrl+G",
            "glcode.gotoLine",
            "Go to Line / Column",
        ),
        kb(
            "Search & Navigation",
            "F2",
            "glcode.nextError",
            "Next Highlighted Error",
        ),
        kb(
            "Search & Navigation",
            "Shift+F2",
            "glcode.prevError",
            "Previous Highlighted Error",
        ),
        kb(
            "Search & Navigation",
            "Alt+Up",
            "glcode.prevMethod",
            "Previous Method",
        ),
        kb(
            "Search & Navigation",
            "Alt+Down",
            "glcode.nextMethod",
            "Next Method",
        ),
        // Code Sense & Assistance
        kb(
            "Code Sense",
            "Ctrl+Space",
            "glcode.codeCompletion",
            "Basic Code Completion",
        ),
        kb(
            "Code Sense",
            "Ctrl+Q",
            "glcode.quickDoc",
            "Quick Documentation",
        ),
        kb(
            "Code Sense",
            "Ctrl+P",
            "glcode.parameterInfo",
            "Parameter Info",
        ),
        kb(
            "Code Sense",
            "Ctrl+Shift+I",
            "glcode.quickDefinition",
            "Quick Definition",
        ),
        kb(
            "Code Sense",
            "Alt+Enter",
            "glcode.showContextActions",
            "Show Context Actions / Quick Fixes",
        ),
        // Refactoring
        kb(
            "Refactoring",
            "Ctrl+Alt+Shift+T",
            "glcode.refactorThis",
            "Refactor This…",
        ),
        kb("Refactoring", "Shift+F6", "glcode.rename", "Rename Symbol"),
        kb(
            "Refactoring",
            "Ctrl+F6",
            "glcode.changeSignature",
            "Change Signature",
        ),
        kb(
            "Refactoring",
            "Ctrl+Alt+V",
            "glcode.extractVariable",
            "Extract Variable",
        ),
        kb(
            "Refactoring",
            "Ctrl+Alt+C",
            "glcode.extractConstant",
            "Extract Constant",
        ),
        kb(
            "Refactoring",
            "Ctrl+Alt+M",
            "glcode.extractMethod",
            "Extract Method / Function",
        ),
        kb(
            "Refactoring",
            "Ctrl+Alt+P",
            "glcode.extractParameter",
            "Extract Parameter",
        ),
        kb(
            "Refactoring",
            "Ctrl+Alt+F",
            "glcode.extractField",
            "Extract Field / Property",
        ),
        kb(
            "Refactoring",
            "Ctrl+Alt+N",
            "glcode.inlineSymbol",
            "Inline Variable / Method",
        ),
        kb(
            "Refactoring",
            "Alt+Delete",
            "glcode.safeDelete",
            "Safe Delete",
        ),
        kb(
            "Refactoring",
            "F6",
            "glcode.moveSymbol",
            "Move Symbol / File",
        ),
        kb(
            "Refactoring",
            "F5",
            "glcode.copyClassOrFile",
            "Copy File / Class",
        ),
        kb(
            "Refactoring",
            "Ctrl+Shift+Delete",
            "glcode.unwrapStatement",
            "Unwrap / Remove Statement",
        ),
        kb(
            "Refactoring",
            "Ctrl+Alt+O",
            "glcode.optimizeImports",
            "Optimize Imports",
        ),
        kb(
            "Refactoring",
            "Ctrl+Alt+L",
            "glcode.formatDocument",
            "Reformat Code",
        ),
        // Editing & Folding
        kb("Editing", "Ctrl+Z", "glcode.undo", "Undo"),
        kb("Editing", "Ctrl+Shift+Z", "glcode.redo", "Redo"),
        kb("Editing", "Ctrl+X", "glcode.cut", "Cut"),
        kb("Editing", "Ctrl+C", "glcode.copy", "Copy"),
        kb("Editing", "Ctrl+V", "glcode.paste", "Paste"),
        kb("Editing", "Ctrl+A", "glcode.selectAll", "Select All"),
        kb(
            "Editing",
            "Ctrl+D",
            "glcode.duplicateLine",
            "Duplicate Line or Selection",
        ),
        kb("Editing", "Ctrl+Y", "glcode.deleteLine", "Delete Line"),
        kb(
            "Editing",
            "Ctrl+/",
            "glcode.toggleLineComment",
            "Comment with Line Comment",
        ),
        kb(
            "Editing",
            "Ctrl+Shift+/",
            "glcode.toggleBlockComment",
            "Comment with Block Comment",
        ),
        kb(
            "Editing",
            "Ctrl+W",
            "glcode.extendSelection",
            "Extend Selection",
        ),
        kb(
            "Editing",
            "Ctrl+Shift+W",
            "glcode.shrinkSelection",
            "Shrink Selection",
        ),
        kb(
            "Editing",
            "Alt+J",
            "glcode.selectNextOccurrence",
            "Add Selection for Next Occurrence",
        ),
        kb(
            "Editing",
            "Alt+Shift+J",
            "glcode.unselectOccurrence",
            "Unselect Occurrence",
        ),
        kb(
            "Editing",
            "Ctrl+Alt+Shift+J",
            "glcode.selectAllOccurrences",
            "Select All Occurrences",
        ),
        kb(
            "Editing",
            "Alt+Shift+Up",
            "glcode.moveLineUp",
            "Move Line Up",
        ),
        kb(
            "Editing",
            "Alt+Shift+Down",
            "glcode.moveLineDown",
            "Move Line Down",
        ),
        kb(
            "Editing",
            "Ctrl+Shift+Up",
            "glcode.moveStatementUp",
            "Move Statement Up",
        ),
        kb(
            "Editing",
            "Ctrl+Shift+Down",
            "glcode.moveStatementDown",
            "Move Statement Down",
        ),
        kb("Editing", "Ctrl+Shift+J", "glcode.joinLines", "Join Lines"),
        kb(
            "Editing",
            "Ctrl+Shift+U",
            "glcode.toggleCase",
            "Toggle Case",
        ),
        kb(
            "Editing",
            "Ctrl+Shift+Enter",
            "glcode.completeStatement",
            "Complete Current Statement",
        ),
        kb(
            "Editing",
            "Shift+Enter",
            "glcode.startNewLine",
            "Start New Line",
        ),
        kb(
            "Editing",
            "Ctrl+Alt+Enter",
            "glcode.startNewLineBefore",
            "Start New Line Before Current",
        ),
        kb(
            "Editing",
            "Ctrl+Alt+T",
            "glcode.surroundWith",
            "Surround With…",
        ),
        kb(
            "Editing",
            "Ctrl+J",
            "glcode.liveTemplate",
            "Insert Live Template…",
        ),
        kb("Editing", "Alt+Insert", "glcode.generate", "Generate Code…"),
        kb(
            "Folding",
            "Ctrl+-",
            "glcode.foldCollapse",
            "Collapse Code Block",
        ),
        kb(
            "Folding",
            "Ctrl+=",
            "glcode.foldExpand",
            "Expand Code Block",
        ),
        kb(
            "Folding",
            "Ctrl+Shift+-",
            "glcode.foldCollapseAll",
            "Collapse All",
        ),
        kb(
            "Folding",
            "Ctrl+Shift+=",
            "glcode.foldExpandAll",
            "Expand All",
        ),
        // Bookmarks
        kb(
            "Bookmarks",
            "F11",
            "glcode.toggleBookmark",
            "Toggle Bookmark",
        ),
        kb(
            "Bookmarks",
            "Ctrl+F11",
            "glcode.toggleBookmarkMnemonic",
            "Toggle Bookmark with Mnemonic",
        ),
        kb(
            "Bookmarks",
            "Shift+F11",
            "glcode.showBookmarks",
            "Show Bookmarks Popup",
        ),
        // Split, Tabs, Files & Windows
        kb(
            "Window & Tabs",
            "Ctrl+\\",
            "glcode.splitVertical",
            "Split Editor Right (Vertical)",
        ),
        kb(
            "Window & Tabs",
            "Ctrl+Shift+\\",
            "glcode.splitHorizontal",
            "Split Editor Down (Horizontal)",
        ),
        kb(
            "Window & Tabs",
            "Ctrl+Alt+\\",
            "glcode.unsplit",
            "Unsplit Editor",
        ),
        kb(
            "Window & Tabs",
            "Alt+M",
            "glcode.toggleMinimap",
            "Toggle Minimap (Scaled Scroll)",
        ),
        kb(
            "Window & Tabs",
            "Alt+Shift+.",
            "glcode.increaseFontSize",
            "Increase Font Size",
        ),
        kb(
            "Window & Tabs",
            "Alt+Shift+,",
            "glcode.decreaseFontSize",
            "Decrease Font Size",
        ),
        kb(
            "Window & Tabs",
            "",
            "glcode.resetFontSize",
            "Reset Font Size",
        ),
        kb(
            "Window & Tabs",
            "Ctrl+F4",
            "glcode.closeTab",
            "Close Active Tab",
        ),
        kb(
            "Window & Tabs",
            "Ctrl+Tab",
            "glcode.nextTab",
            "Next Editor Tab",
        ),
        kb(
            "Window & Tabs",
            "Ctrl+Shift+Tab",
            "glcode.prevTab",
            "Previous Editor Tab",
        ),
        kb(
            "Window & Tabs",
            "Ctrl+S",
            "glcode.saveFile",
            "Save Active File",
        ),
        kb(
            "Window & Tabs",
            "Ctrl+Shift+S",
            "glcode.saveAll",
            "Save All Files",
        ),
        kb(
            "Window & Tabs",
            "Ctrl+Alt+Y",
            "glcode.reloadFromDisk",
            "Reload All from Disk (Synchronize)",
        ),
        kb(
            "Window & Tabs",
            "",
            "glcode.openInBrowser",
            "Open in Browser",
        ),
        kb(
            "Window & Tabs",
            "Ctrl+Alt+K",
            "glcode.openKeymap",
            "Keymap & Shortcuts Settings",
        ),
        kb(
            "Window & Tabs",
            "Ctrl+Alt+S",
            "glcode.openSettings",
            "Settings…",
        ),
        kb("Window & Tabs", "", "glcode.openPlugins", "Plugins…"),
        kb(
            "Markdown",
            "",
            "glcode.markdown.modeWysiwyg",
            "Markdown: WYSIWYG Visual Editor",
        ),
        kb(
            "Markdown",
            "",
            "glcode.markdown.modeLive",
            "Markdown: Live Split (Code + Preview)",
        ),
        kb(
            "Markdown",
            "",
            "glcode.markdown.modePreview",
            "Markdown: Rendered Preview",
        ),
        kb(
            "Markdown",
            "",
            "glcode.markdown.modeSource",
            "Markdown: Source Code Only",
        ),
        kb(
            "Window & Tabs",
            "Ctrl+Alt+Shift+O",
            "glcode.openProjectNewWindow",
            "Open Project in New Window…",
        ),
        kb(
            "Window & Tabs",
            "",
            "glcode.renameProject",
            "Rename Project Title…",
        ),
        kb(
            "Window & Tabs",
            "",
            "glcode.togglePinTab",
            "Pin / Unpin Active Tab",
        ),
        // Run, VCS & Tool Windows
        kb(
            "Run & VCS",
            "Ctrl+F9",
            "glcode.buildProject",
            "Build Project",
        ),
        kb(
            "Run & VCS",
            "Shift+F10",
            "glcode.run",
            "Run Selected Configuration",
        ),
        kb(
            "Run & VCS",
            "Ctrl+F2",
            "glcode.stopRun",
            "Stop Running Process",
        ),
        kb(
            "Run & VCS",
            "Alt+Shift+F10",
            "glcode.editRunConfigurations",
            "Edit Run/Build Configurations…",
        ),
        kb(
            "Run & VCS",
            "Ctrl+Shift+F10",
            "glcode.runContext",
            "Run Context Configuration",
        ),
        kb(
            "Run & VCS",
            "Ctrl+Shift+F9",
            "glcode.debugContext",
            "Debug Context Configuration",
        ),
        kb(
            "Run & VCS",
            "Ctrl+K",
            "glcode.gitCommit",
            "Git: Commit Changes",
        ),
        kb("Run & VCS", "Ctrl+Shift+K", "glcode.gitPush", "Git: Push…"),
        kb(
            "Run & VCS",
            "Ctrl+T",
            "glcode.gitPull",
            "Git: Pull / Update Project…",
        ),
        kb(
            "Run & VCS",
            "Ctrl+Alt+Shift+F",
            "glcode.gitFetch",
            "Git: Fetch",
        ),
        kb(
            "Run & VCS",
            "Ctrl+Shift+`",
            "glcode.gitBranches",
            "Git: Branches Popup",
        ),
        kb(
            "Run & VCS",
            "Ctrl+Alt+Shift+B",
            "glcode.gitNewBranch",
            "Git: New Branch…",
        ),
        kb(
            "Run & VCS",
            "Ctrl+Alt+A",
            "glcode.gitAdd",
            "Git: Add / Stage File",
        ),
        kb(
            "Run & VCS",
            "Ctrl+Alt+Z",
            "glcode.gitRollback",
            "Git: Rollback Changes…",
        ),
        kb(
            "Run & VCS",
            "Ctrl+Alt+D",
            "glcode.gitDiff",
            "Git: Show Diff",
        ),
        kb(
            "Run & VCS",
            "Ctrl+Alt+Shift+S",
            "glcode.gitStash",
            "Git: Stash Changes…",
        ),
        kb(
            "Tool Windows",
            "Alt+1",
            "glcode.toggleProjectTree",
            "Toggle Project Tool Window",
        ),
        kb(
            "Tool Windows",
            "Alt+2",
            "glcode.toggleBookmarks",
            "Toggle Bookmarks Tool Window",
        ),
        kb(
            "Tool Windows",
            "Alt+3",
            "glcode.toggleTodo",
            "Toggle TODO Tool Window",
        ),
        kb(
            "Tool Windows",
            "Alt+4",
            "glcode.toggleRun",
            "Toggle Run Tool Window",
        ),
        kb(
            "Tool Windows",
            "Alt+5",
            "glcode.toggleEndpoints",
            "Toggle Endpoints Tool Window",
        ),
        kb(
            "Tool Windows",
            "Alt+6",
            "glcode.toggleProblems",
            "Toggle Problems Tool Window",
        ),
        kb(
            "Tool Windows",
            "Alt+7",
            "glcode.toggleStructure",
            "Toggle Structure Tool Window",
        ),
        kb(
            "Tool Windows",
            "Alt+8",
            "glcode.toggleServices",
            "Toggle Services Tool Window",
        ),
        kb(
            "Tool Windows",
            "Alt+9",
            "glcode.toggleGit",
            "Toggle Git Tool Window",
        ),
        kb(
            "Tool Windows",
            "Alt+0",
            "glcode.toggleDatabase",
            "Toggle Database Tool Window",
        ),
        kb(
            "Tool Windows",
            "",
            "glcode.toggleDocker",
            "Toggle Docker Tool Window",
        ),
        kb(
            "Tool Windows",
            "",
            "glcode.toggleAgents",
            "Toggle AI Agents Tool Window",
        ),
        kb("Tool Windows", "", "glcode.agentTeam", "Agent Team Board"),
        kb(
            "Tool Windows",
            "",
            "glcode.toggleGitLab",
            "Toggle GitLab & Asana Tool Window",
        ),
        kb(
            "Tool Windows",
            "Alt+F12",
            "glcode.toggleTerminal",
            "Toggle Embedded Terminal",
        ),
        kb(
            "Terminal",
            "Ctrl+Shift+T",
            "glcode.newTerminalTab",
            "New Terminal Tab",
        ),
    ]
}

/// Detects rapid double-tap of Shift to open Search Everywhere.
#[derive(Debug)]
pub struct DoubleShiftDetector {
    threshold: Duration,
    last_shift_release: Option<Instant>,
    other_key_pressed: bool,
}

impl Default for DoubleShiftDetector {
    fn default() -> Self {
        Self::new(Duration::from_millis(380))
    }
}

impl DoubleShiftDetector {
    pub fn new(threshold: Duration) -> Self {
        Self {
            threshold,
            last_shift_release: None,
            other_key_pressed: false,
        }
    }

    pub fn on_other_key(&mut self) {
        self.other_key_pressed = true;
        self.last_shift_release = None;
    }

    pub fn on_shift_press(&mut self) {
        self.other_key_pressed = false;
    }

    /// Returns `true` when a clean double-Shift tap completes within `threshold`.
    pub fn on_shift_release(&mut self) -> bool {
        if self.other_key_pressed {
            self.other_key_pressed = false;
            self.last_shift_release = None;
            return false;
        }
        let now = Instant::now();
        if let Some(prev) = self.last_shift_release {
            if now.duration_since(prev) <= self.threshold {
                self.last_shift_release = None;
                return true;
            }
        }
        self.last_shift_release = Some(now);
        false
    }
}

/// Built-in Vim editing mode state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VimMode {
    Normal,
    Insert,
    Visual,
    Command,
}

#[derive(Debug, Clone)]
pub struct VimState {
    pub enabled: bool,
    pub mode: VimMode,
    pub command_buf: String,
}

impl Default for VimState {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: VimMode::Normal,
            command_buf: String::new(),
        }
    }
}

impl VimState {
    pub fn handle_key(&mut self, key: &str) -> Option<&'static str> {
        if !self.enabled {
            return None;
        }
        match self.mode {
            VimMode::Normal => match key {
                "i" | "a" | "o" => {
                    self.mode = VimMode::Insert;
                    Some("vim.enterInsert")
                }
                "v" | "V" => {
                    self.mode = VimMode::Visual;
                    Some("vim.enterVisual")
                }
                ":" => {
                    self.mode = VimMode::Command;
                    self.command_buf.clear();
                    Some("vim.enterCommand")
                }
                "h" => Some("editor.moveLeft"),
                "j" => Some("editor.moveDown"),
                "k" => Some("editor.moveUp"),
                "l" => Some("editor.moveRight"),
                "u" => Some("editor.undo"),
                _ => None,
            },
            VimMode::Insert | VimMode::Visual => {
                if key == "Escape" {
                    self.mode = VimMode::Normal;
                    Some("vim.enterNormal")
                } else {
                    None
                }
            }
            VimMode::Command => {
                if key == "Escape" {
                    self.mode = VimMode::Normal;
                    self.command_buf.clear();
                    Some("vim.cancelCommand")
                } else if key == "Return" {
                    let cmd = self.command_buf.trim().to_string();
                    self.mode = VimMode::Normal;
                    self.command_buf.clear();
                    match cmd.as_str() {
                        "w" => Some("glcode.saveFile"),
                        "q" => Some("glcode.closeTab"),
                        "wq" => Some("glcode.saveAndClose"),
                        _ => None,
                    }
                } else if key.len() == 1 {
                    self.command_buf.push_str(key);
                    None
                } else {
                    None
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_jetbrains_and_vscode_keymaps_without_conflicts() {
        let jb = Keymap::for_preset(KeymapPreset::JetBrains);
        assert_eq!(jb.resolve("Shift+F6"), Some("glcode.rename"));
        assert_eq!(jb.resolve("Double Shift"), Some("glcode.searchEverywhere"));
        assert_eq!(jb.shortcut_for("glcode.reformatCode"), Some("Ctrl+Alt+L"));
        assert!(
            jb.find_conflicts().is_empty(),
            "JB conflicts: {:?}",
            jb.find_conflicts()
        );

        let vs = Keymap::for_preset(KeymapPreset::VsCode);
        assert_eq!(vs.resolve("F2"), Some("glcode.rename"));
        assert_eq!(jb.resolve("Ctrl+Alt+S"), Some("glcode.openSettings"));
        assert_eq!(vs.resolve("Ctrl+,"), Some("glcode.openSettings"));
        assert!(
            vs.find_conflicts().is_empty(),
            "VS conflicts: {:?}",
            vs.find_conflicts()
        );

        // Custom overrides and conflict detection
        let mut overrides = BTreeMap::new();
        overrides.insert(
            "glcode.formatDocument".to_string(),
            "Ctrl+Shift+L".to_string(),
        );
        let custom = Keymap::with_overrides(KeymapPreset::JetBrains, &overrides);
        assert_eq!(
            custom.shortcut_for("glcode.reformatCode"),
            Some("Ctrl+Shift+L")
        );
        assert_eq!(
            custom.resolve("Ctrl+Shift+L"),
            Some("glcode.formatDocument")
        );
        assert_eq!(custom.resolve("Ctrl+Alt+L"), None);
        assert!(custom.is_customized("glcode.reformatCode"));
    }

    #[test]
    fn detects_double_shift_and_ignores_chorded_shift() {
        let mut det = DoubleShiftDetector::new(Duration::from_millis(500));
        det.on_shift_press();
        assert!(!det.on_shift_release());
        det.on_shift_press();
        assert!(det.on_shift_release());

        // Pressing another key breaks double-shift detection.
        det.on_shift_press();
        det.on_other_key();
        assert!(!det.on_shift_release());
    }
}
