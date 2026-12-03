//! Локализация.
//!
//! Все тексты интерфейса хранятся отдельно от логики в файлах
//! `locales/<язык>.lang` в корне репозитория (встраиваются в EXE при сборке).
//!
//! Формат файла — простые строки `ключ = значение`:
//! - строки, начинающиеся с `#`, — комментарии;
//! - `\n` в значении — перевод строки;
//! - `{name}` — подстановка параметра.
//!
//! Английский каталог — эталонный: тест проверяет, что во всех языках есть
//! те же ключи, а при отсутствии ключа используется английский текст.

use std::collections::HashMap;

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

/// Язык интерфейса.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Lang {
    Ru,
    En,
    Zh,
}

impl Lang {
    pub const ALL: [Lang; 3] = [Lang::Ru, Lang::En, Lang::Zh];

    pub fn code(self) -> &'static str {
        match self {
            Lang::Ru => "ru",
            Lang::En => "en",
            Lang::Zh => "zh",
        }
    }

    fn source(self) -> &'static str {
        match self {
            Lang::Ru => include_str!("../../../locales/ru.lang"),
            Lang::En => include_str!("../../../locales/en.lang"),
            Lang::Zh => include_str!("../../../locales/zh.lang"),
        }
    }

    /// Язык по имени системной локали Windows (например, `ru-RU`, `zh-CN`).
    pub fn from_locale_name(locale: &str) -> Lang {
        let lower = locale.trim().to_ascii_lowercase();
        if lower.starts_with("ru") {
            Lang::Ru
        } else if lower.starts_with("zh") {
            Lang::Zh
        } else {
            Lang::En
        }
    }
}

/// Выбор языка в настройках.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum LanguageSetting {
    /// Язык Windows.
    #[default]
    Auto,
    Ru,
    En,
    Zh,
}

impl LanguageSetting {
    /// Определяет фактический язык; `system_locale` — имя локали Windows.
    pub fn resolve(self, system_locale: &str) -> Lang {
        match self {
            LanguageSetting::Auto => Lang::from_locale_name(system_locale),
            LanguageSetting::Ru => Lang::Ru,
            LanguageSetting::En => Lang::En,
            LanguageSetting::Zh => Lang::Zh,
        }
    }
}

/// Ошибка разбора файла локализации.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub line: usize,
    pub message: String,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "строка {}: {}", self.line, self.message)
    }
}

/// Разбирает текст каталога.
pub fn parse_catalog(text: &str) -> Result<HashMap<String, String>, ParseError> {
    let mut map = HashMap::new();
    for (idx, raw) in text.lines().enumerate() {
        let line = raw.trim_start_matches('\u{feff}').trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(ParseError {
                line: idx + 1,
                message: "ожидается «ключ = значение»".into(),
            });
        };
        let key = key.trim();
        if key.is_empty()
            || !key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_')
        {
            return Err(ParseError {
                line: idx + 1,
                message: format!("недопустимый ключ «{key}»"),
            });
        }
        let value = value.trim().replace("\\n", "\n");
        if map.insert(key.to_string(), value).is_some() {
            return Err(ParseError {
                line: idx + 1,
                message: format!("повторный ключ «{key}»"),
            });
        }
    }
    Ok(map)
}

/// Каталог переводов для выбранного языка с откатом на английский.
#[derive(Debug, Clone)]
pub struct Catalog {
    lang: Lang,
    primary: HashMap<String, String>,
    fallback: HashMap<String, String>,
}

impl Catalog {
    /// Загружает встроенный каталог. Встроенные файлы проверяются тестами,
    /// поэтому ошибка разбора здесь означает дефект сборки; в этом случае
    /// используется пустой каталог (интерфейс покажет ключи), а не паника.
    pub fn load(lang: Lang) -> Catalog {
        let fallback = parse_catalog(Lang::En.source()).unwrap_or_default();
        let primary = if lang == Lang::En {
            fallback.clone()
        } else {
            parse_catalog(lang.source()).unwrap_or_default()
        };
        Catalog {
            lang,
            primary,
            fallback,
        }
    }

    pub fn lang(&self) -> Lang {
        self.lang
    }

    /// Текст по ключу. Если ключа нет нигде — возвращается сам ключ, чтобы
    /// пропуск был заметен, а не превращался в пустую строку.
    pub fn t(&self, key: &str) -> String {
        self.primary
            .get(key)
            .or_else(|| self.fallback.get(key))
            .cloned()
            .unwrap_or_else(|| key.to_string())
    }

    /// Текст с подстановкой параметров `{name}`.
    pub fn tf(&self, key: &str, args: &[(&str, &str)]) -> String {
        let mut text = self.t(key);
        for (name, value) in args {
            text = text.replace(&format!("{{{name}}}"), value);
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn all_builtin_catalogs_parse() {
        for lang in Lang::ALL {
            parse_catalog(lang.source()).unwrap_or_else(|e| panic!("{}: {e}", lang.code()));
        }
    }

    #[test]
    fn all_languages_have_same_keys() {
        let reference: BTreeSet<String> = parse_catalog(Lang::En.source())
            .unwrap()
            .into_keys()
            .collect();
        for lang in [Lang::Ru, Lang::Zh] {
            let keys: BTreeSet<String> =
                parse_catalog(lang.source()).unwrap().into_keys().collect();
            let missing: Vec<_> = reference.difference(&keys).collect();
            let extra: Vec<_> = keys.difference(&reference).collect();
            assert!(
                missing.is_empty() && extra.is_empty(),
                "{}: нет {missing:?}, лишние {extra:?}",
                lang.code()
            );
        }
    }

    #[test]
    fn required_keys_exist() {
        let c = Catalog::load(Lang::En);
        for key in [
            "app.title",
            "notify.low_battery",
            "state.connected",
            "state.disconnected",
            "state.asleep",
            "state.charging",
            "state.full",
            "state.unknown_level",
            "state.read_error",
            "kind.mouse",
            "kind.keyboard",
        ] {
            assert_ne!(c.t(key), key, "нет ключа {key}");
        }
    }

    #[test]
    fn low_battery_message_matches_spec() {
        let c = Catalog::load(Lang::Ru);
        let text = c.tf(
            "notify.low_battery",
            &[("name", "MX Master 3"), ("percent", "15")],
        );
        assert_eq!(text, "Низкий заряд аккумулятора: MX Master 3 — 15%");
    }

    #[test]
    fn locale_resolution() {
        assert_eq!(LanguageSetting::Auto.resolve("ru-RU"), Lang::Ru);
        assert_eq!(LanguageSetting::Auto.resolve("zh-Hans-CN"), Lang::Zh);
        assert_eq!(LanguageSetting::Auto.resolve("de-DE"), Lang::En);
        assert_eq!(LanguageSetting::Auto.resolve(""), Lang::En);
        assert_eq!(LanguageSetting::Zh.resolve("ru-RU"), Lang::Zh);
    }

    #[test]
    fn parser_rejects_garbage_and_duplicates() {
        assert!(parse_catalog("no equals sign").is_err());
        assert!(parse_catalog("a = 1\na = 2").is_err());
        assert!(parse_catalog("bad key = 1").is_err());
        let ok = parse_catalog("# c\n\na.b = x\\ny\n").unwrap();
        assert_eq!(ok["a.b"], "x\ny");
    }

    #[test]
    fn missing_key_returns_key() {
        assert_eq!(Catalog::load(Lang::Zh).t("no.such.key"), "no.such.key");
    }
}
