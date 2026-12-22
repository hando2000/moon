
#[cfg(test)]
mod eval_check {
    use super::*;

    #[test]
    fn a_key_and_values_work_together() {
        let detail = |count: u32, files: u32| {
            text!(
                id = "review.commit_guard.detail",
                "{count} unreviewed agent changes across {files} files.",
                count = count,
                files = files,
            )
        };
        let unknown = || text!(id = "missing.key", "{count} files", count = 7);
        set_locale(Locale::Vi);
        let (vietnamese, vietnamese_unknown) = (detail(3, 2), unknown());
        set_locale(Locale::En);
        let (english, english_unknown) = (detail(3, 2), unknown());
        assert_eq!(
            vietnamese.as_str(),
            "C\u{f2}n 3 thay \u{111}\u{1ed5}i c\u{1ee7}a agent \u{1edf} 2 file ch\u{1b0}a \u{111}\u{1b0}\u{1ee3}c duy\u{1ec7}t."
        );
        assert_eq!(english.as_str(), "3 unreviewed agent changes across 2 files.");
        assert_eq!(vietnamese_unknown.as_str(), "7 files");
        assert_eq!(english_unknown.as_str(), "7 files");
    }
}
