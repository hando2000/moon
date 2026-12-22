
#[cfg(test)]
mod eval_check {
    use super::*;

    fn pattern(words: &[&str]) -> CommandPattern {
        CommandPattern {
            argv_prefix: words.iter().map(|word| word.to_string()).collect(),
        }
    }

    #[test]
    fn rules_are_listed_and_removed_for_one_project() {
        let directory = tempfile::tempdir().unwrap();
        let store = AllowlistStore::open(&directory.path().join("allowlist.db")).unwrap();
        let (first, second) = (directory.path().join("first"), directory.path().join("second"));
        let (test, check) = (pattern(&["cargo", "test"]), pattern(&["cargo", "check"]));
        store.add(&first, &test, "session").unwrap();
        store.add(&first, &check, "session").unwrap();
        store.add(&second, &test, "session").unwrap();
        let listed = store.list(&first).unwrap();
        assert_eq!(listed.len(), 2);
        assert!(listed.contains(&test) && listed.contains(&check));

        store.remove(&first, &test).unwrap();
        assert_eq!(store.list(&first).unwrap(), [check]);
        assert_eq!(store.list(&second).unwrap(), [test]);
        assert!(!store.matches(&first, "cargo test").unwrap());
        assert!(store.matches(&first, "cargo check").unwrap());
        assert!(store.matches(&second, "cargo test").unwrap());
    }
}
