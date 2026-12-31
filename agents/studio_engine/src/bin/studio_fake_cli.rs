//! Stands in for `claude` and `codex app-server` in tests: it speaks each CLI's protocol and plays
//! a JSON script instead of asking a model.
//!
//! `STUDIO_FAKE_SCRIPT` names a script file, or a folder with one file for each agent run
//! (`Developer-1.json`, `Developer-2.json`). Without it, the nearest `studio-fake-scripts` folder
//! above the working directory or an `--add-dir` directory is used, because a test cannot set the
//! environment of one adapter.
//!
//! `{"exit": 0}` ends the turn. Resuming the same conversation plays the steps after it.

use std::{
    io::{BufRead as _, Write as _},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow, bail};
use futures::{AsyncBufReadExt as _, AsyncWriteExt as _, StreamExt as _, executor::block_on};
use serde_json::{Value, json};
use studio_core::outcome::FENCE;
use util::command::{Child, Stdio, new_command};

const SCRIPTS_DIRECTORY: &str = "studio-fake-scripts";

fn main() -> Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match arguments.first().map(String::as_str) {
        Some("--studio-tools") => studio_engine::tool_server::relay_main(Path::new(
            arguments.get(1).context("--studio-tools needs a socket")?,
        )),
        Some("--studio-reaper") => studio_engine::reaper::reaper_main(
            arguments
                .get(1)
                .context("--studio-reaper needs an instance")?,
        ),
        Some("--version") => {
            let called_as = std::env::args().next().unwrap_or_default();
            let version = if called_as.ends_with("codex") {
                "codex-cli 0.180.0"
            } else {
                "2.1.287 (Claude Code)"
            };
            print_line(version)
        }
        _ if arguments.iter().any(|argument| argument == "app-server") => Codex::default().serve(),
        _ => Claude::new(arguments).serve(),
    }
}

fn print_line(line: &str) -> Result<()> {
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{line}")?;
    stdout.flush()?;
    Ok(())
}

fn send(frame: Value) -> Result<()> {
    print_line(&frame.to_string())
}

/// `None` once the caller has closed stdin.
fn receive() -> Result<Option<Value>> {
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        if !line.trim().is_empty() {
            return Ok(Some(serde_json::from_str(&line)?));
        }
    }
    Ok(None)
}

fn text<'a>(value: &'a Value, pointer: &str) -> &'a str {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// `You are the Developer.` is `Developer`; `You are Main Agent in Moon Studio.` is `MainAgent`.
fn agent_name(instructions: &str) -> Option<String> {
    let line = instructions.lines().next()?.strip_prefix("You are ")?;
    let line = line.strip_prefix("the ").unwrap_or(line);
    let name = line.split(['.', ',']).next()?;
    let name = name.split(" in ").next()?.replace(' ', "");
    (!name.is_empty()).then_some(name)
}

/// Where one conversation is in its script. Saved next to the script, so that `resume`, which is a
/// new process, goes on from there.
struct Script {
    id: String,
    path: PathBuf,
    steps: Vec<Value>,
    next: usize,
}

impl Script {
    fn source(add_directories: &[PathBuf]) -> Result<PathBuf> {
        if let Some(path) = std::env::var_os("STUDIO_FAKE_SCRIPT") {
            return Ok(path.into());
        }
        std::iter::once(std::env::current_dir()?)
            .chain(add_directories.iter().cloned())
            .find_map(|start| {
                start
                    .ancestors()
                    .map(|directory| directory.join(SCRIPTS_DIRECTORY))
                    .find(|directory| directory.is_dir())
            })
            .context("STUDIO_FAKE_SCRIPT is not set and there is no studio-fake-scripts folder")
    }

    fn directory_of(source: &Path) -> &Path {
        if source.is_dir() {
            source
        } else {
            source.parent().unwrap_or(Path::new("."))
        }
    }

    fn state_path(directory: &Path, id: &str) -> PathBuf {
        directory.join(format!(".{id}.state"))
    }

