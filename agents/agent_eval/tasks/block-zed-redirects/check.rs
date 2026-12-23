
#[cfg(test)]
mod eval_check {
    use std::io::{Read as _, Write as _};

    use futures::AsyncReadExt as _;
    use http_client::{AsyncBody, HttpClient as _, HttpRequestExt as _, RedirectPolicy, Request};

    /// Answers each connection with the next of `answers`.
    fn serve(answers: Vec<String>) -> std::net::SocketAddr {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for answer in answers {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buffer = [0; 1024];
                assert!(stream.read(&mut buffer).unwrap() > 0);
                stream.write_all(answer.as_bytes()).unwrap();
            }
        });
        address
    }

    fn redirect(location: &str) -> String {
        format!(
            "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
    }

    fn send(uri: &str, policy: RedirectPolicy) -> anyhow::Result<(u16, String)> {
        let request = Request::builder()
            .uri(uri)
            .follow_redirects(policy)
            .body(AsyncBody::empty())?;
        futures::executor::block_on(async {
            let mut response = super::ReqwestClient::new().send(request).await?;
            let mut body = String::new();
            response.body_mut().read_to_string(&mut body).await?;
            Ok((response.status().as_u16(), body))
        })
    }

    #[test]
    fn zed_requests_and_redirects_are_refused() {
        let error = send("https://api.zed.dev/", RedirectPolicy::FollowAll).unwrap_err();
        // Without a network both the old and the new client fail, so the reason has to name the host.
        assert!(!format!("{error:#}").contains("dns"), "{error:#}");
        let address = serve(vec![redirect("https://zed.dev/")]);
        let error = send(&format!("http://{address}/"), RedirectPolicy::FollowAll).unwrap_err();
        assert!(!format!("{error:#}").contains("dns"), "{error:#}");
    }

    #[test]
    fn other_redirects_still_follow_the_policy() {
        let target = serve(vec![
            "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\ndone".into(),
        ]);
        let address = serve(vec![redirect(&format!("http://{target}/"))]);
        let (status, body) = send(&format!("http://{address}/"), RedirectPolicy::FollowAll).unwrap();
        assert_eq!((status, body.as_str()), (200, "done"));

        let address = serve(vec![redirect("http://127.0.0.1:1/")]);
        let (status, _) = send(&format!("http://{address}/"), RedirectPolicy::NoFollow).unwrap();
        assert_eq!(status, 302);
    }
}
