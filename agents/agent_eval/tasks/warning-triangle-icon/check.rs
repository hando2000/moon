
#[cfg(test)]
mod eval_check {
    use super::*;

    use strum::IntoEnumIterator as _;

    #[test]
    fn a_warning_is_a_triangle() {
        assert_eq!(IconName::Warning.path(), IconName::Triangle.path());
        let paths = IconName::iter().map(|icon| icon.path()).collect::<Vec<_>>();
        let distinct = paths.iter().collect::<std::collections::HashSet<_>>();
        assert_eq!(distinct.len(), paths.len() - 1);
    }
}
