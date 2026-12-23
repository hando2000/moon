
#[cfg(test)]
mod eval_check {
    fn round_trip(value: serde_json::Value) -> serde_json::Value {
        let mut object = value.as_object().unwrap().clone();
        let namespaces = crate::SettingsNamespaces::take_from_object(&mut object).unwrap();
        serde_json::to_value(namespaces).unwrap()
    }

    #[test]
    fn the_settings_are_parsed_and_have_defaults() {
        let expected = serde_json::json!({
            "agent_review": {
                "retention_days": 7,
                "max_storage_mb": 500,
                "non_git_shadow_limit_mb": 200,
                "format_on_save_pending": "skip"
            },
            "notifications": {"toast_limit": 3, "system_when_inactive": true},
            "sound": {"policy": "agent_only", "long_run_seconds": 20},
            "ui_language": "system"
        });
        assert_eq!(round_trip(expected.clone()), expected);
        let other = serde_json::json!({
            "agent_review": {"format_on_save_pending": "format_as_human_edit"},
            "sound": {"policy": "off"},
            "ui_language": "vi"
        });
        let parsed = round_trip(other);
        assert_eq!(parsed["agent_review"]["format_on_save_pending"], "format_as_human_edit");
        assert_eq!(parsed["sound"]["policy"], "off");
        assert_eq!(parsed["ui_language"], "vi");

        let defaults: serde_json::Value =
            serde_json_lenient::from_str(include_str!("../../../assets/settings/default.json"))
                .unwrap();
        for (key, value) in expected.as_object().unwrap() {
            assert_eq!(&defaults[key], value, "{key}");
        }
    }
}
