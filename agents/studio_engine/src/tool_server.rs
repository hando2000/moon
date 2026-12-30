//! The MCP server each CLI talks to (ADR-28).
//!
//! `ToolServerHost` lives in Moon and does every check. `relay_main` is the process a CLI starts;
//! it only translates MCP on stdio into JSON lines on the host's socket.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use agent_spi::{CancellationToken, ToolServer};
use anyhow::Result;
use futures::future::BoxFuture;
use serde_json::Value;
use studio_core::{model::AgentRunId, tools::ToolSpec};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolAnswer {
    pub text: String,
    /// The agent sees the text and may try again. Not a protocol error.
    pub is_error: bool,
}

/// One per run. Implemented by the worker runner, by Main Agent and by tests.
pub trait ToolHandler: Send + Sync + 'static {
    fn tools(&self) -> Vec<ToolSpec>;
    fn call(&self, name: String, arguments: Value) -> BoxFuture<'static, ToolAnswer>;
}

pub struct ToolServerHost {
    pub socket: PathBuf,
    pub executable: PathBuf,
    /// Value of `MOON_STUDIO_INSTANCE` for this launch of Moon.
    pub instance: String,
    registrations: Arc<Registrations>,
    stop: CancellationToken,
}

impl ToolServerHost {
    /// Opens the socket with mode 0600. `executable` is `std::env::current_exe()`, or the binary
    /// under test.
    pub fn start(directory: &Path, executable: PathBuf, instance: String) -> Result<Arc<Self>> {
        let registrations = Arc::new(Registrations::default());
        let stop = CancellationToken::new();
        let socket = platform::listen(directory, registrations.clone(), stop.clone())?;
        Ok(Arc::new(Self {
            socket,
            executable,
            instance,
            registrations,
            stop,
        }))
    }

    /// Makes a token for one run. The token stops working when the registration is dropped.
    pub fn serve(
        self: &Arc<Self>,
        run: Option<AgentRunId>,
        handler: Arc<dyn ToolHandler>,
    ) -> Result<Registration> {
        let token: String = rand::random::<[u8; 32]>()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let revoked = self.stop.child_token();
        self.registrations.entries.lock().push(Entry {
            token: token.clone(),
            handler,
            revoked: revoked.clone(),
        });

        let mut environment = std::collections::BTreeMap::from([
            (studio_core::tools::TOKEN_VARIABLE.into(), token.clone()),
            (
                studio_core::tools::INSTANCE_VARIABLE.into(),
                self.instance.clone(),
            ),
        ]);
        if let Some(run) = run {
            environment.insert(studio_core::tools::RUN_VARIABLE.into(), run.0.to_string());
        }
        let server = ToolServer {
            name: studio_core::tools::SERVER_NAME.into(),
            command: self.executable.clone(),
            arguments: vec![
                "--studio-tools".into(),
                self.socket.to_string_lossy().into_owned(),
            ],
            environment,
        };
        let registrations = self.registrations.clone();
        Ok(Registration {
            server,
            _revoke: Some(Box::new(move || {
                registrations
                    .entries
                    .lock()
                    .retain(|entry| entry.token != token);
                revoked.cancel();
            })),
        })
    }
}

impl Drop for ToolServerHost {
    fn drop(&mut self) {
        self.stop.cancel();
        if let Err(error) = std::fs::remove_file(&self.socket)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            log::warn!("Could not remove the Studio tool socket: {error}");
        }
    }
}

#[derive(Default)]
struct Registrations {
    entries: parking_lot::Mutex<Vec<Entry>>,
}

struct Entry {
    token: String,
    handler: Arc<dyn ToolHandler>,
    revoked: CancellationToken,
}

impl Registrations {
    /// Looks at every entry and every byte, so that the time taken says nothing about how much of
    /// a guess was right.
    fn find(&self, token: &str) -> Option<(Arc<dyn ToolHandler>, CancellationToken)> {
        let mut found = None;
        for entry in self.entries.lock().iter() {
            if equal_in_constant_time(entry.token.as_bytes(), token.as_bytes()) {
                found = Some((entry.handler.clone(), entry.revoked.clone()));
            }
        }
        found
    }
}

/// The length of a token is public, so only the contents are compared without an early return.
fn equal_in_constant_time(expected: &[u8], given: &[u8]) -> bool {
    if expected.len() != given.len() {
        return false;
    }
    let difference = expected
        .iter()
        .zip(given)
        .fold(0, |difference, (left, right)| difference | (left ^ right));
    std::hint::black_box(difference) == 0
}

