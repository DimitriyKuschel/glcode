//! Search Everywhere engine (clean-room equivalent of JetBrains Double-Shift / `SeItemsProvider`).
//!
//! Architecture aligns with both GLCode's backend/UI split and IntelliJ's
//! modern `SeItemsProvider` architecture: pluggable providers contribute scored
//! `SearchHit`s independently of UI presentation, with `DumbAware` semantics so
//! Files, Actions, and Text search remain responsive while symbol indexing runs.

use serde::{Deserialize, Serialize};

use crate::metadata::RunLineMarker;
use crate::trigram::FindOptions;
use crate::WorkspaceIndex;

/// Search Everywhere tabs (Double Shift).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SearchScope {
    All,
    Files,
    Types,
    Symbols,
    Actions,
    RunTargets,
    Endpoints,
    Text,
}

impl SearchScope {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "all" => Some(Self::All),
            "files" | "file" => Some(Self::Files),
            "types" | "classes" | "type" | "class" => Some(Self::Types),
            "symbols" | "symbol" => Some(Self::Symbols),
            "actions" | "action" => Some(Self::Actions),
            "run" | "runs" | "targets" | "tests" => Some(Self::RunTargets),
            "endpoints" | "routes" | "api" => Some(Self::Endpoints),
            "text" => Some(Self::Text),
            _ => None,
        }
    }
}

/// Indexing readiness state (parallels IntelliJ Smart Mode vs. Dumb Mode).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IndexState {
    /// All indexes (symbols, trigrams, metadata) are ready.
    Smart,
    /// Background indexing is in progress; only `DumbAware` providers run.
    Dumb,
}

/// Built-in IDE action entry exposed in Search Everywhere & Action Palette.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdeAction {
    pub id: String,
    pub title: String,
    pub category: String,
    /// JetBrains-compatible keymap hint.
    pub jb_shortcut: String,
}

/// A single ranked item returned by Search Everywhere.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchHit {
    pub scope: SearchScope,
    pub provider: String,
    pub title: String,
    pub subtitle: String,
    pub detail: String,
    pub file_path: Option<String>,
    pub line: Option<u32>,
    pub column: Option<u32>,
    #[serde(default)]
    pub action_id: Option<String>,
    pub score: i32,
    /// Matched character indices in `title` for UI highlighting.
    pub match_positions: Vec<usize>,
}

/// Aggregated response from a Search Everywhere query.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResponse {
    pub query: String,
    pub scope: SearchScope,
    pub index_state: IndexState,
    pub skipped_smart_providers: Vec<String>,
    pub hits: Vec<SearchHit>,
}

/// Pluggable backend provider trait (clean-room counterpart to IntelliJ `SeItemsProvider`).
pub trait SearchProvider: Send + Sync {
    fn id(&self) -> &'static str;
    fn scope(&self) -> SearchScope;
    /// Whether this provider can return results while indexing is in progress.
    fn is_dumb_aware(&self) -> bool;
    /// Category priority tie-breaker when combining results into the `All` tab.
    fn base_weight(&self) -> i32 {
        0
    }
    fn search(&self, index: &WorkspaceIndex, query: &str, limit: usize) -> Vec<SearchHit>;
}

/// Match result from the CamelHump + subsequence fuzzy scorer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchScore {
    pub score: i32,
    pub positions: Vec<usize>,
}