    fn start(source: &Path, instructions: &str) -> Result<Self> {
        let directory = Self::directory_of(source);
        if !source.is_dir() {
            let id = format!(
                "fake-{}-{}",
                std::process::id(),
                std::time::UNIX_EPOCH.elapsed()?.as_nanos()
            );
            return Self::load(id, source.to_owned(), 0);
        }
        // A run without instructions, such as one straight from an adapter, is `Agent`.
        let name = agent_name(instructions).unwrap_or_else(|| "Agent".to_owned());
        for run in 1.. {
            let id = format!("{name}-{run}");
            let path = directory.join(format!("{id}.json"));
            if !path.is_file() {
                bail!("there is no script {}", path.display());
            }
            // Creating the state file claims the script, even between processes that run at once.
            match std::fs::File::create_new(Self::state_path(directory, &id)) {
                Ok(_) => return Self::load(id, path, 0),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.into()),
            }
        }
        bail!("too many runs of {name}")
    }

    fn resume(source: &Path, id: &str) -> Result<Self> {
        let state = std::fs::read(Self::state_path(Self::directory_of(source), id))
            .with_context(|| format!("No conversation found with session ID: {id}"))?;
        let state: Value = serde_json::from_slice(&state)?;
        let next = state["next"].as_u64().context("broken state file")?;
        Self::load(
            id.to_owned(),
            text(&state, "/script").into(),
            usize::try_from(next)?,
        )
    }

    fn load(id: String, path: PathBuf, next: usize) -> Result<Self> {
        let source = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
        let script: Value = serde_json::from_slice(&source)
            .with_context(|| format!("parsing {}", path.display()))?;
        let steps = script["steps"]
            .as_array()
            .with_context(|| format!("{} has no `steps`", path.display()))?
            .clone();
        let script = Self {
            id,
            path,
            steps,
            next,
        };
        script.save()?;
        Ok(script)
    }

    fn save(&self) -> Result<()> {
        let directory = self.path.parent().unwrap_or(Path::new("."));
        let state = json!({ "script": self.path, "next": self.next });
        std::fs::write(Self::state_path(directory, &self.id), state.to_string())?;
        Ok(())
    }

    fn take(&mut self) -> Result<Option<Value>> {
        let step = self.steps.get(self.next).cloned();
        if step.is_some() {
            self.next += 1;
            self.save()?;
        }
        Ok(step)
    }
}

