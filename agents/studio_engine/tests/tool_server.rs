//! The tool server, the relay and the reaper, over real processes.
//!
//! This test binary stands in for `moon`: `executable` is a two-line script that runs one of the
//! ignored `helper_` tests below in place of a hidden mode.
#![cfg(unix)]
#![allow(
    clippy::disallowed_methods,
    reason = "these tests drive processes and block on them on purpose"
)]

use std::{
    io::{BufRead as _, BufReader, Read as _, Write as _},
    os::unix::{fs::PermissionsExt as _, net::UnixStream, process::CommandExt as _},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, ExitStatus, Stdio},
    sync::{Arc, Mutex, MutexGuard, mpsc},
    time::{Duration, Instant},
};

use futures::{FutureExt as _, future::BoxFuture};
use serde_json::{Value, json};
use studio_core::{
    model::AgentRunId,
    tools::{INSTANCE_VARIABLE, RUN_VARIABLE, TOKEN_VARIABLE, ToolSpec},
};
use studio_engine::{
    reaper::{Reaper, kill_left_behind, kill_marked, reaper_main, sandbox_marker},
    tool_server::{Registration, ToolAnswer, ToolHandler, ToolServerHost, relay_main},
};
use sysinfo::{Pid, ProcessStatus, ProcessesToUpdate, System};

const ARGUMENT: &str = "STUDIO_TEST_ARGUMENT";
const PATIENCE: Duration = Duration::from_secs(20);

/// A script that answers to `--studio-tools` and `--studio-reaper`, as `moon` does.
fn stand_in(directory: &Path) -> PathBuf {
    let path = directory.join("moon");
    let binary = std::env::current_exe().expect("the test binary");
    let script = format!(
        "#!/bin/sh\n\
         case \"$1\" in --studio-tools) role=relay;; --studio-reaper) role=reaper;; esac\n\
         {ARGUMENT}=\"$2\" exec '{}' helper_$role --exact --ignored --nocapture --quiet\n",
        binary.display()
    );
    // A shell writes it, so that no test running beside this one inherits a descriptor that would
    // make the script "busy".
    let status = Command::new("/bin/sh")
        .args(["-c", "printf %s \"$1\" > \"$0\" && chmod 755 \"$0\""])
        .arg(&path)
        .arg(script)
        .status()
        .expect("write the stand-in");
    assert!(status.success());
    path
}

fn argument() -> Option<String> {
    std::env::var(ARGUMENT).ok()
}

#[test]
#[ignore = "a process that the other tests start"]
fn helper_relay() {
    if let Some(socket) = argument()
        && let Err(error) = relay_main(Path::new(&socket))
    {
        eprintln!("{error:#}");
        std::process::exit(1);
    }
}

#[test]
#[ignore = "a process that the other tests start"]
fn helper_reaper() {
    if let Some(instance) = argument() {
        reaper_main(&instance).expect("reap");
    }
}

#[derive(Default)]
struct Calls {
    seen: Mutex<Vec<(String, Value)>>,
    release: Mutex<Option<futures::channel::oneshot::Receiver<()>>>,
}

struct Handler(Arc<Calls>);

impl ToolHandler for Handler {
    fn tools(&self) -> Vec<ToolSpec> {
        vec![studio_core::tools::finish_tool()]
    }

    fn call(&self, name: String, arguments: Value) -> BoxFuture<'static, ToolAnswer> {
        self.0
            .seen
            .lock()
            .expect("lock")
            .push((name.clone(), arguments));
        let release = self.0.release.lock().expect("lock").take();
        async move {
            if name == "wait"
                && let Some(release) = release
            {
                release.await.ok();
            }
            ToolAnswer {
                is_error: name != "finish" && name != "wait",
                text: format!("answer to {name}"),
            }
        }
        .boxed()
    }
}

struct Studio {
    directory: tempfile::TempDir,
    host: Arc<ToolServerHost>,
    calls: Arc<Calls>,
}

impl Studio {
    fn new() -> Self {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let executable = stand_in(directory.path());
        let host =
            ToolServerHost::start(&directory.path().join("run"), executable, unique_instance())
                .expect("start the host");
        Self {
            directory,
            host,
            calls: Arc::default(),
        }
    }

    fn register(&self) -> Registration {
        self.host
            .serve(Some(AgentRunId(7)), Arc::new(Handler(self.calls.clone())))
            .expect("serve")
    }
}

/// An MCP client as small as a CLI needs to be.
struct Client {
    relay: Child,
    input: Option<ChildStdin>,
    messages: mpsc::Receiver<Value>,
}

