
#[cfg(test)]
mod eval_check {
    use super::*;

    struct Reached;

    impl HttpClient for Reached {
        fn send(
            &self,
            _: Request<AsyncBody>,
        ) -> BoxFuture<'static, anyhow::Result<Response<AsyncBody>>> {
            Box::pin(async { Ok(Response::new(AsyncBody::empty())) })
        }

        fn user_agent(&self) -> Option<&HeaderValue> {
            None
        }

        fn proxy(&self) -> Option<&Url> {
            None
        }
    }

    #[test]
    fn only_zed_hosts_are_rejected() {
        for host in ["zed.dev", "API.ZED.DEV.", "a.b.zed.dev"] {
            assert!(reject_zed_host(Some(host)).is_err(), "{host}");
        }
        for host in ["notzed.dev", "zed.dev.example.com", "example.com"] {
            assert!(reject_zed_host(Some(host)).is_ok(), "{host}");
        }
        assert!(reject_zed_host(None).is_ok());
    }

    #[test]
    fn a_wrapped_client_never_sees_a_zed_request() {
        let client = HttpClientWithUrl::new(Arc::new(Reached), "http://localhost", None);
        let send = |uri: &str| {
            let request = Request::builder().uri(uri).body(AsyncBody::empty()).unwrap();
            futures::executor::block_on(client.send(request))
        };
        assert!(send("https://api.zed.dev/").is_err());
        assert!(send("https://example.com/").is_ok());
    }
}
