//! Пользовательское соглашение: версия текста и условие показа.
//!
//! Текст соглашения лежит в `locales/*.lang` (ключи `legal.*`). При любом
//! содержательном изменении текста увеличьте [`AGREEMENT_VERSION`]: при
//! следующем запуске программа снова попросит принять соглашение.

/// Версия текста соглашения.
pub const AGREEMENT_VERSION: u32 = 1;

/// Номера абзацев текста (`legal.p1` … `legal.pN`).
pub const PARAGRAPHS: u32 = 6;

/// Нужно ли показать соглашение: не принималось ни разу или принята более
/// старая версия текста. Запись о принятии более новой версии (файл
/// настроек от следующей версии программы) считается действительной.
pub fn needs_acceptance(accepted_version: Option<u32>) -> bool {
    accepted_version
        .map(|v| v < AGREEMENT_VERSION)
        .unwrap_or(true)
}

/// Ключи абзацев по порядку.
pub fn paragraph_keys() -> Vec<String> {
    (1..=PARAGRAPHS).map(|n| format!("legal.p{n}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{Catalog, Lang};

    #[test]
    fn asks_until_accepted_and_after_text_changes() {
        assert!(needs_acceptance(None));
        assert!(needs_acceptance(Some(0)));
        assert!(!needs_acceptance(Some(AGREEMENT_VERSION)));
        assert!(!needs_acceptance(Some(AGREEMENT_VERSION + 1)));
    }

    #[test]
    fn every_language_has_the_whole_text() {
        for lang in [Lang::Ru, Lang::En, Lang::Zh] {
            let c = Catalog::load(lang);
            for key in paragraph_keys().iter().map(String::as_str).chain([
                "legal.title",
                "legal.accept",
                "legal.decline",
                "legal.close",
            ]) {
                let text = c.t(key);
                assert!(!text.contains("legal."), "{lang:?} {key}");
                assert!(text.len() > 3, "{lang:?} {key}");
            }
        }
    }

    #[test]
    fn text_states_the_disclaimer_in_every_language() {
        // Ключевые положения не должны потеряться при правках: отказ от
        // ответственности за работу с конкретным устройством, «как есть»,
        // отсутствие сбора данных.
        for lang in [Lang::Ru, Lang::En, Lang::Zh] {
            let c = Catalog::load(lang);
            let all: String = paragraph_keys().iter().map(|k| c.t(k)).collect();
            let (as_is, device, data) = match lang {
                Lang::Ru => ("как есть", "вашим устройством", "не собирает"),
                Lang::En => ("as is", "your device", "does not collect"),
                Lang::Zh => ("按“现状”", "您的设备", "不收集"),
            };
            for needle in [as_is, device, data] {
                assert!(all.contains(needle), "{lang:?}: нет «{needle}»");
            }
        }
    }
}
