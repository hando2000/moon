
#[cfg(test)]
mod eval_check {
    use super::*;

    #[test]
    fn a_rule_is_revoked_only_in_its_own_project() {
        let data = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let database = data.path().join("allowlist.db");
        let store = AllowlistStore::open(&database).unwrap();
        for words in [vec!["cargo", "test"], vec!["echo", "two words"]] {
            let pattern = CommandPattern {
                argv_prefix: words.into_iter().map(str::to_string).collect(),
            };
            store
                .add(&project.path().canonicalize().unwrap(), &pattern, "session")
                .unwrap();
        }
        drop(store);

        let rules = project_rules(project.path(), &database, None).unwrap();
        let mut labels = rules.iter().map(|rule| rule.label()).collect::<Vec<_>>();
        labels.sort();
        assert_eq!(labels[0], "cargo test");
        assert_eq!(shlex::split(&labels[1]).unwrap(), ["echo", "two words"]);
        assert!(project_rules(other.path(), &database, None).unwrap().is_empty());

        let rule = rules.iter().find(|rule| rule.label() == "cargo test").unwrap();
        assert!(project_rules(other.path(), &database, Some(rule)).is_err());
        assert_eq!(project_rules(project.path(), &database, None).unwrap().len(), 2);
        assert_eq!(project_rules(project.path(), &database, Some(rule)).unwrap().len(), 1);
        assert!(project_rules(project.path(), &project.path().join("a.db"), None).is_err());
    }
}
