
#[cfg(test)]
mod eval_check {
    use super::*;

    #[gpui::test]
    async fn every_waiter_learns_that_the_server_stopped(cx: &mut gpui::TestAppContext) {
        let (server, fake) = FakeLanguageServer::new(
            LanguageServerId(0),
            LanguageServerBinary {
                path: "path/to/language-server".into(),
                arguments: vec![],
                env: None,
            },
            "the-lsp".to_string(),
            Default::default(),
            &mut cx.to_async(),
        );
        let first = server.exit_receiver();
        let second = server.exit_receiver();
        cx.run_until_parked();
        assert!(!first.is_closed());
        fake.close_stdout();
        cx.run_until_parked();
        server.exited().await;
        server.exited().await;
        assert!(first.recv().await.is_err());
        assert!(second.recv().await.is_err());
    }
}
