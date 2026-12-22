
#[cfg(test)]
mod eval_check {
    use super::*;

    #[test]
    fn documentation_links_open_the_repository() {
        for channel in [ReleaseChannel::Dev, ReleaseChannel::Stable] {
            for slug in ["", "settings", "a/b"] {
                assert_eq!(channel.docs_url(slug), "https://github.com/handonn2000/moon");
            }
        }
    }
}