impl Client {
    fn start(registration: &Registration) -> Self {
        let server = &registration.server;
        let mut relay = Command::new(&server.command)
            .args(&server.arguments)
            .envs(&server.environment)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("start the relay");
        let output = relay.stdout.take().expect("stdout");
        let (sender, messages) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                let Ok(line) = line else { return };
                // The test harness prints around what the relay prints.
                let Some(start) = line.find('{') else {
                    continue;
                };
                let message = serde_json::from_str(&line[start..]).expect("JSON from the relay");
                if sender.send(message).is_err() {
                    return;
                }
            }
        });
        Self {
            input: relay.stdin.take(),
            relay,
            messages,
        }
    }

    fn send(&mut self, message: Value) {
        let input = self.input.as_mut().expect("stdin is open");
        writeln!(input, "{message}").expect("write to the relay");
    }

    fn receive(&mut self) -> Value {
        self.messages
            .recv_timeout(PATIENCE)
            .expect("a message from the relay")
    }

    fn request(&mut self, id: impl Into<Value>, method: &str, parameters: Value) -> Value {
        let id = id.into();
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": parameters }));
        let response = self.receive();
        assert_eq!(response["id"], id, "{response}");
        response
    }

    fn exit(mut self) -> ExitStatus {
        let deadline = Instant::now() + PATIENCE;
        loop {
            if let Some(status) = self.relay.try_wait().expect("wait") {
                return status;
            }
            assert!(Instant::now() < deadline, "the relay did not exit");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[test]
fn fr_ses_07_ac1_finish_reaches_moon_through_the_relay() {
    let studio = Studio::new();
    let registration = studio.register();
    let mut client = Client::start(&registration);

    // Codex asks this first and expects to be told that it is unknown.
    let discover = client.request("discover", "server/discover", json!({}));
    assert_eq!(discover["error"]["code"], -32601);
    let initialize = client.request(0, "initialize", json!({ "protocolVersion": "2031-01-02" }));
    assert_eq!(initialize["result"]["protocolVersion"], "2031-01-02");
    assert_eq!(initialize["result"]["capabilities"], json!({ "tools": {} }));
    // Gets no answer, so the next message must be the answer to the ping.
    client.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    assert_eq!(client.request(1, "ping", json!({}))["result"], json!({}));

    let list = client.request(2, "tools/list", json!({}));
    assert_eq!(list["result"]["tools"][0]["name"], "finish");
    assert!(list["result"]["tools"][0]["inputSchema"]["properties"]["result"].is_object());

    let arguments = json!({ "result": "done", "summary": "It works.\nTwice." });
    let done = client.request(
        "three",
        "tools/call",
        json!({ "name": "finish", "arguments": arguments }),
    );
    assert_eq!(
        done["result"],
        json!({ "content": [{ "type": "text", "text": "answer to finish" }], "isError": false })
    );
    let refused = client.request(4, "tools/call", json!({ "name": "nothing" }));
    assert_eq!(refused["result"]["isError"], true);
    assert_eq!(
        *studio.calls.seen.lock().expect("lock"),
        [("finish".into(), arguments), ("nothing".into(), json!({}))]
    );

    client.send(json!("not a request"));
    assert_eq!(
        client.request(5, "tools/call", json!({}))["error"]["code"],
        -32602
    );
    client.input = None;
    assert!(client.exit().success());
}

#[test]
fn a_ping_is_answered_while_a_tool_runs() {
    let studio = Studio::new();
    let registration = studio.register();
    let (release, released) = futures::channel::oneshot::channel();
    *studio.calls.release.lock().expect("lock") = Some(released);
    let mut client = Client::start(&registration);

    client.send(
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "wait" } }),
    );
    assert_eq!(client.request(2, "ping", json!({}))["result"], json!({}));
    release.send(()).expect("the call is waiting");
    assert_eq!(client.receive()["id"], 1);
}

#[test]
fn the_socket_and_its_directory_are_private() {
    let studio = Studio::new();
    let mode = |path: &Path| {
        std::fs::metadata(path)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777
    };
    assert_eq!(mode(&studio.host.socket), 0o600);
    assert_eq!(mode(&studio.directory.path().join("run")), 0o700);
}

#[test]
fn a_registration_carries_the_markers_and_a_token_of_its_own() {
    let studio = Studio::new();
    let first = studio.register();
    let second = studio.register();
    let environment = &first.server.environment;
    assert_eq!(environment[INSTANCE_VARIABLE], studio.host.instance);
    assert_eq!(environment[RUN_VARIABLE], "7");
    assert_eq!(environment[TOKEN_VARIABLE].len(), 64);
    assert_ne!(
        environment[TOKEN_VARIABLE],
        second.server.environment[TOKEN_VARIABLE]
    );
}