enum Question<'a> {
    Exec(&'a str),
    Edit(PathBuf),
    Network(&'a str),
}

enum Failure {
    RateLimit(Option<i64>),
    Offline,
    SignIn,
    /// The script's `expect` did not hold.
    Unexpected(String),
}

enum Turn {
    /// Every step was played, or `exit` was 0.
    Ended,
    Failed(Failure),
}

/// What differs between the two protocols.
trait Speaker {
    fn say(&mut self, text: &str) -> Result<()>;
    fn wrote(&mut self, id: &str, path: &Path, content: &str, is_new: bool) -> Result<()>;
    /// Returns whether it was allowed.
    fn ask(&mut self, id: &str, question: Question) -> Result<bool>;
    fn call(&mut self, id: &str, tool: &str, arguments: &Value) -> Result<()>;
}

fn play(speaker: &mut impl Speaker, script: &mut Script) -> Result<Turn> {
    while let Some(step) = script.take()? {
        let fields = step.as_object().context("a step must be an object")?;
        let id = format!("{}-{}", script.id, script.next);
        let has = |key: &str| fields.contains_key(key);
        if has("say") {
            speaker.say(text(&step, "/say"))?;
        } else if has("write") {
            let path = std::env::current_dir()?.join(text(&step, "/write/path"));
            let content = text(&step, "/write/text");
            let is_new = !path.exists();
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&path, content)?;
            speaker.wrote(&id, &path, content, is_new)?;
        } else if has("ask") {
            let question = if let Some(command) = step["ask"]["exec"].as_str() {
                Question::Exec(command)
            } else if let Some(path) = step["ask"]["edit"].as_str() {
                Question::Edit(std::env::current_dir()?.join(path))
            } else if let Some(host) = step["ask"]["network"].as_str() {
                Question::Network(host)
            } else {
                bail!("`ask` needs `exec`, `edit` or `network`");
            };
            let allowed = speaker.ask(&id, question)?;
            let answer = if allowed { "allow" } else { "deny" };
            if let Some(expected) = step["expect"].as_str()
                && expected != answer
            {
                // Through the protocol, so that the run's error says what differed.
                return Ok(Turn::Failed(Failure::Unexpected(format!(
                    "step {}: expected {expected}, got {answer}",
                    script.next
                ))));
            }
        } else if has("call") {
            speaker.call(&id, text(&step, "/call/tool"), &step["call"]["arguments"])?;
        } else if has("finish_in_text") {
            speaker.say(&format!("\n```{FENCE}\n{}\n```\n", step["finish_in_text"]))?;
        } else if has("sleep_ms") {
            let milliseconds = step["sleep_ms"]
                .as_u64()
                .context("`sleep_ms` is a number")?;
            std::thread::sleep(Duration::from_millis(milliseconds));
        } else if has("malformed") {
            print_line(r#"{"type":"assistant","message":"#)?;
        } else if has("hang") {
            loop {
                std::thread::park();
            }
        } else if has("crash") {
            std::process::exit(137);
        } else if has("exit") {
            let code = i32::try_from(step["exit"].as_i64().context("`exit` is a number")?)?;
            if code != 0 {
                std::process::exit(code);
            }
            return Ok(Turn::Ended);
        } else if has("rate_limit") {
            let until = step["rate_limit"]["until"].as_i64();
            return Ok(Turn::Failed(Failure::RateLimit(until)));
        } else if has("offline") {
            return Ok(Turn::Failed(Failure::Offline));
        } else if has("needs_sign_in") {
            return Ok(Turn::Failed(Failure::SignIn));
        } else {
            bail!("unknown step: {step}");
        }
    }
    Ok(Turn::Ended)
}

/// The MCP client each CLI has for the server Moon gives it.
struct Tools {
    child: Child,
    lines: futures::stream::BoxStream<'static, std::io::Result<String>>,
    requests: u64,
}

impl Tools {
    fn start(server: &Value) -> Result<Self> {
        let program = server["command"]
            .as_str()
            .context("no tool server was given to this run")?;
        let mut command = new_command(program);
        command
            .args(
                server["args"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str),
            )
            .envs(
                server["env"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter_map(|(key, value)| Some((key, value.as_str()?))),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        let mut child = command
            .spawn()
            .with_context(|| format!("starting the tool server {program}"))?;
        let output = child.stdout.take().context("no stdout")?;
        let mut tools = Self {
            child,
            lines: futures::io::BufReader::new(output).lines().boxed(),
            requests: 0,
        };
        tools.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "studio_fake_cli", "version": "1" },
            }),
        )?;
        tools.write(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))?;
        Ok(tools)
    }

    fn write(&mut self, message: Value) -> Result<()> {
        let input = self.child.stdin.as_mut().context("no stdin")?;
        block_on(async {
            input.write_all(format!("{message}\n").as_bytes()).await?;
            input.flush().await
        })?;
        Ok(())
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        self.requests += 1;
        let id = self.requests;
        self.write(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))?;
        while let Some(line) = block_on(self.lines.next()) {
            let response: Value = serde_json::from_str(&line?)?;
            if response["id"] == id {
                if let Some(error) = response.get("error") {
                    bail!("the tool server refused {method}: {error}");
                }
                return Ok(response["result"].clone());
            }
        }
        Err(anyhow!("the tool server closed during {method}"))
    }

    /// The text of the answer and whether it is an error for the agent.
    fn call(&mut self, tool: &str, arguments: &Value) -> Result<(String, bool)> {
        let result = self.request(
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        )?;
        let answer = result["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        Ok((answer, result["isError"].as_bool().unwrap_or(false)))
    }
}

impl Drop for Tools {
    fn drop(&mut self) {
        if let Err(error) = self.child.kill() {
            eprintln!("could not stop the tool server: {error}");
        }
    }
}

struct Claude {
    resume: Option<String>,
    add_directories: Vec<PathBuf>,
    instructions: String,
    server: Value,
    settings: Value,
    built_in_tools: Vec<String>,
    tools: Option<Tools>,
    session_id: String,
    said: String,
}

