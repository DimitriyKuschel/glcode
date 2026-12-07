//! Localization engine supporting English (default), Russian, Ukrainian, German, and French
//! via Fluent `.ftl` bundles.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Locale {
    #[default]
    En,
    Ru,
    Uk,
    De,
    Fr,
}

impl Locale {
    pub const ALL: &'static [Locale] = &[Self::En, Self::Ru, Self::Uk, Self::De, Self::Fr];

    pub fn parse(s: &str) -> Self {
        let low = s.trim().to_ascii_lowercase();
        if low.starts_with("ru") {
            Self::Ru
        } else if low.starts_with("uk") || low.starts_with("ua") {
            Self::Uk
        } else if low.starts_with("de") {
            Self::De
        } else if low.starts_with("fr") {
            Self::Fr
        } else {
            Self::En
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Ru => "ru",
            Self::Uk => "uk",
            Self::De => "de",
            Self::Fr => "fr",
        }
    }

    pub fn native_name(self) -> &'static str {
        match self {
            Self::En => "English",
            Self::Ru => "Русский",
            Self::Uk => "Українська",
            Self::De => "Deutsch",
            Self::Fr => "Français",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::En => Self::Ru,
            Self::Ru => Self::Uk,
            Self::Uk => Self::De,
            Self::De => Self::Fr,
            Self::Fr => Self::En,
        }
    }
}

const EN_FTL: &str = include_str!("../locales/en.ftl");
const RU_FTL: &str = include_str!("../locales/ru.ftl");
const UK_FTL: &str = include_str!("../locales/uk.ftl");
const DE_FTL: &str = include_str!("../locales/de.ftl");
const FR_FTL: &str = include_str!("../locales/fr.ftl");

fn ftl_for(locale: Locale) -> &'static str {
    match locale {
        Locale::En => EN_FTL,
        Locale::Ru => RU_FTL,
        Locale::Uk => UK_FTL,
        Locale::De => DE_FTL,
        Locale::Fr => FR_FTL,
    }
}

/// Lightweight Fluent (`.ftl`) bundle loader and interpolator.
#[derive(Debug, Clone)]
pub struct Localizer {
    locale: Locale,
    messages: HashMap<String, String>,
    fallback: HashMap<String, String>,
}

impl Default for Localizer {
    fn default() -> Self {
        Self::new(Locale::En)
    }
}

impl Localizer {
    pub fn new(locale: Locale) -> Self {
        let en = parse_ftl(EN_FTL);
        let active = match locale {
            Locale::En => en.clone(),
            other => parse_ftl(ftl_for(other)),
        };
        Self {
            locale,
            messages: active,
            fallback: en,
        }
    }

    pub fn locale(&self) -> Locale {
        self.locale
    }

    pub fn set_locale(&mut self, locale: Locale) {
        self.locale = locale;
        self.messages = match locale {
            Locale::En => self.fallback.clone(),
            other => parse_ftl(ftl_for(other)),
        };
    }

    pub fn t(&self, key: &str) -> String {
        self.messages
            .get(key)
            .or_else(|| self.fallback.get(key))
            .cloned()
            .unwrap_or_else(|| key.to_string())
    }

    pub fn t_args(&self, key: &str, args: &[(&str, &str)]) -> String {
        let mut msg = self.t(key);
        for &(k, v) in args {
            msg = msg.replace(&format!("{{ ${k} }}"), v);
            msg = msg.replace(&format!("{{${k}}}"), v);
        }
        msg
    }
}

fn parse_ftl(src: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in src.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            map.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn extract_placeholders(val: &str) -> BTreeSet<String> {
        let mut set = BTreeSet::new();
        let mut rest = val;
        while let Some(idx) = rest.find("{ $") {
            let after = &rest[idx + 3..];
            if let Some(end) = after.find('}') {
                set.insert(after[..end].trim().to_string());
                rest = &after[end + 1..];
            } else {
                break;
            }
        }
        set
    }

    #[test]
    fn translates_all_five_locales_and_defaults_to_english() {
        assert_eq!(Locale::default(), Locale::En);
        assert_eq!(Locale::parse(""), Locale::En);
        assert_eq!(Locale::parse("unknown"), Locale::En);
        assert_eq!(Locale::parse("en-US"), Locale::En);
        assert_eq!(Locale::parse("ru-RU"), Locale::Ru);
        assert_eq!(Locale::parse("uk-UA"), Locale::Uk);
        assert_eq!(Locale::parse("ua"), Locale::Uk);
        assert_eq!(Locale::parse("de-DE"), Locale::De);
        assert_eq!(Locale::parse("fr-FR"), Locale::Fr);

        let mut l10n = Localizer::new(Locale::Ru);
        assert_eq!(l10n.t("panel-project"), "Проект");
        let s_ru = l10n.t_args(
            "status-indexed",
            &[("files", "300"), ("symbols", "3901"), ("ms", "24")],
        );
        assert!(s_ru.contains("300 файлов"));

        l10n.set_locale(Locale::En);
        assert_eq!(l10n.t("panel-project"), "Project");
        let s_en = l10n.t_args(
            "status-indexed",
            &[("files", "300"), ("symbols", "3901"), ("ms", "24")],
        );
        assert!(s_en.contains("300 files"));

        l10n.set_locale(Locale::Uk);
        assert_eq!(l10n.t("panel-project"), "Проєкт");
        assert_eq!(l10n.t("panel-database"), "Бази даних");

        l10n.set_locale(Locale::De);
        assert_eq!(l10n.t("panel-project"), "Projekt");
        assert_eq!(l10n.t("panel-database"), "Datenbank");

        l10n.set_locale(Locale::Fr);
        assert_eq!(l10n.t("panel-project"), "Projet");
        assert_eq!(l10n.t("panel-database"), "Base de données");
    }

    #[test]
    fn all_locale_bundles_have_full_key_and_placeholder_parity() {
        let en = parse_ftl(EN_FTL);
        assert!(en.len() > 500, "expected rich en.ftl catalog");
        for &loc in Locale::ALL {
            let map = parse_ftl(ftl_for(loc));
            for (k, en_val) in &en {
                let val = map
                    .get(k)
                    .unwrap_or_else(|| panic!("locale `{}` missing key `{k}`", loc.code()));
                assert!(
                    !val.is_empty(),
                    "locale `{}` has empty value for key `{k}`",
                    loc.code()
                );
                assert_eq!(
                    extract_placeholders(val),
                    extract_placeholders(en_val),
                    "placeholder mismatch in locale `{}` for key `{k}`",
                    loc.code()
                );
            }
        }
    }
}
