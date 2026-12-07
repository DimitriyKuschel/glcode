//! Clean-room original color themes (4 dark, 3 light, 1 high-contrast) in TOML
//! plus TextMate / VS Code theme JSON converter.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThemeAppearance {
    Dark,
    Light,
    HighContrast,
}

/// Complete color token set for GLCode UI chrome and syntax highlighting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Theme {
    pub id: String,
    pub name: String,
    pub appearance: ThemeAppearance,
    pub ui: UiTokens,
    pub syntax: SyntaxTokens,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiTokens {
    pub window_bg: String,
    pub panel_bg: String,
    pub editor_bg: String,
    pub gutter_bg: String,
    pub border: String,
    pub text_primary: String,
    pub text_muted: String,
    pub accent: String,
    pub selection_bg: String,
    pub active_line_bg: String,
    pub error: String,
    pub warning: String,
    pub success: String,
    pub info: String,
    pub git_added: String,
    pub git_modified: String,
    pub git_deleted: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyntaxTokens {
    pub keyword: String,
    pub type_name: String,
    pub function: String,
    pub string: String,
    pub number: String,
    pub comment: String,
    pub operator: String,
    pub attribute: String,
    pub variable: String,
    pub constant: String,
    pub tag: String,
    pub property: String,
}

impl Theme {
    pub fn to_toml(&self) -> Result<String, toml::ser::Error> {
        toml::to_string_pretty(self)
    }

    pub fn from_toml(raw: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(raw)
    }

    /// Parses `#RRGGBB` into normalized `(r, g, b)` floats in `0.0..=1.0` for rendering.
    pub fn parse_hex_rgb(hex: &str) -> (f64, f64, f64) {
        let h = hex.trim().trim_start_matches('#');
        if h.len() >= 6 {
            let r = u8::from_str_radix(&h[0..2], 16).unwrap_or(128) as f64 / 255.0;
            let g = u8::from_str_radix(&h[2..4], 16).unwrap_or(128) as f64 / 255.0;
            let b = u8::from_str_radix(&h[4..6], 16).unwrap_or(128) as f64 / 255.0;
            (r, g, b)
        } else {
            (0.5, 0.5, 0.5)
        }
    }
}

/// Returns all 8 built-in original GLCode themes (4 dark, 3 light, 1 high-contrast).
pub fn builtin_themes() -> Vec<Theme> {
    vec![
        // 1. Dark: Obsidian Slate
        Theme {
            id: "obsidian-slate".into(),
            name: "Obsidian Slate".into(),
            appearance: ThemeAppearance::Dark,
            ui: UiTokens {
                window_bg: "#12151C".into(),
                panel_bg: "#171B24".into(),
                editor_bg: "#1B202B".into(),
                gutter_bg: "#161A23".into(),
                border: "#283040".into(),
                text_primary: "#E3E8F1".into(),
                text_muted: "#8490A8".into(),
                accent: "#4E9AF1".into(),
                selection_bg: "#2B466B".into(),
                active_line_bg: "#232938".into(),
                error: "#F26D78".into(),
                warning: "#E8B65A".into(),
                success: "#4DC484".into(),
                info: "#5EB8F5".into(),
                git_added: "#3FB978".into(),
                git_modified: "#4E9AF1".into(),
                git_deleted: "#E0636D".into(),
            },
            syntax: SyntaxTokens {
                keyword: "#C985F2".into(),
                type_name: "#61C9D4".into(),
                function: "#66A9FA".into(),
                string: "#8AD186".into(),
                number: "#F0A465".into(),
                comment: "#6E7B94".into(),
                operator: "#9FB4D6".into(),
                attribute: "#E8B65A".into(),
                variable: "#E3E8F1".into(),
                constant: "#F08E7A".into(),
                tag: "#F27983".into(),
                property: "#79C5F2".into(),
            },
        },
        // 2. Dark: Nordic Dusk
        Theme {
            id: "nordic-dusk".into(),
            name: "Nordic Dusk".into(),
            appearance: ThemeAppearance::Dark,
            ui: UiTokens {
                window_bg: "#1E242E".into(),
                panel_bg: "#232A36".into(),
                editor_bg: "#262E3B".into(),
                gutter_bg: "#212833".into(),
                border: "#343F52".into(),
                text_primary: "#E6ECF5".into(),
                text_muted: "#8F9BB3".into(),
                accent: "#7CC0D8".into(),
                selection_bg: "#384A63".into(),
                active_line_bg: "#2E3747".into(),
                error: "#E06C7A".into(),
                warning: "#EBC87D".into(),
                success: "#8EC995".into(),
                info: "#7CC0D8".into(),
                git_added: "#8EC995".into(),
                git_modified: "#7CC0D8".into(),
                git_deleted: "#E06C7A".into(),
            },
            syntax: SyntaxTokens {
                keyword: "#88B0DE".into(),
                type_name: "#84CFCB".into(),
                function: "#92C5EB".into(),
                string: "#A1CC8D".into(),
                number: "#C49AC7".into(),
                comment: "#6B7991".into(),
                operator: "#88B0DE".into(),
                attribute: "#EBC87D".into(),
                variable: "#E6ECF5".into(),
                constant: "#DB9474".into(),
                tag: "#88B0DE".into(),
                property: "#84CFCB".into(),
            },
        },
        // 3. Dark: Cobalt Night
        Theme {
            id: "cobalt-night".into(),
            name: "Cobalt Night".into(),
            appearance: ThemeAppearance::Dark,
            ui: UiTokens {
                window_bg: "#0D1726".into(),
                panel_bg: "#111E32".into(),
                editor_bg: "#13233A".into(),
                gutter_bg: "#0F1C2F".into(),
                border: "#223A5C".into(),
                text_primary: "#EAF1FB".into(),
                text_muted: "#7D98BF".into(),
                accent: "#FFBA3B".into(),
                selection_bg: "#224675".into(),
                active_line_bg: "#1A2E4B".into(),
                error: "#FF6B7F".into(),
                warning: "#FFBA3B".into(),
                success: "#47D69A".into(),
                info: "#59C4FF".into(),
                git_added: "#47D69A".into(),
                git_modified: "#59C4FF".into(),
                git_deleted: "#FF6B7F".into(),
            },
            syntax: SyntaxTokens {
                keyword: "#FF9F43".into(),
                type_name: "#59D7E8".into(),
                function: "#FFD166".into(),
                string: "#5CE0A8".into(),
                number: "#FF7B9C".into(),
                comment: "#5E7EA8".into(),
                operator: "#FF9F43".into(),
                attribute: "#B695FF".into(),
                variable: "#EAF1FB".into(),
                constant: "#FF7B9C".into(),
                tag: "#74C7FF".into(),
                property: "#89D9FF".into(),
            },
        },
        // 4. Dark: Forest Carbon
        Theme {
            id: "forest-carbon".into(),
            name: "Forest Carbon".into(),
            appearance: ThemeAppearance::Dark,
            ui: UiTokens {
                window_bg: "#141A17".into(),
                panel_bg: "#1A221E".into(),
                editor_bg: "#1E2722".into(),
                gutter_bg: "#18201C".into(),
                border: "#2E3D35".into(),
                text_primary: "#DFEAE3".into(),
                text_muted: "#84998D".into(),
                accent: "#6BC98F".into(),
                selection_bg: "#2C4A39".into(),
                active_line_bg: "#25302A".into(),
                error: "#E87670".into(),
                warning: "#DFB864".into(),
                success: "#6BC98F".into(),
                info: "#6BB8C9".into(),
                git_added: "#6BC98F".into(),
                git_modified: "#6BB8C9".into(),
                git_deleted: "#E87670".into(),
            },
            syntax: SyntaxTokens {
                keyword: "#D98A7C".into(),
                type_name: "#6BC9B0".into(),
                function: "#8FD18E".into(),
                string: "#C4D17E".into(),
                number: "#D698C0".into(),
                comment: "#6E8276".into(),
                operator: "#DFB864".into(),
                attribute: "#DFB864".into(),
                variable: "#DFEAE3".into(),
                constant: "#D698C0".into(),
                tag: "#D98A7C".into(),
                property: "#79C2B3".into(),
            },
        },
        // 5. Light: Paper Daylight
        Theme {
            id: "paper-daylight".into(),
            name: "Paper Daylight".into(),
            appearance: ThemeAppearance::Light,
            ui: UiTokens {
                window_bg: "#F2F4F8".into(),
                panel_bg: "#F7F9FC".into(),
                editor_bg: "#FFFFFF".into(),
                gutter_bg: "#F5F7FA".into(),
                border: "#D8DFE9".into(),
                text_primary: "#1D2433".into(),
                text_muted: "#647087".into(),
                accent: "#246BCE".into(),
                selection_bg: "#CFE2FC".into(),
                active_line_bg: "#F1F6FD".into(),
                error: "#C9303E".into(),
                warning: "#A66E00".into(),
                success: "#1F824D".into(),
                info: "#1A73B8".into(),
                git_added: "#249157".into(),
                git_modified: "#246BCE".into(),
                git_deleted: "#C9303E".into(),
            },
            syntax: SyntaxTokens {
                keyword: "#7B32B8".into(),
                type_name: "#0E7A80".into(),
                function: "#1D5CC2".into(),
                string: "#217A38".into(),
                number: "#B85212".into(),
                comment: "#7A869B".into(),
                operator: "#47556D".into(),
                attribute: "#9C6500".into(),
                variable: "#1D2433".into(),
                constant: "#B5304B".into(),
                tag: "#B83044".into(),
                property: "#136C96".into(),
            },
        },
        // 6. Light: Alabaster Crisp
        Theme {
            id: "alabaster-crisp".into(),
            name: "Alabaster Crisp".into(),
            appearance: ThemeAppearance::Light,
            ui: UiTokens {
                window_bg: "#ECEEF2".into(),
                panel_bg: "#F4F5F7".into(),
                editor_bg: "#FAFAFB".into(),
                gutter_bg: "#EFEFF2".into(),
                border: "#D2D6DF".into(),
                text_primary: "#191C22".into(),
                text_muted: "#626876".into(),
                accent: "#0D6EFD".into(),
                selection_bg: "#D1E4FF".into(),
                active_line_bg: "#EFF3FA".into(),
                error: "#C62828".into(),
                warning: "#B06800".into(),
                success: "#237B4B".into(),
                info: "#0C6EC2".into(),
                git_added: "#237B4B".into(),
                git_modified: "#0D6EFD".into(),
                git_deleted: "#C62828".into(),
            },
            syntax: SyntaxTokens {
                keyword: "#0A4EB2".into(),
                type_name: "#146C78".into(),
                function: "#5A2DA6".into(),
                string: "#276E36".into(),
                number: "#A84A0F".into(),
                comment: "#737A89".into(),
                operator: "#3B4252".into(),
                attribute: "#8C5D00".into(),
                variable: "#191C22".into(),
                constant: "#A12649".into(),
                tag: "#A32A3E".into(),
                property: "#15638F".into(),
            },
        },
        // 7. Light: Warm Parchment
        Theme {
            id: "warm-parchment".into(),
            name: "Warm Parchment".into(),
            appearance: ThemeAppearance::Light,
            ui: UiTokens {
                window_bg: "#F3EDE1".into(),
                panel_bg: "#F8F3E8".into(),
                editor_bg: "#FCF9F2".into(),
                gutter_bg: "#F4EEE2".into(),
                border: "#DDD3C0".into(),
                text_primary: "#2C261F".into(),
                text_muted: "#7A6F60".into(),
                accent: "#B45309".into(),
                selection_bg: "#F5DEB8".into(),
                active_line_bg: "#F4ECD9".into(),
                error: "#B83232".into(),
                warning: "#A16207".into(),
                success: "#2B7A4B".into(),
                info: "#246B9C".into(),
                git_added: "#2B7A4B".into(),
                git_modified: "#246B9C".into(),
                git_deleted: "#B83232".into(),
            },
            syntax: SyntaxTokens {
                keyword: "#8F3985".into(),
                type_name: "#1D6F72".into(),
                function: "#255B99".into(),
                string: "#4B7523".into(),
                number: "#B84C14".into(),
                comment: "#8C8170".into(),
                operator: "#574D40".into(),
                attribute: "#9E630B".into(),
                variable: "#2C261F".into(),
                constant: "#A63446".into(),
                tag: "#A63446".into(),
                property: "#1E668A".into(),
            },
        },
        // 8. High Contrast: A11y High Contrast
        Theme {
            id: "a11y-high-contrast".into(),
            name: "A11y High Contrast".into(),
            appearance: ThemeAppearance::HighContrast,
            ui: UiTokens {
                window_bg: "#000000".into(),
                panel_bg: "#050505".into(),
                editor_bg: "#000000".into(),
                gutter_bg: "#0A0A0A".into(),
                border: "#FFFFFF".into(),
                text_primary: "#FFFFFF".into(),
                text_muted: "#D4D4D4".into(),
                accent: "#00E5FF".into(),
                selection_bg: "#0055AA".into(),
                active_line_bg: "#1A1A1A".into(),
                error: "#FF4D4D".into(),
                warning: "#FFE600".into(),
                success: "#00FF88".into(),
                info: "#00E5FF".into(),
                git_added: "#00FF88".into(),
                git_modified: "#00E5FF".into(),
                git_deleted: "#FF4D4D".into(),
            },
            syntax: SyntaxTokens {
                keyword: "#FF80FF".into(),
                type_name: "#00FFFF".into(),
                function: "#FFFF00".into(),
                string: "#66FF66".into(),
                number: "#FFAA33".into(),
                comment: "#B3B3B3".into(),
                operator: "#FFFFFF".into(),
                attribute: "#FFE600".into(),
                variable: "#FFFFFF".into(),
                constant: "#FF8888".into(),
                tag: "#66CCFF".into(),
                property: "#99EEFF".into(),
            },
        },
    ]
}

pub fn find_theme(id: &str) -> Theme {
    builtin_themes()
        .into_iter()
        .find(|t| t.id.eq_ignore_ascii_case(id) || t.name.eq_ignore_ascii_case(id))
        .unwrap_or_else(|| builtin_themes().remove(0))
}

/// Imports a VS Code / TextMate color theme JSON into a native GLCode TOML `Theme`.
pub fn import_vscode_theme_json(raw_json: &str) -> Result<Theme, String> {
    let val: serde_json::Value =
        serde_json::from_str(raw_json).map_err(|e| format!("invalid theme JSON: {e}"))?;
    let name = val
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("Imported Theme")
        .to_string();
    let id = name
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>();
    let theme_type = val.get("type").and_then(|v| v.as_str()).unwrap_or("dark");
    let mut theme = match theme_type {
        "light" => find_theme("paper-daylight"),
        "hc" | "hcDark" | "hcLight" => find_theme("a11y-high-contrast"),
        _ => find_theme("obsidian-slate"),
    };
    theme.id = id;
    theme.name = name;

    if let Some(colors) = val.get("colors").and_then(|c| c.as_object()) {
        let pick = |k: &str| colors.get(k).and_then(|v| v.as_str()).map(String::from);
        if let Some(c) = pick("editor.background") {
            theme.ui.editor_bg = c;
        }
        if let Some(c) = pick("editor.foreground") {
            theme.ui.text_primary = c;
        }
        if let Some(c) = pick("sideBar.background") {
            theme.ui.panel_bg = c;
        }
        if let Some(c) = pick("editor.selectionBackground") {
            theme.ui.selection_bg = c;
        }
        if let Some(c) = pick("editor.lineHighlightBackground") {
            theme.ui.active_line_bg = c;
        }
        if let Some(c) = pick("focusBorder") {
            theme.ui.accent = c;
        }
    }

    if let Some(tokens) = val.get("tokenColors").and_then(|v| v.as_array()) {
        for rule in tokens {
            let fg = rule
                .get("settings")
                .and_then(|s| s.get("foreground"))
                .and_then(|v| v.as_str());
            let Some(color) = fg else { continue };
            let scopes: Vec<&str> = match rule.get("scope") {
                Some(serde_json::Value::String(s)) => s.split(',').map(|x| x.trim()).collect(),
                Some(serde_json::Value::Array(arr)) => {
                    arr.iter().filter_map(|v| v.as_str()).collect()
                }
                _ => Vec::new(),
            };
            for scope in scopes {
                if scope.starts_with("keyword") {
                    theme.syntax.keyword = color.to_string();
                } else if scope.starts_with("string") {
                    theme.syntax.string = color.to_string();
                } else if scope.starts_with("comment") {
                    theme.syntax.comment = color.to_string();
                } else if scope.starts_with("entity.name.function") {
                    theme.syntax.function = color.to_string();
                } else if scope.starts_with("entity.name.type") || scope.starts_with("support.type")
                {
                    theme.syntax.type_name = color.to_string();
                } else if scope.starts_with("constant.numeric") {
                    theme.syntax.number = color.to_string();
                }
            }
        }
    }

    Ok(theme)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provides_four_dark_three_light_and_one_high_contrast_theme() {
        let themes = builtin_themes();
        assert_eq!(themes.len(), 8);
        assert_eq!(
            themes
                .iter()
                .filter(|t| t.appearance == ThemeAppearance::Dark)
                .count(),
            4
        );
        assert_eq!(
            themes
                .iter()
                .filter(|t| t.appearance == ThemeAppearance::Light)
                .count(),
            3
        );
        assert_eq!(
            themes
                .iter()
                .filter(|t| t.appearance == ThemeAppearance::HighContrast)
                .count(),
            1
        );

        let toml = themes[0].to_toml().unwrap();
        let parsed = Theme::from_toml(&toml).unwrap();
        assert_eq!(parsed, themes[0]);
    }

    #[test]
    fn imports_vscode_theme_json() {
        let sample = r##"{
            "name": "Custom Ocean",
            "type": "dark",
            "colors": { "editor.background": "#101820", "focusBorder": "#00AACC" },
            "tokenColors": [
                { "scope": "keyword.control", "settings": { "foreground": "#FF55AA" } },
                { "scope": ["string.quoted"], "settings": { "foreground": "#55FFAA" } }
            ]
        }"##;
        let imported = import_vscode_theme_json(sample).unwrap();
        assert_eq!(imported.id, "custom-ocean");
        assert_eq!(imported.ui.editor_bg, "#101820");
        assert_eq!(imported.syntax.keyword, "#FF55AA");
        assert_eq!(imported.syntax.string, "#55FFAA");
    }
}
