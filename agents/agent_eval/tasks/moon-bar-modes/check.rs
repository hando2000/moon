
#[cfg(test)]
mod eval_check {
    use super::moon_bar::{MoonBarMode, Toggle};

    #[test]
    fn every_mode_has_its_prefix() {
        for (mode, prefix) in [
            (MoonBarMode::Files, None),
            (MoonBarMode::Commands, Some(">")),
            (MoonBarMode::FileSymbols, Some("@")),
            (MoonBarMode::WorkspaceSymbols, Some("#")),
            (MoonBarMode::Text, Some("%")),
            (MoonBarMode::Line, Some(":")),
            (MoonBarMode::Ask, Some("/")),
            (MoonBarMode::Picker("branches".into()), None),
        ] {
            assert_eq!(mode.prefix(), prefix, "{mode:?}");
        }
        let toggle = Toggle {
            mode: Some(MoonBarMode::Commands),
        };
        assert_eq!(gpui::Action::name(&toggle), "moon_bar::Toggle");
    }
}