pub struct Registration {
    /// Goes into `RunProfile::tool_server` unchanged.
    pub server: ToolServer,
    _revoke: Option<Box<dyn FnOnce() + Send>>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        if let Some(revoke) = self._revoke.take() {
            revoke();
        }
    }
}

/// Body of the hidden `moon --studio-tools <socket>`: MCP on stdio, JSON lines on the socket.
pub fn relay_main(socket: &Path) -> Result<()> {
    platform::relay(socket)
}

#[cfg(not(unix))]
mod platform {
    use super::*;

    const UNSUPPORTED: &str = "Moon Studio's tools need macOS or Linux.";

    pub(super) fn listen(
        _directory: &Path,
        _registrations: Arc<Registrations>,
        _stop: CancellationToken,
    ) -> Result<PathBuf> {
        anyhow::bail!(UNSUPPORTED)
    }

    pub(super) fn relay(_socket: &Path) -> Result<()> {
        anyhow::bail!(UNSUPPORTED)
    }
}

#[cfg(unix)]
mod platform {
    use std::{
        collections::HashMap,
        io::{BufRead as _, BufReader, Write as _},
        os::unix::{
            fs::{DirBuilderExt as _, PermissionsExt as _},
            net::UnixStream,
        },
        sync::mpsc,
    };

    use anyhow::{Context as _, bail, ensure};
    use serde_json::json;
    use studio_core::tools::{
        RELAY_PROTOCOL, RelayRequest, RelayResponse, SERVER_NAME, TOKEN_VARIABLE,
    };
    use tokio::{
        io::{AsyncBufRead, AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _},
        net::{UnixListener, unix::OwnedWriteHalf},
        task::JoinSet,
    };

    use super::*;

    /// A greeting is under 200 bytes, and whoever sends it has not proven anything yet.
    const GREETING_LIMIT: u64 = 4 * 1024;
    /// A `finish` call carries a whole document.
    const REQUEST_LIMIT: u64 = 16 * 1024 * 1024;

    /// Serves on a thread of its own with its own runtime, so that a caller needs none and a
    /// handler can use tokio.
    pub(super) fn listen(
        directory: &Path,
        registrations: Arc<Registrations>,
        stop: CancellationToken,
    ) -> Result<PathBuf> {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(directory)
            .with_context(|| format!("Cannot create {}", directory.display()))?;
        ensure!(
            std::fs::symlink_metadata(directory)?.is_dir(),
            "{} is not a directory",
            directory.display()
        );
        // Fails when someone else made the directory first, which is possible under `/tmp`.
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("Cannot make {} private", directory.display()))?;

