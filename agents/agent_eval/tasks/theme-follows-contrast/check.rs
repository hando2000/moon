
#[cfg(test)]
mod eval_check {
    use super::ThemeSelection;

    fn follows(text: &str) -> bool {
        match serde_json::from_str::<ThemeSelection>(text).unwrap() {
            ThemeSelection::Dynamic {
                follow_increase_contrast,
                ..
            } => follow_increase_contrast,
            _ => panic!("not dynamic"),
        }
    }

    #[test]
    fn contrast_is_followed_unless_turned_off() {
        assert!(follows(r#"{"mode": "system", "light": "Light", "dark": "Dark"}"#));
        assert!(!follows(
            r#"{"mode": "system", "light": "Light", "dark": "Dark", "follow_increase_contrast": false}"#
        ));
        assert!(matches!(
            ThemeSelection::default(),
            ThemeSelection::Dynamic {
                follow_increase_contrast: true,
                ..
            }
        ));
    }
}