/// Default JetBrains-compatible actions shipped in GLCode's Action Palette.
pub fn default_ide_actions() -> Vec<IdeAction> {
    let act = |id: &str, title: &str, category: &str, jb_shortcut: &str| IdeAction {
        id: id.into(),
        title: title.into(),
        category: category.into(),
        jb_shortcut: jb_shortcut.into(),
    };
    vec![
        // Navigation & Search
        act(
            "glcode.searchEverywhere",
            "Search Everywhere",
            "Navigation",
            "Double Shift",
        ),
        act(
            "glcode.findInFiles",
            "Find in Files",
            "Search",
            "Ctrl+Shift+F",
        ),
        act(
            "glcode.replaceInFiles",
            "Replace in Files",
            "Search",
            "Ctrl+Shift+R",
        ),
        act(
            "glcode.findInFile",
            "Find in Current File",
            "Search",
            "Ctrl+F",
        ),
        act(
            "glcode.replaceInFile",
            "Replace in Current File",
            "Search",
            "Ctrl+R",
        ),
        act(
            "glcode.gotoDeclaration",
            "Go to Declaration or Usages",
            "Navigation",
            "Ctrl+B",
        ),
        act(
            "glcode.gotoImplementation",
            "Go to Implementation(s)",
            "Navigation",
            "Ctrl+Alt+B",
        ),
        act(
            "glcode.gotoTypeDefinition",
            "Go to Type Declaration",
            "Navigation",
            "Ctrl+Shift+B",
        ),
        act("glcode.findUsages", "Find Usages", "Navigation", "Alt+F7"),
        act(
            "glcode.showUsages",
            "Show Usages",
            "Navigation",
            "Ctrl+Alt+F7",
        ),
        act(
            "glcode.gotoType",
            "Go to Class / Type",
            "Navigation",
            "Ctrl+N",
        ),
        act(
            "glcode.gotoFile",
            "Go to File",
            "Navigation",
            "Ctrl+Shift+N",
        ),
        act(
            "glcode.gotoSymbol",
            "Go to Symbol",
            "Navigation",
            "Ctrl+Alt+Shift+N",
        ),
        act(
            "glcode.fileStructure",
            "File Structure Popup",
            "Navigation",
            "Ctrl+F12",
        ),
        act(
            "glcode.recentFiles",
            "Recent Files / Switcher",
            "Navigation",
            "Ctrl+E",
        ),
        act(
            "glcode.navigateBack",
            "Navigate Back",
            "Navigation",
            "Ctrl+Alt+Left",
        ),
        act(
            "glcode.navigateForward",
            "Navigate Forward",
            "Navigation",
            "Ctrl+Alt+Right",
        ),
        act(
            "glcode.lastEditLocation",
            "Last Edit Location",
            "Navigation",
            "Ctrl+Shift+Backspace",
        ),
        act(
            "glcode.nextError",
            "Next Highlighted Error",
            "Navigation",
            "F2",
        ),
        act(
            "glcode.prevError",
            "Previous Highlighted Error",
            "Navigation",
            "Shift+F2",
        ),
        // Code Sense
        act(
            "glcode.codeCompletion",
            "Code Completion",
            "Code",
            "Ctrl+Space",
        ),
        act("glcode.quickDoc", "Quick Documentation", "Code", "Ctrl+Q"),
        act("glcode.parameterInfo", "Parameter Info", "Code", "Ctrl+P"),
        act(
            "glcode.quickDefinition",
            "Quick Definition",
            "Code",
            "Ctrl+Shift+I",
        ),
        act(
            "glcode.showContextActions",
            "Show Context Actions / Quick Fixes",
            "Code",
            "Alt+Enter",
        ),
        // Full JetBrains Refactoring Suite
        act(
            "glcode.refactorThis",
            "Refactor This…",
            "Refactor",
            "Ctrl+Alt+Shift+T",
        ),
        act("glcode.rename", "Rename Symbol…", "Refactor", "Shift+F6"),
        act(
            "glcode.changeSignature",
            "Change Signature…",
            "Refactor",
            "Ctrl+F6",
        ),
        act(
            "glcode.extractVariable",
            "Extract Variable…",
            "Refactor",
            "Ctrl+Alt+V",
        ),
        act(
            "glcode.extractConstant",
            "Extract Constant…",
            "Refactor",
            "Ctrl+Alt+C",
        ),
        act(
            "glcode.extractMethod",
            "Extract Method / Function…",
            "Refactor",
            "Ctrl+Alt+M",
        ),
        act(
            "glcode.extractParameter",
            "Extract Parameter…",
            "Refactor",
            "Ctrl+Alt+P",
        ),
        act(
            "glcode.extractField",
            "Extract Field / Property…",
            "Refactor",
            "Ctrl+Alt+F",
        ),
        act(
            "glcode.extractInterface",
            "Extract Interface / Trait…",
            "Refactor",
            "",
        ),
        act(
            "glcode.inlineSymbol",
            "Inline Variable / Function…",
            "Refactor",
            "Ctrl+Alt+N",
        ),
        act(
            "glcode.safeDelete",
            "Safe Delete…",
            "Refactor",
            "Alt+Delete",
        ),
        act("glcode.moveSymbol", "Move Symbol…", "Refactor", "F6"),
        act(
            "glcode.copyClassOrFile",
            "Copy File / Class…",
            "Refactor",
            "F5",
        ),
        act("glcode.invertBoolean", "Invert Boolean", "Refactor", ""),
        act(
            "glcode.introduceParameterObject",
            "Introduce Parameter Object…",
            "Refactor",
            "",
        ),
        act(
            "glcode.encapsulateFields",
            "Encapsulate Fields…",
            "Refactor",
            "",
        ),
        act("glcode.pullMembersUp", "Pull Members Up…", "Refactor", ""),
        act(
            "glcode.pushMembersDown",
            "Push Members Down…",
            "Refactor",
            "",
        ),
        act(
            "glcode.unwrapStatement",
            "Unwrap / Remove Statement",
            "Refactor",
            "Ctrl+Shift+Delete",
        ),
        act(
            "glcode.optimizeImports",
            "Optimize Imports",
            "Code",
            "Ctrl+Alt+O",
        ),
        act(
            "glcode.formatDocument",
            "Reformat Code",
            "Code",
            "Ctrl+Alt+L",
        ),
        // Smart Editing & Generation
        act(
            "glcode.duplicateLine",
            "Duplicate Line or Selection",
            "Edit",
            "Ctrl+D",
        ),
        act("glcode.deleteLine", "Delete Line", "Edit", "Ctrl+Y"),
        act(
            "glcode.toggleLineComment",
            "Comment with Line Comment",
            "Code",
            "Ctrl+/",
        ),
        act(
            "glcode.toggleBlockComment",
            "Comment with Block Comment",
            "Code",
            "Ctrl+Shift+/",
        ),
        act(
            "glcode.extendSelection",
            "Extend Selection",
            "Edit",
            "Ctrl+W",
        ),
        act(
            "glcode.shrinkSelection",
            "Shrink Selection",
            "Edit",
            "Ctrl+Shift+W",
        ),
        act(
            "glcode.selectNextOccurrence",
            "Add Selection for Next Occurrence",
            "Edit",
            "Alt+J",
        ),
        act("glcode.joinLines", "Join Lines", "Edit", "Ctrl+Shift+J"),
        act("glcode.toggleCase", "Toggle Case", "Edit", "Ctrl+Shift+U"),
        act(
            "glcode.surroundWith",
            "Surround With…",
            "Code",
            "Ctrl+Alt+T",
        ),
        act(
            "glcode.liveTemplate",
            "Insert Live Template…",
            "Code",
            "Ctrl+J",
        ),
        act("glcode.generate", "Generate Code…", "Code", "Alt+Insert"),
        act(
            "glcode.foldCollapse",
            "Collapse Code Block",
            "Folding",
            "Ctrl+-",
        ),
        act(
            "glcode.foldExpand",
            "Expand Code Block",
            "Folding",
            "Ctrl+=",
        ),
        act(
            "glcode.foldCollapseAll",
            "Collapse All",
            "Folding",
            "Ctrl+Shift+-",
        ),
        act(
            "glcode.foldExpandAll",
            "Expand All",
            "Folding",
            "Ctrl+Shift+=",
        ),
        // Bookmarks
        act(
            "glcode.toggleBookmark",
            "Toggle Bookmark",
            "Bookmarks",
            "F11",
        ),
        act(
            "glcode.toggleBookmarkMnemonic",
            "Toggle Bookmark with Mnemonic…",
            "Bookmarks",
            "Ctrl+F11",
        ),
        act(
            "glcode.showBookmarks",
            "Show Bookmarks…",
            "Bookmarks",
            "Shift+F11",
        ),
        act(
            "glcode.toggleBookmarks",
            "Toggle Bookmarks Tool Window",
            "Tool Windows",
            "Alt+2",
        ),
        // Split / Run / Tool Windows / Settings
        act(
            "glcode.splitVertical",
            "Split Editor Right (Vertical)",
            "Window",
            "Ctrl+\\",
        ),
        act(
            "glcode.splitHorizontal",
            "Split Editor Down (Horizontal)",
            "Window",
            "Ctrl+Shift+\\",
        ),
        act("glcode.unsplit", "Unsplit Editor", "Window", "Ctrl+Alt+\\"),
        act("glcode.toggleMinimap", "Toggle Minimap", "View", "Alt+M"),
        act(
            "glcode.increaseFontSize",
            "Increase Font Size",
            "View",
            "Alt+Shift+.",
        ),
        act(
            "glcode.decreaseFontSize",
            "Decrease Font Size",
            "View",
            "Alt+Shift+,",
        ),
        act("glcode.resetFontSize", "Reset Font Size", "View", ""),
        act("glcode.saveFile", "Save Active File", "File", "Ctrl+S"),
        act("glcode.saveAll", "Save All Files", "File", "Ctrl+Shift+S"),
        act(
            "glcode.reloadFromDisk",
            "Reload All from Disk (Synchronize)",
            "File",
            "Ctrl+Alt+Y",
        ),
        act(
            "glcode.openInBrowser",
            "Open in Browser (Built-in Web Server)",
            "File",
            "",
        ),
        act(
            "glcode.openKeymap",
            "Keymap & Keyboard Shortcuts…",
            "Settings",
            "Ctrl+Alt+K",
        ),
        act(
            "glcode.openSettings",
            "Settings… (Fonts, Line Height, Indentation)",
            "Settings",
            "Ctrl+Alt+S",
        ),
        act(
            "glcode.openPlugins",
            "Plugins… (Installed, Bundled & Install from Disk)",
            "Settings",
            "",
        ),
        act(
            "glcode.markdown.modeWysiwyg",
            "Markdown: WYSIWYG Visual Editor",
            "Markdown",
            "",
        ),
        act(
            "glcode.markdown.modeLive",
            "Markdown: Live Split (Code + Preview)",
            "Markdown",
            "",
        ),
        act(
            "glcode.markdown.modePreview",
            "Markdown: Rendered Preview",
            "Markdown",
            "",
        ),
        act(
            "glcode.markdown.modeSource",
            "Markdown: Source Code Only",
            "Markdown",
            "",
        ),
        act(
            "glcode.openProjectNewWindow",
            "Open Project in New Window…",
            "Window",
            "Ctrl+Alt+Shift+O",
        ),
        act(
            "glcode.renameProject",
            "Rename Project Title…",
            "Project",
            "",
        ),
        act("glcode.togglePinTab", "Pin / Unpin Active Tab", "Tabs", ""),
        act(
            "glcode.runContext",
            "Run Context Configuration",
            "Run",
            "Shift+F10",
        ),
        act(
            "glcode.debugContext",
            "Debug Context Configuration (DAP)",
            "Debug",
            "Ctrl+Shift+F9",
        ),
        act(
            "glcode.rerunFailedTests",
            "Rerun Failed Tests",
            "Test",
            "Ctrl+F5",
        ),
        act(
            "glcode.toggleTerminal",
            "Toggle Embedded Terminal",
            "Tool Windows",
            "Alt+F12",
        ),
        act(
            "glcode.newTerminalTab",
            "New Terminal Tab",
            "Terminal",
            "Ctrl+Shift+T",
        ),
        act(
            "glcode.toggleProjectTree",
            "Toggle Project Tool Window",
            "Tool Windows",
            "Alt+1",
        ),
        act(
            "glcode.toggleStructure",
            "Toggle Structure Tool Window",
            "Tool Windows",
            "Alt+7",
        ),
        act(
            "glcode.toggleDocker",
            "Toggle Docker Tool Window",
            "Tool Windows",
            "",
        ),
        act(
            "glcode.toggleAgents",
            "Toggle AI Agents Tool Window",
            "Tool Windows",
            "",
        ),
        act("glcode.agentTeam", "Agent Team Board", "Tool Windows", ""),
        act(
            "glcode.toggleGitLab",
            "Toggle GitLab & Asana Tool Window",
            "Tool Windows",
            "",
        ),
        act(
            "glcode.restartLsp",
            "Restart Language Servers (LSP)",
            "LSP",
            "",
        ),
    ]
}