impl Claude {
    fn new(arguments: Vec<String>) -> Self {
        let mut claude = Self {
            resume: None,
            add_directories: Vec::new(),
            instructions: String::new(),
            server: Value::Null,
            settings: Value::Null,
            built_in_tools: ["Bash", "Read", "Edit", "Write"]
                .map(str::to_owned)
                .to_vec(),
            tools: None,
            session_id: String::new(),
            said: String::new(),
        };
        let mut arguments = arguments.into_iter();
        while let Some(argument) = arguments.next() {
            if let Some(id) = argument.strip_prefix("--resume=") {
                claude.resume = Some(id.to_owned());
                continue;
            }
            let mut value = || arguments.next().unwrap_or_default();
            match argument.as_str() {
                "--resume" => claude.resume = Some(value()),
                "--system-prompt" | "--append-system-prompt" => claude.instructions = value(),
                "--add-dir" => claude.add_directories.push(value().into()),
                "--settings" => {
                    claude.settings = serde_json::from_str(&value()).unwrap_or_default()
                }
                "--tools" => {
                    claude.built_in_tools = value()
                        .split(',')
                        .filter(|tool| !tool.is_empty())
                        .map(str::to_owned)
                        .collect()
                }
                "--mcp-config" => {
                    let config: Value = serde_json::from_str(&value()).unwrap_or_default();
                    claude.server = config
                        .pointer("/mcpServers/moon")
                        .cloned()
                        .unwrap_or_default();
                }
                _ => {}
            }
        }
        claude
    }