fn greet(socket: &Path, greeting: &str) -> String {
    let mut stream = UnixStream::connect(socket).expect("connect");
    stream.set_read_timeout(Some(PATIENCE)).expect("timeout");
    writeln!(stream, "{greeting}").expect("greet");
    let mut answer = String::new();
    stream
        .read_to_string(&mut answer)
        .expect("an answer, then the end");
    answer
}

#[test]
fn a_wrong_token_or_greeting_is_refused() {
    let studio = Studio::new();
    let mut registration = studio.register();
    let token = registration.server.environment[TOKEN_VARIABLE].clone();
    let socket = &studio.host.socket;
    let mut wrong = token.clone();
    let last = wrong.pop().expect("a character");
    wrong.push(if last == '0' { '1' } else { '0' });

    for greeting in [
        json!({ "type": "hello", "token": wrong, "protocol": 1 }),
        json!({ "type": "hello", "token": "", "protocol": 1 }),
        json!({ "type": "hello", "token": token, "protocol": 2 }),
        json!({ "type": "list_tools", "id": 1 }),
    ] {
        let answer = greet(socket, &greeting.to_string());
        assert!(answer.starts_with("{\"type\":\"refused\""), "{answer}");
    }
    registration
        .server
        .environment
        .insert(TOKEN_VARIABLE.into(), wrong);
    assert_eq!(Client::start(&registration).exit().code(), Some(1));
    assert!(studio.calls.seen.lock().expect("lock").is_empty());
}

#[test]
fn a_token_stops_working_with_its_registration() {
    let studio = Studio::new();
    let registration = studio.register();
    let token = registration.server.environment[TOKEN_VARIABLE].clone();
    let mut client = Client::start(&registration);
    client.request(1, "tools/list", json!({}));

    drop(registration);

    assert_eq!(client.exit().code(), Some(1));
    let greeting = json!({ "type": "hello", "token": token, "protocol": 1 });
    let answer = greet(&studio.host.socket, &greeting.to_string());
    assert!(answer.contains("The token is not valid."), "{answer}");
}

#[test]
fn a_lost_socket_ends_the_relay() {
    let Studio {
        directory: _directory,
        host,
        calls,
    } = Studio::new();
    let registration = host.serve(None, Arc::new(Handler(calls))).expect("serve");
    let mut client = Client::start(&registration);
    client.request(1, "tools/list", json!({}));
    let socket = host.socket.clone();

    drop(host);

    assert_eq!(client.exit().code(), Some(1));
    assert!(!socket.exists());
    assert_eq!(Client::start(&registration).exit().code(), Some(1));
}

// ---------------------------------------------------------------------------------------------
// The reaper.
// ---------------------------------------------------------------------------------------------

/// `kill_left_behind` cleans up after every dead instance, including one that another test is
/// still watching, so these tests run one at a time.
static REAPING: Mutex<()> = Mutex::new(());

fn reaping() -> MutexGuard<'static, ()> {
    REAPING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn unique_instance() -> String {
    format!("test-{:016x}", rand::random::<u64>())
}

fn markers_of(instance: &str) -> PathBuf {
    paths::temp_dir()
        .parent()
        .expect("a cache directory")
        .join("moon-studio-marks")
        .join(instance)
}

fn alive(process: u32) -> bool {
    let pid = Pid::from_u32(process);
    let mut system = System::new();
    system.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
    system.process(pid).is_some_and(|process| {
        !matches!(
            process.status(),
            ProcessStatus::Zombie | ProcessStatus::Dead
        )
    })
}