/// Scores `query` against `candidate` using JetBrains-style CamelHump / acronym
/// matching (e.g. `NTS` -> `NewTokenService`, `svc_t` -> `service_test.go`).
///
/// Uses dynamic programming over `(query_idx, candidate_idx)` to find the highest
/// scoring subsequence alignment while tracking exact matched char indices.
pub fn camel_hump_match(query: &str, candidate: &str) -> Option<MatchScore> {
    let q_chars: Vec<char> = query.chars().filter(|c| !c.is_whitespace()).collect();
    if q_chars.is_empty() {
        return Some(MatchScore {
            score: 0,
            positions: Vec::new(),
        });
    }
    let c_chars: Vec<char> = candidate.chars().collect();
    let m = q_chars.len();
    let n = c_chars.len();
    if m > n {
        return None;
    }

    let q_lower: Vec<char> = q_chars
        .iter()
        .map(|c| c.to_lowercase().next().unwrap_or(*c))
        .collect();
    let c_lower: Vec<char> = c_chars
        .iter()
        .map(|c| c.to_lowercase().next().unwrap_or(*c))
        .collect();

    // Quick subsequence feasibility pre-check (avoids DP allocation on non-matches).
    let mut qi = 0usize;
    for &ch in &c_lower {
        if ch == q_lower[qi] {
            qi += 1;
            if qi == m {
                break;
            }
        }
    }
    if qi < m {
        return None;
    }

    // Precompute word/CamelHump boundaries in candidate.
    let mut is_boundary = vec![false; n];
    for j in 0..n {
        if j == 0 {
            is_boundary[j] = true;
        } else {
            let prev = c_chars[j - 1];
            let curr = c_chars[j];
            let sep_boundary = matches!(prev, '_' | '-' | '/' | '.' | ':' | ' ');
            let camel_boundary = prev.is_lowercase() && curr.is_uppercase();
            let acronym_end = j + 1 < n
                && prev.is_uppercase()
                && curr.is_uppercase()
                && c_chars[j + 1].is_lowercase();
            is_boundary[j] = sep_boundary || camel_boundary || acronym_end;
        }
    }

    const NEG_INF: i32 = i32::MIN / 4;
    // dp[i][j] = best score matching q[0..=i] ending at c[j].
    let mut dp = vec![vec![NEG_INF; n]; m];
    let mut prev_pos = vec![vec![usize::MAX; n]; m];

    for j in 0..n {
        if c_lower[j] == q_lower[0] {
            let mut s = 10;
            if j == 0 {
                s += 35; // Start-of-string bonus.
            } else if is_boundary[j] {
                s += 28; // CamelHump / separator boundary bonus.
            } else {
                s -= (j as i32).min(20);
            }
            if c_chars[j] == q_chars[0] {
                s += 4; // Exact case match bonus.
            }
            dp[0][j] = s;
        }
    }

    for i in 1..m {
        // Track best predecessor score across `k < j` in O(1) amortized by scanning,
        // keeping separate contiguous vs. jump transitions.
        let mut best_jump_score = NEG_INF;
        let mut best_jump_k = usize::MAX;

        for j in i..n {
            // Update best jump candidate using k = j - 1 BEFORE evaluating j (for non-contiguous jumps k < j - 1),
            // and handle contiguous transition k = j - 1 explicitly.
            if j >= 2 && dp[i - 1][j - 2] > NEG_INF {
                let cand_score = dp[i - 1][j - 2];
                if cand_score > best_jump_score {
                    best_jump_score = cand_score;
                    best_jump_k = j - 2;
                }
            }

            if c_lower[j] != q_lower[i] {
                continue;
            }

            let case_bonus = if c_chars[j] == q_chars[i] { 4 } else { 0 };
            let boundary_bonus = if is_boundary[j] { 26 } else { 0 };

            // Transition 1: contiguous match from j - 1.
            let mut best = NEG_INF;
            let mut best_k = usize::MAX;
            if dp[i - 1][j - 1] > NEG_INF {
                let s = dp[i - 1][j - 1] + 24 + case_bonus + if is_boundary[j] { 8 } else { 0 };
                best = s;
                best_k = j - 1;
            }

            // Transition 2: jump from best previous k <= j - 2.
            if best_jump_k != usize::MAX {
                let gap = (j - best_jump_k - 1) as i32;
                let gap_penalty = if is_boundary[j] {
                    (gap / 4).min(6)
                } else {
                    gap.min(18)
                };
                let s = best_jump_score + 10 + boundary_bonus + case_bonus - gap_penalty;
                if s > best {
                    best = s;
                    best_k = best_jump_k;
                }
            }

            dp[i][j] = best;
            prev_pos[i][j] = best_k;
        }
    }

    let mut best_end = usize::MAX;
    let mut best_score = NEG_INF;
    for (j, &score) in dp[m - 1].iter().enumerate().skip(m - 1) {
        if score > best_score {
            best_score = score;
            best_end = j;
        }
    }
    if best_end == usize::MAX {
        return None;
    }

    // Reconstruct match positions.
    let mut positions = vec![0usize; m];
    let mut cur = best_end;
    for i in (0..m).rev() {
        positions[i] = cur;
        if i > 0 {
            cur = prev_pos[i][cur];
        }
    }

    // Exact match / tight length bonus.
    if candidate.eq_ignore_ascii_case(query) {
        best_score += 80;
        if candidate == query {
            best_score += 20;
        }
    } else if candidate.len() > query.len() {
        best_score -= ((candidate.len() - query.len()) as i32).min(30);
    }

    Some(MatchScore {
        score: best_score,
        positions,
    })
}

