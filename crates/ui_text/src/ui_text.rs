//! Shared UI strings and named placeholders for runtime templates.
pub use gpui_shared_string::SharedString;
use std::fmt::Display;

#[macro_export]
macro_rules! text {
    ($text:literal $(,)?) => { $crate::SharedString::new_static($text) };
    ($text:literal, $($name:ident = $value:expr),+ $(,)?) => {
        $crate::SharedString::from(::std::format!($text, $($name = $value),+))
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
