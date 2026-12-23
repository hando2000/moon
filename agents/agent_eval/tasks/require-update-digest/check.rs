
#[cfg(test)]
mod eval_check {
    use super::*;

    const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    #[test]
    fn an_update_needs_a_matching_digest() {
        assert!(verify_digest(Sha256::new(), Some(EMPTY), "test").is_ok());
        assert!(verify_digest(Sha256::new(), Some(&EMPTY.to_uppercase()), "test").is_ok());
        assert!(verify_digest(Sha256::new(), Some("bad"), "test").is_err());
        assert!(verify_digest(Sha256::new(), None, "test").is_err());
    }
}