// ============================================================================
// Built-in Providers
// ============================================================================

pub struct FilesProvider;
impl SearchProvider for FilesProvider {
    fn id(&self) -> &'static str {
        "files"
    }
    fn scope(&self) -> SearchScope {
        SearchScope::Files
    }
    fn is_dumb_aware(&self) -> bool {
        true
    }
    fn base_weight(&self) -> i32 {
        12
    }
    fn search(&self, index: &WorkspaceIndex, query: &str, limit: usize) -> Vec<SearchHit> {
        let mut hits = Vec::new();
        for f in index.files() {
            let file_name = f.rel_path.rsplit('/').next().unwrap_or(&f.rel_path);
            let m = camel_hump_match(query, file_name)
                .map(|mut ms| {
                    ms.score += 18; // Filename match beats full-path-only match.
                    ms
                })
                .or_else(|| camel_hump_match(query, &f.rel_path));

            if let Some(ms) = m {
                let positions = if camel_hump_match(query, file_name).is_some() {
                    ms.positions
                } else {
                    Vec::new()
                };
                hits.push(SearchHit {
                    scope: SearchScope::Files,
                    provider: self.id().to_string(),
                    title: file_name.to_string(),
                    subtitle: f.rel_path.clone(),
                    detail: format!("{} bytes", f.size_bytes),
                    file_path: Some(f.rel_path.clone()),
                    line: Some(1),
                    column: Some(1),
                    action_id: None,
                    score: ms.score + self.base_weight(),
                    match_positions: positions,
                });
            }
        }
        sort_and_truncate(&mut hits, limit);
        hits
    }
}

