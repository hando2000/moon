use icons::IconName;

/// Severity levels that determine the style of the component.
/// Usually, it affects the background. Most of the time,
/// it also follows with an icon corresponding the severity level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Info,
    Success,
    Warning,
    Error,
}

impl Severity {
    /// Glyph shown beside severity-styled surfaces (Banner, Callout).
    ///
    /// Warning always uses the triangle glyph (I-08).
    pub fn icon(self) -> IconName {
        match self {
            Self::Info => IconName::Info,
            Self::Success => IconName::Check,
            Self::Warning => IconName::Triangle,
            Self::Error => IconName::XCircle,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warning_severity_uses_triangle_glyph() {
        assert_eq!(Severity::Warning.icon(), IconName::Triangle);
        assert_eq!(
            IconName::Warning.path().as_ref(),
            IconName::Triangle.path().as_ref()
        );
    }
}
