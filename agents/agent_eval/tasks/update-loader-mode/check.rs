
#[cfg(test)]
mod eval_check {
    use super::*;
    use crate::PhaseLoaderMode;

    #[test]
    fn the_loader_follows_the_update() {
        for button in [
            UpdateButton::checking(),
            UpdateButton::installing("1.0"),
            UpdateButton::downloading(None),
        ] {
            assert_eq!(button.loader_mode(), Some(PhaseLoaderMode::Indeterminate));
        }
        for (progress, shown) in [(0.45, 0.45), (1.5, 1.0), (-1.0, 0.0)] {
            assert_eq!(
                UpdateButton::downloading(Some(progress)).loader_mode(),
                Some(PhaseLoaderMode::Determinate(shown))
            );
        }
        assert_eq!(UpdateButton::updated("1.0").loader_mode(), None);
        assert_eq!(UpdateButton::errored("offline").loader_mode(), None);
    }
}