pub struct TypesProvider;
impl SearchProvider for TypesProvider {
    fn id(&self) -> &'static str {
        "types"
    }
    fn scope(&self) -> SearchScope {
        SearchScope::Types
    }
    fn is_dumb_aware(&self) -> bool {
        false
    }
    fn base_weight(&self) -> i32 {
        22
    }
    fn search(&self, index: &WorkspaceIndex, query: &str, limit: usize) -> Vec<SearchHit> {
        let mut hits = Vec::new();
        for sym in index.symbols() {
            if !sym.kind.is_type_like() {
                continue;
            }
            if let Some(ms) = camel_hump_match(query, &sym.name) {
                let rel_path = index.file_path(sym.file_id).unwrap_or("").to_string();
                let exp_bonus = if sym.exported { 6 } else { 0 };
                hits.push(SearchHit {
                    scope: SearchScope::Types,
                    provider: self.id().to_string(),
                    title: sym.name.clone(),
                    subtitle: sym.qualified_name.clone(),
                    detail: format!("{} · {}:{}", sym.kind.label(), rel_path, sym.line),
                    file_path: Some(rel_path),
                    line: Some(sym.line),
                    column: Some(sym.column),
                    action_id: None,
                    score: ms.score + self.base_weight() + exp_bonus,
                    match_positions: ms.positions,
                });
            }
        }
        sort_and_truncate(&mut hits, limit);
        hits
    }
}