        // Short, because a socket's path has room for about 100 bytes.
        let socket = directory.join(format!("t-{:08x}.sock", rand::random::<u32>()));
        let listener = std::os::unix::net::UnixListener::bind(&socket)
            .with_context(|| format!("Cannot open {}", socket.display()))?;
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        std::thread::Builder::new()
            .name("studio-tools".into())
            .spawn(move || {
                runtime.block_on(async move {
                    let listener = match UnixListener::from_std(listener) {
                        Ok(listener) => listener,
                        Err(error) => {
                            log::error!("Cannot serve Studio's tools: {error}");
                            return;
                        }
                    };
                    stop.run_until_cancelled(accept(listener, registrations))
                        .await;
                });
            })?;
        Ok(socket)
    }

    async fn accept(listener: UnixListener, registrations: Arc<Registrations>) {
        let mut connections = JoinSet::new();
        loop {
            tokio::select! {
                accepted = listener.accept() => match accepted {
                    Ok((stream, _)) => {
                        let registrations = registrations.clone();
                        connections.spawn(async move {
                            if let Err(error) = serve_connection(stream, &registrations).await {
                                log::warn!("A Studio tool connection failed: {error:#}");
                            }
                        });
                    }
                    Err(error) => {
                        log::error!("Cannot accept a Studio tool connection: {error}");
                        return;
                    }
                },
                Some(_) = connections.join_next() => {}
            }
        }
    }

    /// `None` when the peer closed the connection.
    async fn read_request(
        reader: &mut (impl AsyncBufRead + Unpin),
        limit: u64,
    ) -> Result<Option<RelayRequest>> {
        let mut line = Vec::new();
        reader.take(limit).read_until(b'\n', &mut line).await?;
        if line.is_empty() {
            return Ok(None);
        }
        ensure!(line.ends_with(b"\n"), "A request was cut short or too long");
        Ok(Some(serde_json::from_slice(&line)?))
    }

    async fn write_response(writer: &mut OwnedWriteHalf, response: &RelayResponse) -> Result<()> {
        let mut line = serde_json::to_vec(response)?;
        line.push(b'\n');
        writer.write_all(&line).await?;
        Ok(())
    }

    async fn serve_connection(
        stream: tokio::net::UnixStream,
        registrations: &Registrations,
    ) -> Result<()> {
        let (reader, mut writer) = stream.into_split();
        let mut reader = tokio::io::BufReader::new(reader);
        let Some(greeting) = read_request(&mut reader, GREETING_LIMIT).await? else {
            return Ok(());
        };
        let refusal = match greeting {
            RelayRequest::Hello { protocol, .. } if protocol != RELAY_PROTOCOL => {
                "This relay belongs to another version of Moon."
            }
            RelayRequest::Hello { token, .. } => match registrations.find(&token) {
                Some((handler, revoked)) => {
                    write_response(
                        &mut writer,
                        &RelayResponse::Welcome {
                            protocol: RELAY_PROTOCOL,
                        },
                    )
                    .await?;
                    // Dropping the calls in flight stops their commands, and closing the socket
                    // makes the relay exit.
                    return revoked
                        .run_until_cancelled(serve_requests(reader, writer, handler))
                        .await
                        .unwrap_or(Ok(()));
                }
                None => "The token is not valid.",
            },
            _ => "The first message must be a greeting.",
        };
        write_response(
            &mut writer,
            &RelayResponse::Refused {
                reason: refusal.into(),
            },
        )
        .await
    }

    async fn serve_requests(
        mut reader: tokio::io::BufReader<tokio::net::unix::OwnedReadHalf>,
        mut writer: OwnedWriteHalf,
        handler: Arc<dyn ToolHandler>,
    ) -> Result<()> {
        let (responses, mut outgoing) = tokio::sync::mpsc::unbounded_channel();
        // A CLI pings while a long tool runs, so calls must not hold up reading.
        let read = async move {
            let mut calls = JoinSet::new();
            while let Some(request) = read_request(&mut reader, REQUEST_LIMIT).await? {
                match request {
                    RelayRequest::Hello { .. } => bail!("A second greeting"),
                    RelayRequest::ListTools { id } => {
                        responses.send(RelayResponse::Tools {
                            id,
                            tools: handler.tools(),
                        })?;
                    }
                    RelayRequest::CallTool {
                        id,
                        name,
                        arguments,
                    } => {
                        let answer = handler.call(name, arguments);
                        let responses = responses.clone();
                        calls.spawn(async move {
                            let ToolAnswer { text, is_error } = answer.await;
                            let response = RelayResponse::Result { id, text, is_error };
                            if responses.send(response).is_err() {
                                log::debug!("A Studio tool answered after its CLI had left");
                            }
                        });
                    }
                }
                while calls.try_join_next().is_some() {}
            }
            anyhow::Ok(())
        };
        let write = async move {
            while let Some(response) = outgoing.recv().await {
                write_response(&mut writer, &response).await?;
            }
            anyhow::Ok(())
        };
        // Either end finishing means the CLI is gone, so the other one stops with it.
        tokio::select! {
            result = read => result,
            result = write => result,
        }
    }

    enum Event {
        FromCli(std::io::Result<String>),
        CliClosed,
        FromMoon(std::io::Result<String>),
        MoonClosed,
    }

    fn forward_lines(
        source: impl std::io::Read + Send + 'static,
        events: mpsc::Sender<Event>,
        line: fn(std::io::Result<String>) -> Event,
        closed: Event,
    ) -> Result<()> {
        std::thread::Builder::new().spawn(move || {
            for text in BufReader::new(source).lines() {
                let failed = text.is_err();
                // A send fails only when the relay is already leaving.
                if events.send(line(text)).is_err() || failed {
                    return;
                }
            }
            if events.send(closed).is_err() {
                log::debug!("The relay left before its input closed");
            }
        })?;
        Ok(())
    }

    fn send(stream: &mut UnixStream, request: &RelayRequest) -> Result<()> {
        let mut line = serde_json::to_vec(request)?;
        line.push(b'\n');
        stream
            .write_all(&line)
            .context("Lost the connection to Moon")
    }

    fn answer(output: &mut impl std::io::Write, message: Value) -> Result<()> {
        writeln!(output, "{message}")?;
        output.flush()?;
        Ok(())
    }

    fn reply(output: &mut impl std::io::Write, id: Value, result: Value) -> Result<()> {
        answer(
            output,
            json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        )
    }

    fn fail(output: &mut impl std::io::Write, id: Value, code: i64, message: &str) -> Result<()> {
        answer(
            output,
            json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }),
        )
    }

    /// Returns when the CLI closes its end, and fails when Moon's end goes away first.
    pub(super) fn relay(socket: &Path) -> Result<()> {
        let token = std::env::var(TOKEN_VARIABLE)
            .with_context(|| format!("{TOKEN_VARIABLE} is not set"))?;
        let mut moon = UnixStream::connect(socket)
            .with_context(|| format!("Cannot reach Moon at {}", socket.display()))?;
        send(
            &mut moon,
            &RelayRequest::Hello {
                token,
                protocol: RELAY_PROTOCOL,
            },
        )?;
        let mut from_moon = BufReader::new(moon.try_clone()?);
        let mut welcome = String::new();
        from_moon.read_line(&mut welcome)?;
        match serde_json::from_str(&welcome).context("Moon closed the connection")? {
            RelayResponse::Welcome { .. } => {}
            RelayResponse::Refused { reason } => bail!("Moon refused the connection: {reason}"),
            _ => bail!("Moon did not greet the relay"),
        }

        let (events, incoming) = mpsc::channel();
        // Nothing follows the welcome until the relay asks, so the buffer holds no more bytes.
        forward_lines(
            from_moon.into_inner(),
            events.clone(),
            Event::FromMoon,
            Event::MoonClosed,
        )?;
        forward_lines(std::io::stdin(), events, Event::FromCli, Event::CliClosed)?;

        let mut output = std::io::stdout().lock();
        // Moon numbers requests with integers, and a CLI may use any JSON value.
        let mut waiting = HashMap::new();
        let mut next_id = 0;
        for event in incoming {
            match event {
                Event::CliClosed => return Ok(()),
                Event::MoonClosed => break,
                Event::FromMoon(line) => match serde_json::from_str(&line?)? {
                    RelayResponse::Tools { id, tools } => {
                        if let Some(id) = waiting.remove(&id) {
                            reply(&mut output, id, json!({ "tools": tools }))?;
                        }
                    }
                    RelayResponse::Result { id, text, is_error } => {
                        if let Some(id) = waiting.remove(&id) {
                            let result = json!({
                                "content": [{ "type": "text", "text": text }],
                                "isError": is_error,
                            });
                            reply(&mut output, id, result)?;
                        }
                    }
                    RelayResponse::Welcome { .. } | RelayResponse::Refused { .. } => {
                        bail!("Moon greeted the relay twice")
                    }
                },
                Event::FromCli(line) => {
                    let line = line?;
                    if line.trim().is_empty() {
                        continue;
                    }
                    let Ok(mut message) = serde_json::from_str::<Value>(&line) else {
                        fail(&mut output, Value::Null, -32700, "Parse error")?;
                        continue;
                    };
                    let parameters = message
                        .get_mut("params")
                        .map(Value::take)
                        .unwrap_or_default();
                    // Notifications have no id, and responses have no method.
                    let (Some(id), Some(method)) = (
                        message.get("id").cloned(),
                        message.get("method").and_then(Value::as_str),
                    ) else {
                        continue;
                    };
                    let request = match method {
                        "initialize" => {
                            let result = json!({
                                "protocolVersion": parameters.get("protocolVersion"),
                                "capabilities": { "tools": {} },
                                "serverInfo": {
                                    "name": SERVER_NAME,
                                    "version": env!("CARGO_PKG_VERSION"),
                                },
                            });
                            reply(&mut output, id, result)?;
                            continue;
                        }
                        "ping" => {
                            reply(&mut output, id, json!({}))?;
                            continue;
                        }
                        "tools/list" => RelayRequest::ListTools { id: next_id },
                        "tools/call" => {
                            let Some(name) = parameters.get("name").and_then(Value::as_str) else {
                                fail(&mut output, id, -32602, "A tool call needs a name")?;
                                continue;
                            };
                            RelayRequest::CallTool {
                                id: next_id,
                                name: name.into(),
                                arguments: parameters
                                    .get("arguments")
                                    .cloned()
                                    .unwrap_or_else(|| json!({})),
                            }
                        }
                        _ => {
                            fail(&mut output, id, -32601, "Method not found")?;
                            continue;
                        }
                    };
                    waiting.insert(next_id, id);
                    next_id += 1;
                    send(&mut moon, &request)?;
                }
            }
        }
        bail!("Lost the connection to Moon")
    }
}
