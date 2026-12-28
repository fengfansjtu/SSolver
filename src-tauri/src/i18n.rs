//! The two languages of the program: Chinese and English. The texts of the web view are in
//! `src/i18n.ts`; the ones here are what the backend itself says (errors, warnings, the tray menu)
//! and the prompts, whose language is also that of the answers.

use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Zh,
    En,
}

impl Lang {
    /// What a `ui_language` setting stands for: anything but a language we have follows the system.
    pub fn from_setting(setting: &str) -> Self {
        match setting {
            "zh" => Self::Zh,
            "en" => Self::En,
            _ => system(),
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::Zh => "zh",
            Self::En => "en",
        }
    }

    pub fn pick<T>(self, zh: T, en: T) -> T {
        match self {
            Self::Zh => zh,
            Self::En => en,
        }
    }
}

static ENGLISH: AtomicBool = AtomicBool::new(false);

/// The language of messages, which can come up where no config is at hand. Set at startup and
/// whenever the settings are saved.
pub fn current() -> Lang {
    if ENGLISH.load(Ordering::Relaxed) {
        Lang::En
    } else {
        Lang::Zh
    }
}

pub fn set_current(lang: Lang) {
    ENGLISH.store(lang == Lang::En, Ordering::Relaxed);
}

/// `format!` with a Chinese and an English format string. Both have to use all the arguments. The
/// language is the current one unless given: `tr!(in lang, "…", "…")`.
macro_rules! tr {
    (in $lang:expr, $zh:literal, $en:literal $(, $($arg:tt)*)?) => {
        match $lang {
            $crate::i18n::Lang::Zh => format!($zh $(, $($arg)*)?),
            $crate::i18n::Lang::En => format!($en $(, $($arg)*)?),
        }
    };
    ($zh:literal, $en:literal $(, $($arg:tt)*)?) => {
        $crate::i18n::tr!(in $crate::i18n::current(), $zh, $en $(, $($arg)*)?)
    };
}
pub(crate) use tr;

/// The tests check the Chinese texts, on whatever system they run.
#[cfg(test)]
fn system() -> Lang {
    Lang::Zh
}

#[cfg(all(not(test), target_os = "windows"))]
fn system() -> Lang {
    // The low ten bits are the language, the others the region.
    const LANG_CHINESE: u16 = 0x04;
    let id = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
    if id & 0x3ff == LANG_CHINESE {
        Lang::Zh
    } else {
        Lang::En
    }
}

#[cfg(all(not(test), not(target_os = "windows")))]
fn system() -> Lang {
    from_locale_env(|name| std::env::var(name).ok())
}

/// The language that gettext programs would use for their messages, if they had these two.
#[cfg(any(test, not(target_os = "windows")))]
fn from_locale_env(var: impl Fn(&str) -> Option<String>) -> Lang {
    let set = |name| var(name).filter(|value| !value.is_empty());
    let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .find_map(set)
        .unwrap_or_default();
    // A list of languages, best first, that is ignored in the untranslated locale.
    let is_untranslated = matches!(locale.split(['.', '@']).next(), Some("" | "C" | "POSIX"));
    let preferred = set("LANGUAGE").filter(|_| !is_untranslated);
    let preferred = preferred.unwrap_or_default();
    let found = preferred
        .split(':')
        .chain([locale.as_str()])
        .find_map(|name| match name.get(..2)? {
            "zh" => Some(Lang::Zh),
            "en" => Some(Lang::En),
            _ => None,
        });
    found.unwrap_or(Lang::En)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from_env(vars: &[(&str, &str)]) -> Lang {
        from_locale_env(|name| {
            let found = vars.iter().find(|(key, _)| *key == name);
            found.map(|(_, value)| value.to_string())
        })
    }

    #[test]
    fn system_language_follows_the_locale() {
        assert_eq!(from_env(&[("LANG", "zh_CN.UTF-8")]), Lang::Zh);
        assert_eq!(from_env(&[("LANG", "en_US.UTF-8")]), Lang::En);
        assert_eq!(from_env(&[("LANG", "de_DE.UTF-8")]), Lang::En);
        assert_eq!(from_env(&[]), Lang::En);
        // LC_ALL wins over LANG, an empty one does not count.
        assert_eq!(
            from_env(&[("LC_ALL", "en_US"), ("LANG", "zh_CN")]),
            Lang::En
        );
        assert_eq!(from_env(&[("LC_ALL", ""), ("LANG", "zh_TW")]), Lang::Zh);
        let preferred = ("LANGUAGE", "zh_CN:en");
        assert_eq!(from_env(&[preferred, ("LANG", "en_US")]), Lang::Zh);
        assert_eq!(from_env(&[preferred, ("LANG", "C.UTF-8")]), Lang::En);
        // The first one in the list that we have.
        let list = |value| from_env(&[("LANGUAGE", value), ("LANG", "de_DE")]);
        assert_eq!(list("ja:zh_CN:en"), Lang::Zh);
        assert_eq!(list(":ja:en:zh_CN"), Lang::En);
        assert_eq!(list("ja"), Lang::En);
        assert_eq!(from_env(&[("LANGUAGE", "ja"), ("LANG", "zh_CN")]), Lang::Zh);
    }

    #[test]
    fn a_chosen_language_wins_over_the_system() {
        assert_eq!(Lang::from_setting("en"), Lang::En);
        assert_eq!(Lang::from_setting("zh"), Lang::Zh);
        assert_eq!(Lang::from_setting("auto"), system());
        assert_eq!(Lang::from_setting("fr"), system());
    }

    #[test]
    fn tr_formats_in_the_given_language() {
        let port = 80;
        let text = |lang| tr!(in lang, "端口 {port}：{}", "port {port}: {}", "x");
        assert_eq!(text(Lang::Zh), "端口 80：x");
        assert_eq!(text(Lang::En), "port 80: x");
    }

    /// Whatever the backend says has to exist in both languages, so outside of comments and tests
    /// Chinese may only be in the first of the two texts given to `tr!` or `pick`.
    #[test]
    fn chinese_texts_have_an_english_version() {
        let is_chinese = |c: char| ('\u{3000}'..='\u{9fff}').contains(&c) || c > '\u{ff00}';
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension() != Some("rs".as_ref()) {
                continue;
            }
            // Git may check the files out with the line endings of Windows.
            let source = std::fs::read_to_string(&path).unwrap().replace('\r', "");
            let code = source.split("\n#[cfg(test)]\nmod tests").next().unwrap();
            let code = code.split("\n#[cfg(all(test").next().unwrap();
            let mut rest = code;
            let mut outside = String::new();
            while let Some(start) = ["tr!(", "pick("]
                .iter()
                .filter_map(|call| rest.find(call).map(|at| at + call.len()))
                .min()
            {
                outside.push_str(&rest[..start]);
                rest = &rest[start..];
                // Skip to the end of the first string literal, the Chinese one.
                let open = rest.find('"').unwrap_or(0) + 1;
                let mut escaped = false;
                let close = rest[open..].find(|c| {
                    let ends = c == '"' && !escaped;
                    escaped = c == '\\' && !escaped;
                    ends
                });
                rest = &rest[open + close.unwrap_or(0)..];
            }
            outside.push_str(rest);
            for line in outside.lines() {
                let line = line.trim_start();
                assert!(
                    line.starts_with("//") || !line.contains(is_chinese),
                    "{}: {line}",
                    path.display()
                );
            }
        }
    }
}
