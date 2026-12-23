
#[cfg(test)]
mod eval_check {
    #[test]
    fn only_the_host_remains() {
        for (url, host) in [
            ("https://example.com:8443/path?x=1", "example.com"),
            ("http://user:secret@api.github.com/repos", "api.github.com"),
            ("https://[::1]:8080/test", "::1"),
            ("example.org/foo", "example.org"),
            ("https://example.com?next=https://other.com/", "example.com"),
            ("https://example.com/a@b", "example.com"),
            (" https://example.com#part ", "example.com"),
            ("https:///path", "https:///path"),
        ] {
            assert_eq!(super::url_host(url), host, "{url}");
        }
    }
}