pub struct SymbolsProvider;
impl SearchProvider for SymbolsProvider {
    fn id(&self) -> &'static str {
        "symbols"
    }
    fn scope(&self) -> SearchScope {
        SearchScope::Symbols
    }
    fn is_dumb_aware(&self) -> bool {
        false
    }
    fn base_weight(&self) -> i32 {
        16
    }
    fn search(&self, index: &WorkspaceIndex, query: &str, limit: usize) -> Vec<SearchHit> {
        let mut hits = Vec::new();
        for sym in index.symbols() {
            let m = camel_hump_match(query, &sym.name)
                .map(|mut ms| {
                    ms.score += 10;
                    ms
                })
                .or_else(|| camel_hump_match(query, &sym.qualified_name));
            if let Some(ms) = m {
                let rel_path = index.file_path(sym.file_id).unwrap_or("").to_string();
                let exp_bonus = if sym.exported { 4 } else { 0 };
                hits.push(SearchHit {
                    scope: SearchScope::Symbols,
                    provider: self.id().to_string(),
                    title: sym.name.clone(),
                    subtitle: sym.qualified_name.clone(),
                    detail: format!("{} · {}:{}", sym.kind.label(), rel_path, sym.line),
                    file_path: Some(rel_path),
                    line: Some(sym.line),
                    column: Some(sym.column),
                    action_id: None,
                    score: ms.score + self.base_weight() + exp_bonus,
                    match_positions: ms.positions,
                });
            }
        }
        sort_and_truncate(&mut hits, limit);
        hits
    }
}

