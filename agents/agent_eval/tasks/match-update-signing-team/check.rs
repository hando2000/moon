
#[cfg(test)]
mod eval_check {
    use super::*;

    #[test]
    fn both_apps_need_the_same_team() {
        let signed = |team: &str| format!("Executable=/a\nTeamIdentifier={team}\nSealed Resources=none\n");
        assert!(verify_signing_teams(&signed("ABC123"), &signed("ABC123")).is_ok());
        assert!(verify_signing_teams(&signed("ABC123"), &signed("OTHER")).is_err());
        assert!(verify_signing_teams(&signed("not set"), &signed("not set")).is_err());
        assert!(verify_signing_teams(&signed(""), &signed("")).is_err());
        assert!(verify_signing_teams("", "").is_err());
        assert!(verify_signing_teams(&signed("ABC123"), "").is_err());
    }
}