    fn serve(mut self) -> Result<()> {
        let mut script = None;
        while let Some(frame) = receive()? {
            match text(&frame, "/type") {
                "control_request" => self.answer(&frame)?,
                "user" => {
                    if script.is_none() {
                        script = Some(self.open()?);
                    }
                    let Some(script) = script.as_mut() else {
                        bail!("no script");
                    };
                    if let Some(uuid) = frame["uuid"].as_str() {
                        send(json!({
                            "type": "user", "uuid": uuid, "parent_tool_use_id": null,
                            "message": frame["message"],
                        }))?;
                    }
                    self.said.clear();
                    let turn = play(&mut self, script)?;
                    let exited = script
                        .next
                        .checked_sub(1)
                        .and_then(|last| script.steps.get(last))
                        .is_some_and(|step| step.get("exit").is_some());
                    self.end(turn)?;
                    if exited {
                        return Ok(());
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn open(&mut self) -> Result<Script> {
        let source = Script::source(&self.add_directories)?;
        let script = match &self.resume {
            Some(id) => Script::resume(&source, id)?,
            None => Script::start(&source, &self.instructions)?,
        };
        self.session_id = script.id.clone();
        send(json!({
            "type": "system", "subtype": "init", "model": "claude-fake",
            "tools": self.built_in_tools, "cwd": std::env::current_dir()?,
            "session_id": self.session_id, "permissionMode": "default",
        }))?;
        Ok(script)
    }

    fn answer(&self, frame: &Value) -> Result<()> {
        let response = match text(frame, "/request/subtype") {
            "initialize" => json!({ "commands": [], "models": [] }),
            "get_settings" => json!({ "effective": self.settings }),
            _ => json!({}),
        };
        send(json!({
            "type": "control_response",
            "response": {
                "subtype": "success", "request_id": frame["request_id"], "response": response,
            },
        }))
    }

    fn end(&mut self, turn: Turn) -> Result<()> {
        let Turn::Failed(failure) = turn else {
            return send(json!({
                "type": "result", "subtype": "success", "is_error": false, "result": self.said,
                "errors": [], "usage": { "input_tokens": 100, "output_tokens": 20 },
                "session_id": self.session_id,
            }));
        };
        // The frames a real CLI printed against a fake API (spike WP-002).
        let (code, message, status) = match &failure {
            Failure::RateLimit(Some(until)) => {
                send(json!({
                    "type": "rate_limit_event",
                    "rate_limit_info": {
                        "status": "rejected", "resetsAt": until, "rateLimitType": "five_hour",
                        "isUsingOverage": false,
                    },
                }))?;
                (
                    "rate_limit",
                    "You've hit your 5-hour limit · resets 9am (UTC)",
                    429,
                )
            }
            Failure::RateLimit(None) => (
                "rate_limit",
                "API Error: Request rejected (429) · This request would exceed your account's \
                 rate limit.",
                429,
            ),
            Failure::Offline => ("unknown", "API Error: Connection error (ENOTFOUND)", 0),
            Failure::SignIn => (
                "authentication_failed",
                "Not logged in · Please log in",
                401,
            ),
            Failure::Unexpected(message) => ("unknown", message.as_str(), 0),
        };
        send(json!({
            "type": "assistant", "error": code,
            "message": { "content": [{ "type": "text", "text": message }] },
        }))?;
        send(json!({
            "type": "result", "subtype": "success", "is_error": true, "result": message,
            "api_error_status": status, "session_id": self.session_id,
        }))?;
        std::process::exit(1)
    }

    fn tool_use(&self, id: &str, name: &str, input: Value) -> Result<()> {
        send(json!({
            "type": "assistant", "parent_tool_use_id": null,
            "message": { "content": [
                { "type": "tool_use", "id": id, "name": name, "input": input },
            ] },
        }))
    }

    fn tool_result(&self, id: &str, content: &str, is_error: bool) -> Result<()> {
        send(json!({
            "type": "user", "parent_tool_use_id": null,
            "message": { "content": [{
                "type": "tool_result", "tool_use_id": id, "content": content,
                "is_error": is_error,
            }] },
        }))
    }
}

impl Speaker for Claude {
    fn say(&mut self, text: &str) -> Result<()> {
        self.said.push_str(text);
        send(json!({
            "type": "stream_event", "parent_tool_use_id": null,
            "event": {
                "type": "content_block_delta",
                "delta": { "type": "text_delta", "text": text },
            },
        }))?;
        // The message in full, which is how the CLI says that it is complete.
        send(json!({
            "type": "assistant", "parent_tool_use_id": null,
            "message": { "content": [{ "type": "text", "text": text }] },
        }))
    }

    fn wrote(&mut self, id: &str, path: &Path, content: &str, _is_new: bool) -> Result<()> {
        self.tool_use(
            id,
            "Write",
            json!({ "file_path": path, "content": content }),
        )?;
        self.tool_result(id, "File written", false)
    }

    fn ask(&mut self, id: &str, question: Question) -> Result<bool> {
        let (name, input) = match question {
            Question::Exec(command) => ("Bash", json!({ "command": command })),
            Question::Edit(path) => ("Edit", json!({ "file_path": path })),
            Question::Network(host) => ("SandboxNetworkAccess", json!({ "host": host })),
        };
        self.tool_use(id, name, input.clone())?;
        send(json!({
            "type": "control_request", "request_id": id,
            "request": {
                "subtype": "can_use_tool", "tool_name": name, "input": input, "tool_use_id": id,
            },
        }))?;
        while let Some(frame) = receive()? {
            match text(&frame, "/type") {
                "control_request" => self.answer(&frame)?,
                "control_response" if text(&frame, "/response/request_id") == id => {
                    let allowed = text(&frame, "/response/response/behavior") == "allow";
                    let content = if allowed {
                        "ok"
                    } else {
                        text(&frame, "/response/response/message")
                    };
                    self.tool_result(id, content, !allowed)?;
                    return Ok(allowed);
                }
                _ => {}
            }
        }
        bail!("stdin closed before the question was answered")
    }

    fn call(&mut self, id: &str, tool: &str, arguments: &Value) -> Result<()> {
        self.tool_use(id, &format!("mcp__moon__{tool}"), arguments.clone())?;
        if self.tools.is_none() {
            self.tools = Some(Tools::start(&self.server)?);
        }
        let tools = self.tools.as_mut().context("no tool server")?;
        let (answer, is_error) = tools.call(tool, arguments)?;
        self.tool_result(id, &answer, is_error)
    }
}

#[derive(Default)]
struct Codex {
    instructions: String,
    server: Value,
    dynamic_tools: bool,
    tools: Option<Tools>,
    script: Option<Script>,
    thread_id: String,
    turns: u64,
    messages: u64,
    requests: u64,
}

impl Codex {
    fn serve(mut self) -> Result<()> {
        while let Some(frame) = receive()? {
            let id = frame["id"].clone();
            let params = &frame["params"];
            match text(&frame, "/method") {
                "initialize" => respond(&id, json!({ "userAgent": "studio_fake_cli" }))?,
                "config/read" => respond(&id, json!({ "config": { "mcp_servers": {} } }))?,
                "model/list" => respond(&id, json!({ "data": [], "nextCursor": null }))?,
                method @ ("thread/start" | "thread/resume" | "thread/fork") => {
                    match self.open(method, params) {
                        Ok(opened) => respond(&id, opened)?,
                        Err(error) => respond_error(&id, &format!("{error:#}"))?,
                    }
                }
                "turn/start" => self.turn(&id)?,
                "turn/interrupt" | "turn/steer" => respond(&id, json!({}))?,
                "" | "initialized" => {}
                method => respond_error(&id, &format!("unsupported method: {method}"))?,
            }
        }
        Ok(())
    }

    fn open(&mut self, method: &str, params: &Value) -> Result<Value> {
        let base = text(params, "/baseInstructions");
        self.instructions = if agent_name(base).is_some() {
            base.to_owned()
        } else {
            text(params, "/developerInstructions").to_owned()
        };
        self.dynamic_tools = params["dynamicTools"].is_array();
        self.server = codex_tool_server(&params["config"]);
        let source = Script::source(&[])?;
        let script = if method == "thread/resume" {
            Script::resume(&source, text(params, "/threadId"))?
        } else {
            Script::start(&source, &self.instructions)?
        };
        self.thread_id = script.id.clone();
        self.script = Some(script);
        let profile = params["permissions"].as_str();
        let mut opened = json!({
            "thread": { "id": self.thread_id },
            "activePermissionProfile": profile.map(|profile| json!({ "id": profile })),
            "sandbox": { "type": "workspaceWrite", "networkAccess": false },
            "instructionSources": [],
        });
        if params["isolatedDynamicTools"] == true {
            opened["isolatedDynamicTools"] = true.into();
        }
        Ok(opened)
    }

    fn turn(&mut self, request: &Value) -> Result<()> {
        let Some(mut script) = self.script.take() else {
            return respond_error(request, "no thread was started");
        };
        self.turns += 1;
        let turn = self.turn_id();
        respond(request, json!({ "turn": { "id": turn } }))?;
        self.notify("turn/started", json!({ "turn": { "id": turn } }))?;
        let played = play(self, &mut script)?;
        self.script = Some(script);
        let Turn::Failed(failure) = played else {
            return self.notify(
                "turn/completed",
                json!({ "turn": { "id": turn, "status": "completed" } }),
            );
        };
        // The frames a real CLI printed against a fake API (spike WP-003).
        let (message, code) = match &failure {
            Failure::RateLimit(until) => {
                if let Some(until) = until {
                    self.notify(
                        "account/rateLimits/updated",
                        json!({ "rateLimits": {
                            "limitId": "codex",
                            "primary": {
                                "usedPercent": 100, "windowDurationMins": 300, "resetsAt": until,
                            },
                        } }),
                    )?;
                }
                (
                    "You’ve hit your usage limit. Try again at 9:00 AM.",
                    "usageLimitExceeded",
                )
            }
            Failure::Offline => ("dns error: failed to lookup address information", "other"),
            Failure::SignIn => ("401 Unauthorized: please log in", "unauthorized"),
            Failure::Unexpected(message) => (message.as_str(), "other"),
        };
        let error = json!({ "message": message, "codexErrorInfo": code });
        self.notify(
            "error",
            json!({ "error": error, "willRetry": false, "turnId": turn }),
        )?;
        self.notify(
            "turn/completed",
            json!({ "turn": { "id": turn, "status": "failed", "error": error } }),
        )
    }

    fn turn_id(&self) -> String {
        format!("turn-{}", self.turns)
    }

    fn notify(&self, method: &str, mut params: Value) -> Result<()> {
        params["threadId"] = self.thread_id.as_str().into();
        send(json!({ "method": method, "params": params }))
    }

    fn item(&self, phase: &str, item: Value) -> Result<()> {
        self.notify(
            &format!("item/{phase}"),
            json!({ "turnId": self.turn_id(), "item": item }),
        )
    }

    /// Sends a request to the caller and waits for its result.
    fn request(&mut self, method: &str, mut params: Value) -> Result<Value> {
        self.requests += 1;
        let id = self.requests;
        params["threadId"] = self.thread_id.as_str().into();
        params["turnId"] = self.turn_id().into();
        send(json!({ "id": id, "method": method, "params": params }))?;
        while let Some(frame) = receive()? {
            if frame.get("method").is_some() {
                respond(&frame["id"], json!({}))?;
            } else if frame["id"] == id {
                if let Some(error) = frame.get("error") {
                    bail!("{method} was refused: {error}");
                }
                return Ok(frame["result"].clone());
            }
        }
        bail!("stdin closed before {method} was answered")
    }
}

/// Moon sends the configuration with dotted keys; a nested table means the same.
fn codex_tool_server(config: &Value) -> Value {
    if let Some(server) = config.pointer("/mcp_servers/moon") {
        return server.clone();
    }
    let field = |name: &str| config[format!("mcp_servers.moon.{name}")].clone();
    let table = config["mcp_servers.moon"].clone();
    if table.is_object() {
        table
    } else {
        json!({ "command": field("command"), "args": field("args"), "env": field("env") })
    }
}

fn respond(id: &Value, result: Value) -> Result<()> {
    send(json!({ "id": id, "result": result }))
}

fn respond_error(id: &Value, message: &str) -> Result<()> {
    send(json!({ "id": id, "error": { "code": -32600, "message": message } }))
}

fn file_change(id: &str, path: &Path, content: &str, is_new: bool) -> Value {
    let kind = if is_new { "add" } else { "update" };
    json!({
        "type": "fileChange", "id": id, "status": "inProgress",
        "changes": [{ "path": path, "kind": { "type": kind }, "diff": content }],
    })
}

impl Speaker for Codex {
    fn say(&mut self, text: &str) -> Result<()> {
        self.messages += 1;
        let item = format!("message-{}", self.messages);
        self.notify(
            "item/agentMessage/delta",
            json!({ "turnId": self.turn_id(), "itemId": item, "delta": text }),
        )?;
        self.item(
            "completed",
            json!({ "type": "agentMessage", "id": item, "text": text }),
        )
    }

    fn wrote(&mut self, id: &str, path: &Path, content: &str, is_new: bool) -> Result<()> {
        let mut item = file_change(id, path, content, is_new);
        self.item("started", item.clone())?;
        item["status"] = "completed".into();
        self.item("completed", item)
    }

    fn ask(&mut self, id: &str, question: Question) -> Result<bool> {
        match question {
            Question::Exec(command) => {
                let mut item = json!({
                    "type": "commandExecution", "id": id, "command": command,
                    "status": "inProgress",
                });
                self.item("started", item.clone())?;
                let answer = self.request(
                    "item/commandExecution/requestApproval",
                    json!({
                        "itemId": id, "command": command, "cwd": std::env::current_dir()?,
                    }),
                )?;
                let allowed = answer["decision"] == "accept";
                item["status"] = if allowed { "completed" } else { "declined" }.into();
                self.item("completed", item)?;
                Ok(allowed)
            }
            Question::Edit(path) => {
                let mut item = file_change(id, &path, "", false);
                self.item("started", item.clone())?;
                let answer =
                    self.request("item/fileChange/requestApproval", json!({ "itemId": id }))?;
                let allowed = answer["decision"] == "accept";
                item["status"] = if allowed { "completed" } else { "declined" }.into();
                self.item("completed", item)?;
                Ok(allowed)
            }
            Question::Network(host) => {
                let answer = self.request(
                    "item/permissions/requestApproval",
                    json!({
                        "itemId": id, "reason": host,
                        "permissions": { "network": { "enabled": true } },
                    }),
                )?;
                Ok(answer["permissions"]["network"]["enabled"] == true)
            }
        }
    }

    fn call(&mut self, id: &str, tool: &str, arguments: &Value) -> Result<()> {
        if self.dynamic_tools {
            // The caller runs the tool itself; Codex only reports it.
            let answer = self.request(
                "item/tool/call",
                json!({ "callId": id, "tool": tool, "arguments": arguments }),
            )?;
            return self.item(
                "completed",
                json!({
                    "type": "dynamicToolCall", "id": id, "tool": tool, "arguments": arguments,
                    "status": "completed", "success": answer["success"],
                    "contentItems": answer["contentItems"],
                }),
            );
        }
        let mut item = json!({
            "type": "mcpToolCall", "id": id, "server": "moon", "tool": tool,
            "arguments": arguments, "status": "inProgress",
        });
        self.item("started", item.clone())?;
        if self.tools.is_none() {
            self.tools = Some(Tools::start(&self.server)?);
        }
        let tools = self.tools.as_mut().context("no tool server")?;
        let (answer, is_error) = tools.call(tool, arguments)?;
        item["status"] = if is_error { "failed" } else { "completed" }.into();
        item["result"] = json!({ "content": [{ "type": "text", "text": answer }] });
        self.item("completed", item)
    }
}