pub struct ActionsProvider {
    actions: Vec<IdeAction>,
}

impl ActionsProvider {
    pub fn with_defaults() -> Self {
        Self {
            actions: default_ide_actions(),
        }
    }
}

impl SearchProvider for ActionsProvider {
    fn id(&self) -> &'static str {
        "actions"
    }
    fn scope(&self) -> SearchScope {
        SearchScope::Actions
    }
    fn is_dumb_aware(&self) -> bool {
        true
    }
    fn base_weight(&self) -> i32 {
        14
    }
    fn search(&self, _index: &WorkspaceIndex, query: &str, limit: usize) -> Vec<SearchHit> {
        let mut hits = Vec::new();
        for act in &self.actions {
            if let Some(ms) = camel_hump_match(query, &act.title) {
                hits.push(SearchHit {
                    scope: SearchScope::Actions,
                    provider: self.id().to_string(),
                    title: act.title.clone(),
                    subtitle: act.category.clone(),
                    detail: act.jb_shortcut.clone(),
                    file_path: None,
                    line: None,
                    column: None,
                    action_id: Some(act.id.clone()),
                    score: ms.score + self.base_weight(),
                    match_positions: ms.positions,
                });
            }
        }
        sort_and_truncate(&mut hits, limit);
        hits
    }
}

pub struct RunTargetsProvider;
impl SearchProvider for RunTargetsProvider {
    fn id(&self) -> &'static str {
        "run-targets"
    }
    fn scope(&self) -> SearchScope {
        SearchScope::RunTargets
    }
    fn is_dumb_aware(&self) -> bool {
        false
    }
    fn base_weight(&self) -> i32 {
        15
    }
    fn search(&self, index: &WorkspaceIndex, query: &str, limit: usize) -> Vec<SearchHit> {
        let mut hits = Vec::new();
        for m in index.run_markers() {
            if let Some(ms) = camel_hump_match(query, &m.display_name) {
                hits.push(marker_to_hit(
                    m,
                    self.id(),
                    ms.score + self.base_weight(),
                    ms.positions,
                ));
            }
        }
        sort_and_truncate(&mut hits, limit);
        hits
    }
}

fn marker_to_hit(
    m: &RunLineMarker,
    provider: &'static str,
    score: i32,
    positions: Vec<usize>,
) -> SearchHit {
    SearchHit {
        scope: SearchScope::RunTargets,
        provider: provider.to_string(),
        title: m.display_name.clone(),
        subtitle: m.id.clone(),
        detail: format!("{} · {}:{}", m.kind.label(), m.rel_path, m.line),
        file_path: Some(m.rel_path.clone()),
        line: Some(m.line),
        column: Some(1),
        action_id: None,
        score,
        match_positions: positions,
    }
}

pub struct EndpointsProvider;
impl SearchProvider for EndpointsProvider {
    fn id(&self) -> &'static str {
        "endpoints"
    }
    fn scope(&self) -> SearchScope {
        SearchScope::Endpoints
    }
    fn is_dumb_aware(&self) -> bool {
        false
    }
    fn base_weight(&self) -> i32 {
        17
    }
    fn search(&self, index: &WorkspaceIndex, query: &str, limit: usize) -> Vec<SearchHit> {
        let mut hits = Vec::new();
        for ep in &index.metadata().endpoints {
            let label = format!("{} {}", ep.method, ep.path);
            if let Some(ms) =
                camel_hump_match(query, &label).or_else(|| camel_hump_match(query, &ep.handler))
            {
                hits.push(SearchHit {
                    scope: SearchScope::Endpoints,
                    provider: self.id().to_string(),
                    title: label,
                    subtitle: format!("{} -> {}", ep.framework, ep.handler),
                    detail: format!("{}:{}", ep.rel_path, ep.line),
                    file_path: Some(ep.rel_path.clone()),
                    line: Some(ep.line),
                    column: Some(1),
                    action_id: None,
                    score: ms.score + self.base_weight(),
                    match_positions: ms.positions,
                });
            }
        }
        sort_and_truncate(&mut hits, limit);
        hits
    }
}

