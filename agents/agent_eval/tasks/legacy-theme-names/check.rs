
#[cfg(test)]
mod eval_check {
    use super::*;

    fn theme(id: &str, name: &str) -> Theme {
        let mut theme = crate::fallback_themes::zed_default_dark();
        theme.id = id.to_string();
        theme.name = name.to_string().into();
        theme
    }

    #[test]
    fn old_names_find_the_renamed_themes() {
        let registry = ThemeRegistry::new(Box::new(()));
        registry.insert_themes([
            theme("nocturne", "Moon Nocturne"),
            theme("daymoon", "Moon Daymoon"),
            theme("translucent", "Moon Nocturne Translucent"),
        ]);
        for (name, id) in [
            ("Moon Dark", "nocturne"),
            ("Moon Light", "daymoon"),
            ("Moon Dark Translucent", "translucent"),
            ("Moon Nocturne", "nocturne"),
        ] {
            assert_eq!(registry.get(name).unwrap().id, id, "{name}");
        }
        assert!(registry.get("Missing").is_err());
        registry.insert_themes([theme("custom", "Moon Dark")]);
        assert_eq!(registry.get("Moon Dark").unwrap().id, "custom");
    }
}