#[track_caller]
fn assert_gone_within(processes: &[u32], limit: Duration) {
    let deadline = Instant::now() + limit;
    while processes.iter().any(|process| alive(*process)) {
        assert!(
            Instant::now() < deadline,
            "still alive: {:?}",
            processes
                .iter()
                .filter(|process| alive(**process))
                .collect::<Vec<_>>()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A process of its own group that waits for two minutes, with `depth - 1` descendants like it.
fn tree(depth: u32, list: &Path, environment: &[(&str, &str)]) -> Child {
    let mut command = Command::new(std::env::current_exe().expect("the test binary"));
    command
        .args([
            "helper_tree",
            "--exact",
            "--ignored",
            "--nocapture",
            "--quiet",
        ])
        .env(ARGUMENT, format!("{depth} {}", list.display()))
        .envs(environment.iter().copied())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .process_group(0);
    command.spawn().expect("start a process")
}

#[test]
#[ignore = "a process that the other tests start"]
fn helper_tree() {
    let Some(argument) = argument() else { return };
    let (depth, list) = argument.split_once(' ').expect("a depth and a file");
    let depth: u32 = depth.parse().expect("a number");
    let list = Path::new(list);
    let _child = (depth > 1).then(|| tree(depth - 1, list, &[]));
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(list)
        .expect("open the list");
    writeln!(file, "{}", std::process::id()).expect("list this process");
    std::thread::sleep(Duration::from_secs(120));
}

fn listed(list: &Path, count: usize) -> Vec<u32> {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let text = std::fs::read_to_string(list).unwrap_or_default();
        if text.ends_with('\n') && text.lines().count() == count {
            return text
                .lines()
                .map(|line| line.parse().expect("a process id"))
                .collect();
        }
        assert!(Instant::now() < deadline, "the tree did not start: {text}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Stands for Moon: starts the reaper, then a tree three deep, then waits to be killed.
#[test]
#[ignore = "a process that the other tests start"]
fn helper_moon() {
    let Some(argument) = argument() else { return };
    let mut parts = argument.splitn(3, ' ');
    let (instance, executable, list) = (
        parts.next().expect("an instance"),
        parts.next().expect("an executable"),
        parts.next().expect("a file"),
    );
    let _reaper = Reaper::start(Path::new(executable), instance).expect("start the reaper");
    tree(3, Path::new(list), &[(INSTANCE_VARIABLE, instance)])
        .wait()
        .expect("wait");
}

// Covers: E-07
#[test]
fn fr_ctrl_04_ac3_reaper_kills_the_tree_when_moon_is_killed() {
    let _reaping = reaping();
    let directory = tempfile::tempdir().expect("a temporary directory");
    let executable = stand_in(directory.path());
    let list = directory.path().join("processes");
    let instance = unique_instance();
    let mut moon = Command::new(std::env::current_exe().expect("the test binary"))
        .args([
            "helper_moon",
            "--exact",
            "--ignored",
            "--nocapture",
            "--quiet",
        ])
        .env(
            ARGUMENT,
            format!("{instance} {} {}", executable.display(), list.display()),
        )
        .stdout(Stdio::null())
        .spawn()
        .expect("start the stand-in for Moon");
    let processes = listed(&list, 3);
    assert!(processes.iter().all(|process| alive(*process)));

    moon.kill().expect("SIGKILL");
    moon.wait().expect("wait");

    assert_gone_within(&processes, Duration::from_secs(5));
    std::fs::remove_dir_all(markers_of(&instance)).expect("remove the markers");
}

/// A sleeper that is listed once it can be told apart, so its environment is in place.
fn marked_tree(depth: u32, directory: &Path, environment: &[(&str, &str)]) -> (Child, Vec<u32>) {
    let list = directory.join(unique_instance());
    let child = tree(depth, &list, environment);
    let processes = listed(&list, depth as usize);
    (child, processes)
}

fn reap(mut child: Child) {
    child.kill().expect("kill");
    child.wait().expect("wait");
}

#[test]
fn reaper_kills_one_run_and_nothing_unmarked() {
    let _reaping = reaping();
    let directory = tempfile::tempdir().expect("a temporary directory");
    let instance = unique_instance();
    let run = |number| {
        marked_tree(
            2,
            directory.path(),
            &[(INSTANCE_VARIABLE, &instance), (RUN_VARIABLE, number)],
        )
    };
    let (mut first, first_processes) = run("1");
    let (second, second_processes) = run("12");
    let (unmarked, unmarked_processes) = marked_tree(1, directory.path(), &[]);

    let killed = kill_marked(&instance, Some(AgentRunId(1))).expect("kill one run");

    assert_eq!(killed, 2);
    first.wait().expect("wait");
    assert_gone_within(&first_processes, Duration::from_secs(5));
    assert!(second_processes.iter().all(|process| alive(*process)));
    assert!(unmarked_processes.iter().all(|process| alive(*process)));

    assert_eq!(kill_marked(&instance, None).expect("kill the rest"), 2);
    assert_gone_within(&second_processes, Duration::from_secs(5));
    assert!(unmarked_processes.iter().all(|process| alive(*process)));
    reap(second);
    reap(unmarked);
}

/// A marked process with one child that was started with an empty environment. This binary is the
/// parent, because macOS hides the environment of a shell.
#[test]
#[ignore = "a process that the other tests start"]
fn helper_parent() {
    let Some(list) = argument() else { return };
    let mut child = Command::new("/bin/sleep")
        .arg("120")
        .env_clear()
        .spawn()
        .expect("start a sleeper");
    std::fs::write(list, format!("{}\n", child.id())).expect("list the child");
    child.wait().expect("wait");
}

#[test]
fn reaper_takes_descendants_that_dropped_the_marker() {
    let _reaping = reaping();
    let directory = tempfile::tempdir().expect("a temporary directory");
    let instance = unique_instance();
    let list = directory.path().join("child");
    let mut parent = Command::new(std::env::current_exe().expect("the test binary"))
        .args(["helper_parent", "--exact", "--ignored", "--quiet"])
        .env(ARGUMENT, &list)
        .env(INSTANCE_VARIABLE, &instance)
        .stdout(Stdio::null())
        .spawn()
        .expect("start a process");
    let child = listed(&list, 1);

    assert_eq!(kill_marked(&instance, None).expect("kill"), 2);

    parent.wait().expect("wait");
    assert_gone_within(&child, Duration::from_secs(5));
}

/// Marks an instance as a Moon that has since quit would have.
#[test]
#[ignore = "a process that the other tests start"]
fn helper_owner() {
    if let Some(instance) = argument() {
        sandbox_marker(&instance, AgentRunId(1)).expect("mark");
    }
}

#[test]
fn fr_ctrl_04_ac3_reaper_cleans_up_after_instances_that_are_gone() {
    let _reaping = reaping();
    let directory = tempfile::tempdir().expect("a temporary directory");
    let (gone, running, current) = (unique_instance(), unique_instance(), unique_instance());
    let status = Command::new(std::env::current_exe().expect("the test binary"))
        .args(["helper_owner", "--exact", "--ignored", "--quiet"])
        .env(ARGUMENT, &gone)
        .stdout(Stdio::null())
        .status()
        .expect("run the earlier Moon");
    assert!(status.success());
    sandbox_marker(&running, AgentRunId(1)).expect("mark a running instance");
    let (mut left, left_processes) =
        marked_tree(1, directory.path(), &[(INSTANCE_VARIABLE, &gone)]);
    let (other, other_processes) =
        marked_tree(1, directory.path(), &[(INSTANCE_VARIABLE, &running)]);

    let killed = kill_left_behind(&current).expect("clean up");

    assert!(killed >= 1);
    left.wait().expect("wait");
    assert_gone_within(&left_processes, Duration::from_secs(5));
    assert!(!markers_of(&gone).exists());
    assert!(markers_of(&running).exists());
    assert!(other_processes.iter().all(|process| alive(*process)));
    reap(other);
    std::fs::remove_dir_all(markers_of(&running)).expect("remove the markers");
}

#[test]
fn reaper_refuses_an_instance_that_is_not_a_name() {
    for instance in ["", "..", "a/b"] {
        assert!(sandbox_marker(instance, AgentRunId(1)).is_err());
        assert!(kill_marked(instance, None).is_err());
    }
}

/// Apple's programs show no environment, and an orphan has no parent to trace.
#[cfg(target_os = "macos")]
#[test]
fn reaper_finds_apple_orphans() {
    let _reaping = reaping();
    let instance = unique_instance();
    let run = AgentRunId(1);
    let denied = sandbox_marker(&instance, run).expect("mark");
    let profile = format!(
        "(version 1)(allow default)(deny file-read* (literal \"{}\"))",
        denied.display()
    );
    let orphan = |command: &mut Command| {
        let output = command
            .args(["/bin/sh", "-c", "/bin/sleep 120 >/dev/null 2>&1 & echo $!"])
            .env_clear()
            .process_group(0)
            .output()
            .expect("start a shell that leaves a sleeper behind");
        assert!(output.status.success());
        String::from_utf8(output.stdout)
            .expect("text")
            .trim()
            .parse::<u32>()
            .expect("a process id")
    };
    let confined = orphan(Command::new("/usr/bin/sandbox-exec").args(["-p", &profile]));
    let unmarked = orphan(&mut Command::new("/usr/bin/env"));
    assert!(alive(confined) && alive(unmarked));

    let killed = kill_marked(&instance, Some(run)).expect("kill");

    assert!(killed >= 1);
    assert_gone_within(&[confined], Duration::from_secs(5));
    assert!(alive(unmarked));
    // SAFETY: `kill` has no memory requirements.
    unsafe { libc::kill(unmarked as libc::pid_t, libc::SIGKILL) };
    std::fs::remove_dir_all(markers_of(&instance)).expect("remove the markers");
}
