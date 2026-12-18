//! Shared UI strings and named placeholders for runtime templates.
pub use gpui_shared_string::SharedString;
use std::{
    fmt::Display,
    sync::atomic::{AtomicU8, Ordering},
};

include!(concat!(env!("OUT_DIR"), "/catalog.rs"));

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Locale {
    En,
    Vi,
}

static LOCALE: AtomicU8 = AtomicU8::new(0);

pub fn set_locale(locale: Locale) {
    LOCALE.store(u8::from(locale == Locale::Vi), Ordering::Relaxed);
}
pub fn locale() -> Locale {
    if LOCALE.load(Ordering::Relaxed) == 1 {
        Locale::Vi
    } else {
        Locale::En
    }
}

struct CatalogIndex {
    by_key: std::collections::HashMap<&'static str, (&'static str, &'static str)>,
    vi_by_english: std::collections::HashMap<&'static str, &'static str>,
}

// `text!` runs on every render, so lookups must not scan the whole catalog.
fn catalog_index() -> &'static CatalogIndex {
    static INDEX: std::sync::OnceLock<CatalogIndex> = std::sync::OnceLock::new();
    INDEX.get_or_init(|| CatalogIndex {
        by_key: CATALOG.iter().map(|&(id, en, vi)| (id, (en, vi))).collect(),
        vi_by_english: CATALOG
            .iter()
            .filter(|(_, _, vi)| !vi.is_empty())
            .map(|&(_, en, vi)| (en, vi))
            .collect(),
    })
}

fn lookup_key_for_locale(locale: Locale, key: &str, fallback: &'static str) -> &'static str {
    catalog_index()
        .by_key
        .get(key)
        .map(|&(en, vi)| {
            if locale == Locale::Vi && !vi.is_empty() {
                vi
            } else {
                en
            }
        })
        .unwrap_or(fallback)
}
fn lookup_literal_for_locale(locale: Locale, en: &'static str) -> &'static str {
    if locale == Locale::En {
        return en;
    }
    catalog_index()
        .vi_by_english
        .get(en)
        .copied()
        .unwrap_or(en)
}
#[doc(hidden)]
pub fn lookup_key(key: &str, fallback: &'static str) -> &'static str {
    lookup_key_for_locale(locale(), key, fallback)
}
#[doc(hidden)]
pub fn lookup_literal(en: &'static str) -> &'static str {
    lookup_literal_for_locale(locale(), en)
}

#[macro_export]
macro_rules! text {
    (id = $key:literal, $text:literal, $($name:ident = $value:expr),+ $(,)?) => {
        {
            let translated = $crate::lookup_key($key, $text);
            if translated == $text {
                $crate::SharedString::from(::std::format!($text, $($name = $value),+))
            } else {
                $crate::format(translated.into(), &[$((stringify!($name), &$value as &dyn ::std::fmt::Display)),+])
            }
        }
    };
    (id = $key:literal, $text:literal $(,)?) => { $crate::SharedString::new_static($crate::lookup_key($key, $text)) };
    ($text:literal $(,)?) => { $crate::SharedString::new_static($crate::lookup_literal($text)) };
    ($text:literal, $($name:ident = $value:expr),+ $(,)?) => {
        {
            let translated = $crate::lookup_literal($text);
            if translated == $text {
                $crate::SharedString::from(::std::format!($text, $($name = $value),+))
            } else {
                $crate::format(translated.into(), &[$((stringify!($name), &$value as &dyn ::std::fmt::Display)),+])
            }
        }
    };
}

pub fn format(template: SharedString, arguments: &[(&str, &dyn Display)]) -> SharedString {
    let mut result = String::with_capacity(template.len());
    let mut rest = template.as_str();
    while let Some(start) = rest.find('{') {
        result.push_str(&rest[..start]);
        let after_brace = &rest[start + 1..];
        let argument = after_brace.find('}').and_then(|end| {
            let name = &after_brace[..end];
            arguments
                .iter()
                .find(|(argument_name, _)| *argument_name == name)
                .map(|(_, value)| (value, end))
        });
        match argument {
            Some((value, end)) => {
                result.push_str(&value.to_string());
                rest = &after_brace[end + 1..];
            }
            None => {
                result.push('{');
                rest = after_brace;
            }
        }
    }
    result.push_str(rest);
    result.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserves_user_text_and_unknown_placeholders() {
        let title = "Tiếng Việt {title}";
        assert_eq!(
            text!("Chat: {title}", title = title).as_str(),
            "Chat: Tiếng Việt {title}"
        );
        assert_eq!(
            format("{title} {other}".into(), &[("title", &title)]).as_str(),
            "Tiếng Việt {title} {other}"
        );
    }

    #[test]
    fn handles_static_literals_multiple_args_and_unicode_forms() {
        assert_eq!(text!("Open Folder").as_str(), "Open Folder");
        let precomposed = "Tiếng Việt";
        let combining = "Tie\u{0302}\u{0301}ng Vie\u{0323}\u{0302}t";
        assert_eq!(
            text!(
                "{pre} / {comb} / {cjk}",
                pre = precomposed,
                comb = combining,
                cjk = "中文"
            )
            .as_str(),
            "Tiếng Việt / Tie\u{0302}\u{0301}ng Vie\u{0323}\u{0302}t / 中文"
        );
        assert_eq!(
            format("Unclosed {a} {b".into(), &[("a", &"ok"), ("b", &"ignored")]).as_str(),
            "Unclosed ok {b"
        );
    }
}

#[cfg(test)]
mod catalog_tests {
    use super::*;

    #[test]
    fn vietnamese_catalog_matches_golden() {
        let mut actual = String::new();
        for &(key, english, vietnamese) in CATALOG {
            assert!(
                !vietnamese.trim().is_empty(),
                "missing Vietnamese translation for {key}"
            );
            assert_eq!(lookup_key_for_locale(Locale::Vi, key, english), vietnamese);
            actual.push_str(key);
            actual.push('\t');
            actual.push_str(vietnamese);
            actual.push('\n');
        }
        assert_eq!(actual, include_str!("../../../assets/i18n/vi.golden"));
    }

    #[test]
    fn catalog_translates_and_falls_back_to_english() {
        set_locale(Locale::Vi);
        assert_eq!(
            text!(id = "review.commit_guard.detail", "{count} unreviewed agent changes across {files} files.", count = 3, files = 2).as_str(),
            "Còn 3 thay đổi của agent ở 2 file chưa được duyệt."
        );
        assert_eq!(
            text!(id = "welcome.first.title", "Good evening.").as_str(),
            "Chào buổi tối."
        );
        assert_eq!(text!("Unknown").as_str(), "Unknown");
        set_locale(Locale::En);
        assert_eq!(
            lookup_key_for_locale(Locale::Vi, "welcome.first.title", "Good evening."),
            "Chào buổi tối."
        );
        assert_eq!(
            lookup_key_for_locale(Locale::En, "welcome.first.title", "Good evening."),
            "Good evening."
        );
        assert_eq!(
            lookup_key_for_locale(Locale::Vi, "missing", "Fallback"),
            "Fallback"
        );
        assert_eq!(
            lookup_literal_for_locale(Locale::Vi, "Good evening."),
            "Chào buổi tối."
        );
        assert_eq!(lookup_literal_for_locale(Locale::Vi, "Unknown"), "Unknown");
    }
}