pub struct TextProvider;
impl SearchProvider for TextProvider {
    fn id(&self) -> &'static str {
        "text"
    }
    fn scope(&self) -> SearchScope {
        SearchScope::Text
    }
    fn is_dumb_aware(&self) -> bool {
        true
    }
    fn base_weight(&self) -> i32 {
        4
    }
    fn search(&self, index: &WorkspaceIndex, query: &str, limit: usize) -> Vec<SearchHit> {
        if query.trim().len() < 3 {
            return Vec::new();
        }
        let report = index.find_in_files(
            query,
            &FindOptions {
                case_sensitive: false,
                whole_word: false,
                path_filter: None,
                max_matches: limit,
            },
        );
        report
            .matches
            .into_iter()
            .map(|tm| SearchHit {
                scope: SearchScope::Text,
                provider: self.id().to_string(),
                title: tm.line_text.trim().to_string(),
                subtitle: format!("{}:{}:{}", tm.rel_path, tm.line, tm.column),
                detail: "text match".to_string(),
                file_path: Some(tm.rel_path),
                line: Some(tm.line),
                column: Some(tm.column),
                action_id: None,
                score: self.base_weight(),
                match_positions: Vec::new(),
            })
            .collect()
    }
}

/// Orchestrates all Search Everywhere providers.
pub struct SearchEverywhereEngine {
    providers: Vec<Box<dyn SearchProvider>>,
}

impl Default for SearchEverywhereEngine {
    fn default() -> Self {
        Self {
            providers: vec![
                Box::new(TypesProvider),
                Box::new(SymbolsProvider),
                Box::new(FilesProvider),
                Box::new(RunTargetsProvider),
                Box::new(EndpointsProvider),
                Box::new(ActionsProvider::with_defaults()),
                Box::new(TextProvider),
            ],
        }
    }
}

impl SearchEverywhereEngine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_provider(&mut self, provider: Box<dyn SearchProvider>) {
        self.providers.push(provider);
    }

    pub fn query(
        &self,
        index: &WorkspaceIndex,
        query: &str,
        scope: SearchScope,
        state: IndexState,
        limit: usize,
    ) -> SearchResponse {
        let mut hits = Vec::new();
        let mut skipped = Vec::new();

        for p in &self.providers {
            let matches_scope = scope == SearchScope::All || p.scope() == scope;
            if !matches_scope {
                continue;
            }
            if state == IndexState::Dumb && !p.is_dumb_aware() {
                skipped.push(p.id().to_string());
                continue;
            }
            // In `All` tab, cap text matches so structural hits stay prominent (like GoLand).
            let provider_limit = if scope == SearchScope::All && p.scope() == SearchScope::Text {
                limit.min(5)
            } else {
                limit
            };
            hits.extend(p.search(index, query, provider_limit));
        }

        sort_and_truncate(&mut hits, limit);
        SearchResponse {
            query: query.to_string(),
            scope,
            index_state: state,
            skipped_smart_providers: skipped,
            hits,
        }
    }
}

fn sort_and_truncate(hits: &mut Vec<SearchHit>, limit: usize) {
    hits.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.title.len().cmp(&b.title.len()))
            .then_with(|| a.title.cmp(&b.title))
    });
    hits.truncate(limit);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camel_hump_matches_acronyms_and_beats_non_boundary_hits() {
        let m1 = camel_hump_match("NTS", "NewTokenService").unwrap();
        assert_eq!(m1.positions, vec![0, 3, 8]);

        let m2 = camel_hump_match("NTS", "not_the_same_token_str").unwrap();
        // Both match word boundaries, while exact CamelCase case-match in NewTokenService scores higher.
        assert!(m1.score > m2.score);

        let exact = camel_hump_match("TokenService", "TokenService").unwrap();
        let partial = camel_hump_match("TokenService", "NewTokenServiceFactory").unwrap();
        assert!(exact.score > partial.score);
    }
}
