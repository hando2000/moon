
#[cfg(test)]
mod eval_check {
    use super::Severity;

    use icons::IconName;

    #[test]
    fn each_severity_has_its_icon() {
        for (severity, icon) in [
            (Severity::Info, IconName::Info),
            (Severity::Success, IconName::Check),
            (Severity::Warning, IconName::Triangle),
            (Severity::Error, IconName::XCircle),
        ] {
            assert_eq!(severity.icon(), icon);
        }
    }
}
