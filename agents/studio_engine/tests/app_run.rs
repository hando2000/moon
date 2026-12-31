#![cfg(unix)]
#![allow(clippy::disallowed_methods, reason = "tests may block")]

//! The tests without `real_` in their name give the runner a stand-in for Playwright, `FAKE_*`
//! below: they are about what the runner and Moon do, need Node.js and nothing else, and run in
//! the same sandbox as the real thing.

use std::{
    collections::BTreeSet,
    io::{Read as _, Write as _},
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use agent_spi::{CancellationToken, SandboxCapabilities};
use futures::executor::block_on;
use studio_core::{
    model::ProjectCommand,
    recording::{MAX_BYTES, NotFilmed, PartName, RecordingFile, RunnerResult},
};
use studio_engine::{
    app_run::{AppRun, AppRunFailed, BrowserTools, run},
    commands::{Secrets, package_environment},
};

const FAKE_BROWSER: &str = r#"
const png = (text) => Buffer.concat([Buffer.from([0x89, 0x50, 0x4e, 0x47]), Buffer.from(text)]);
class Page {
  html = ""; address = "about:blank"; listeners = {}; cast = null;
  on(event, listener) { (this.listeners[event] ??= []).push(listener); }
  once(event, listener) { this.on(event, listener); }
  emit(event, value) { for (const listener of this.listeners[event] ?? []) listener(value); }
  setDefaultTimeout() {} async setViewportSize() {} async unrouteAll() {} async evaluate() {}
  url() { return this.address; }
  async goto(address) {
    this.address = address;
    this.html = address === "about:blank" ? "" : await (await fetch(address)).text();
    const error = this.html.match(/throws (.*)/)?.[1];
    if (error) this.emit("pageerror", new Error(error));
    this.emit("load");
    const size = this.html.includes("huge") ? 12 * 1024 * 1024 : 100;
    for (let count = 0; this.cast && count < 8; count++) {
      await new Promise((done) => setTimeout(done, 130));
      this.cast({ data: Buffer.concat([Buffer.from([0xff, 0xd8]), Buffer.alloc(size)]), timestamp: Date.now() });
    }
  }
  async screenshot() { return png(this.html); }
  screencast = { start: async ({ onFrame }) => { this.cast = onFrame; }, stop: async () => {}, showActions: async () => {} };
}
class Context {
  tabs = [];
  async newPage() { this.tabs.push(new Page()); return this.tabs.at(-1); }
  pages() { return this.tabs; } async clearCookies() {} async close() {}
  async newCDPSession() { return { send: async () => {}, detach: async () => {} }; }
}
export const chromium = { launch: async () => ({ newContext: async () => new Context(), close: async () => {} }) };
"#;
const FAKE_EXPECT: &str = r#"
const check = (holds, text) => { if (!holds) throw new Error(text); };
export const expect = Object.assign((actual) => ({
  toBe: (value) => check(actual === value, `${actual} is not ${value}`),
  toHaveText: async (text) => check(actual.html.includes(text), `${actual.html} has no ${text}`),
}), { configure: () => expect });
"#;

/// An app of one file: `serve(port, answer)` and what each test adds.
const APP: &str = r#"
import { createServer } from "node:http";
import { spawn } from "node:child_process";
import { existsSync, writeFileSync } from "node:fs";
const given = Number(process.env.PORT);
const serve = (port, text, heard) =>
  createServer((request, response) => response.end(typeof text === "string" ? text : text(request.url))).listen(port, "127.0.0.1", heard);
"#;

struct Fixture {
    _directory: tempfile::TempDir,
    root: PathBuf,
    browser: BrowserTools,
}

fn write(root: &Path, path: &str, contents: &str) {
    let path = root.join(path);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("directory");
    std::fs::write(path, contents).expect("file");
}

fn read(path: PathBuf) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

fn node() -> PathBuf {
    let output = Command::new("node")
        .args(["-p", "process.execPath"])
        .output()
        .expect("Node.js");
    PathBuf::from(String::from_utf8_lossy(&output.stdout).trim())
}

impl Fixture {
    /// `None` when someone chose to skip what needs a sandbox.
    fn new() -> Option<Self> {
        if std::env::var("MOON_SANDBOX_TESTS").is_ok_and(|value| value == "skip") {
            return None;
        }
        assert_ne!(
            agent_sandbox::capabilities(),
            SandboxCapabilities::Unavailable
        );
        // Not in `/tmp`, which the Linux sandbox replaces.
        let directory = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("directory");
        let root = directory.path().canonicalize().expect("root");
        for folder in ["worktree/.git", "scratch"] {
            std::fs::create_dir_all(root.join(folder)).expect("directory");
        }
        let playwright = "tools/node_modules/playwright";
        for (path, contents) in [
            ("tools/runner.mjs", include_str!("../assets/runner.mjs")),
            ("tools/browser", ""),
            (
                &format!("{playwright}/package.json"),
                r#"{"exports": {".": "./index.mjs", "./test": "./test.mjs"}}"#,
            ),
            (&format!("{playwright}/index.mjs"), FAKE_BROWSER),
            (&format!("{playwright}/test.mjs"), FAKE_EXPECT),
        ] {
            write(&root, path, contents);
        }
        let browser = BrowserTools {
            node: node(),
            runner: root.join("tools/runner.mjs"),
            browser: root.join("tools/browser"),
        };
        Some(Self {
            _directory: directory,
            root,
            browser,
        })
    }

    fn app(self, app: &str) -> Self {
        write(&self.root, "worktree/app.mjs", &format!("{APP}{app}"));
        self
    }

    /// `script` is the inside of the list of parts.
    fn request(&self, start: &str, script: &str) -> AppRun {
        write(
            &self.root,
            "scratch/check.mjs",
            &format!("export const parts = [\n{script}\n];\n"),
        );
        AppRun {
            worktree: self.root.join("worktree"),
            app_dir: PathBuf::new(),
            commit: "abc".to_owned(),
            start: ProjectCommand {
                command: start.to_owned(),
                fingerprint: String::new(),
            },
            script: self.root.join("scratch/check.mjs"),
            evidence: self.root.join("scratch/evidence/1"),
            app_data: self.root.join("app-data"),
            packages: self.root.join("packages"),
            caches: self.root.join("caches"),
            unreadable: Vec::new(),
            record_into: None,
            not_filmed: Vec::new(),
        }
    }

    fn run(&self, request: AppRun) -> Result<RunnerResult, AppRunFailed> {
        let stop = CancellationToken::new();
        block_on(run(request, &self.browser, &Secrets::default(), stop))
    }

    fn pictures(&self) -> BTreeSet<String> {
        let entries = std::fs::read_dir(self.root.join("scratch/evidence/1"));
        let entries = entries.into_iter().flatten().flatten();
        entries
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect()
    }
}

/// A part that opens the app and looks for `text`.
fn part(number: i64, text: &str) -> String {
    format!(
        r#"{{ name: {{ kind: "requirement", number: {number} }}, sentence: "It says {text}",
             async run({{ page, url, expect }}) {{ await page.goto(url); await expect(page).toHaveText("{text}"); }} }},"#
    )
}

const START: &str = "node app.mjs";
const START_WITH_PORT: &str = "node app.mjs {port}";

#[test]
fn e_15_an_app_that_does_not_start_says_what_it_printed() {
    let Some(fixture) = Fixture::new() else {
        return;
    };
    let request = fixture.request("echo no database; exit 1", &part(1, "x"));
    let failed = fixture.run(request).expect_err("no app");
    let AppRunFailed::AppDidNotStart { log_tail } = failed else {
        panic!("{failed:?}");
    };
    assert_eq!(log_tail, "no database");
}

#[test]
fn fr_rec_02_ac1_each_part_has_its_own_result_and_pictures() {
    let Some(fixture) = Fixture::new() else {
        return;
    };
    let fixture = fixture.app(r#"serve(given, "hello\nthrows TypeError: total is undefined");"#);
    let script = [
        part(14, "hello"),
        part(14, "goodbye"),
        part(14, "hello"),
        part(2, "hello"),
    ]
    .concat();
    let result = fixture
        .run(fixture.request(START, &script))
        .expect("result");
    let ok: Vec<bool> = result.parts.iter().map(|part| part.ok).collect();
    assert_eq!(ok, [true, false, true, true]);
    let error = result.parts[1].error.as_deref().unwrap_or_default();
    assert!(error.contains("has no goodbye"), "{error}");
    assert_eq!(result.page_errors[0], "TypeError: total is undefined");
    // The part that failed has no picture from an `expect`, and no part writes over another's.
    let expected = [
        "R14-1.png",
        "R14.png",
        "R14.2.png",
        "R14.3-1.png",
        "R14.3.png",
        "R2-1.png",
        "R2.png",
    ];
    assert_eq!(fixture.pictures(), expected.map(str::to_owned).into());
    assert_eq!(result.screenshots.len(), expected.len());
    assert!(
        result
            .screenshots
            .iter()
            .all(|path| Path::new(path).is_file())
    );
}

#[test]
fn fr_rec_02_a_recording_needs_a_name_for_every_part() {
    let Some(fixture) = Fixture::new() else {
        return;
    };
    let fixture = fixture.app(r#"writeFileSync("started", ""); serve(given, "hello");"#);
    let mut request = fixture.request(START, &[part(14, "hello"), part(14, "hello")].concat());
    request.record_into = Some(fixture.root.join("recording"));
    let failed = fixture.run(request).expect_err("two parts with one name");
    let AppRunFailed::ScriptBroken { message } = failed else {
        panic!("{failed:?}");
    };
    assert_eq!(
        message,
        "When recording, every part needs its own name. More than one part is R14."
    );
    assert!(!fixture.root.join("worktree/started").exists());
}

#[test]
fn script_words_are_refused_outside_of_texts_and_comments() {
    let Some(fixture) = Fixture::new() else {
        return;
    };
    let fixture = fixture.app(r#"serve(given, "fetch the request");"#);
    let body = |lines: &str| {
        format!(
            "{{ name: {{ kind: \"new\" }}, sentence: \"s\", async run({{ page, url, expect }}) {{\n{lines}\n}} }}"
        )
    };
    for (lines, line, uses) in [
        ("await page.request.get(url);", 3, "uses `request`"),
        ("// fetch\n/* eval\n*/ await fetch(url);", 5, "uses `fetch`"),
        ("`${url}\n${ page.context() }`;", 4, "uses `context`"),
        (
            "const a = 1 / 2; process.exit(0); 3 / 4;",
            3,
            "uses `process`",
        ),
        (
            "page[\"goto\"](url);",
            3,
            "reads a property by its quoted name",
        ),
        (
            "page[`goto`](url);",
            3,
            "reads a property by its quoted name",
        ),
        ("\\u0066etch(url);", 3, "uses `\\`"),
    ] {
        let failed = fixture.run(fixture.request(START, &body(lines)));
        let Err(AppRunFailed::ScriptBroken { message }) = failed else {
            panic!("{lines}: {failed:?}");
        };
        assert_eq!(
            message,
            format!(
                "The script was not run. Line {line} {uses}. A script may only use page, url and expect."
            ),
            "{lines}"
        );
    }
    let allowed = r#"
        // fetch, request and eval are only words here
        const words = ["fetch", 'request', `eval ${"process"}`]; /* import */
        const pattern = /["'`] fetch/; const [first] = words; const half = words.length / 2 / 1;
        await page.goto(url);
        await expect(page).toHaveText(`${first} the ${words[1]}`);"#;
    let result = fixture.run(fixture.request(START, &body(allowed)));
    let result = result.expect("a script that only names them");
    assert!(result.parts[0].ok, "{result:?}");
}

#[test]
fn a_broken_script_is_told_apart_from_a_broken_app() {
    let Some(fixture) = Fixture::new() else {
        return;
    };
    let fixture = fixture.app(r#"serve(given, "hello");"#);
    let message = |script: &str| {
        let request = fixture.request(START, "");
        write(&fixture.root, "scratch/check.mjs", script);
        match fixture.run(request) {
            Err(AppRunFailed::ScriptBroken { message }) => message,
            other => panic!("{script}: {other:?}"),
        }
    };
    let syntax = message("export const parts = [\n  {{\n];");
    assert!(
        syntax.starts_with("The script does not load, line 2"),
        "{syntax}"
    );
    let nothing = message("export const other = [];");
    assert!(nothing.contains("must export `parts`"), "{nothing}");
    let name = message(
        "export const parts = [{ name: { kind: 'requirement' }, sentence: '', run() {} }];",
    );
    assert!(name.contains("whole number"), "{name}");

    // Here some parts ran, so the agent gets those as well.
    let quiet = r#"{ name: { kind: "after" }, sentence: "s", async run() {} },"#;
    let result = fixture.run(fixture.request(START, &format!("{}{quiet}", part(1, "hello"))));
    let result = result.expect("result");
    assert!(result.parts[0].ok && !result.parts[1].ok);
    let error = result.script_error.expect("what is wrong");
    assert!(error.contains("Part after has no `expect`"), "{error}");
}

#[test]
fn an_expect_that_nobody_waited_for_still_fails_its_part() {
    let Some(fixture) = Fixture::new() else {
        return;
    };
    let fixture = fixture.app(r#"serve(given, "hello");"#);
    let script = r#"{ name: { kind: "new" }, sentence: "s", async run({ page, url, expect }) {
        await page.goto(url); expect(page).toHaveText("goodbye"); } },"#;
    let result = fixture.run(fixture.request(START, script)).expect("result");
    let error = result.parts[0].error.as_deref().unwrap_or_default();
    assert!(error.contains("has no goodbye"), "{result:?}");
}

/// Answers like an app, and counts who asked.
fn stranger() -> (u16, Arc<AtomicUsize>) {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("listen");
    let port = listener.local_addr().expect("address").port();
    let visits = Arc::new(AtomicUsize::new(0));
    let count = visits.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            count.fetch_add(1, Ordering::SeqCst);
            let mut request = [0; 1024];
            if stream.read(&mut request).is_ok() {
                let answer =
                    b"HTTP/1.1 200 OK\r\ncontent-length: 5\r\nconnection: close\r\n\r\nhello";
                stream.write_all(answer).ok();
            }
        }
    });
    (port, visits)
}

/// Wants the port in its first argument, whatever it is given, and notes when it was in use.
const WANTS_A_PORT: &str = r#"
const [wanted, name] = process.argv.slice(2);
const times = [Date.now()];
const note = () => writeFileSync("times", String([times[0], Date.now()]));
serve(Number(wanted), () => (note(), "app of " + name), () => console.log(`Local: http://localhost:${wanted}/`));"#;

#[test]
fn fr_setup_03_ac3_a_port_that_another_program_has_is_never_visited() {
    let Some(fixture) = Fixture::new() else {
        return;
    };
    let fixture = fixture.app(WANTS_A_PORT);
    let (port, visits) = stranger();
    let request = fixture.request(&format!("node app.mjs {port} mine"), &part(1, "hello"));
    let failed = fixture.run(request).expect_err("the port is taken");
    let AppRunFailed::PortTaken { port: named } = failed else {
        panic!("{failed:?}");
    };
    assert_eq!(named, port);
    assert_eq!(visits.load(Ordering::SeqCst), 0);
}

#[test]
fn fr_setup_03_ac3_two_apps_that_want_one_port_each_see_only_themselves() {
    if Fixture::new().is_none() {
        return;
    }
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("listen");
    let port = listener.local_addr().expect("address").port();
    drop(listener);
    let threads = ["one", "two"].map(|name| {
        std::thread::spawn(move || {
            let fixture = Fixture::new().expect("fixture").app(WANTS_A_PORT);
            let own = format!("app of {name}");
            let request = fixture.request(&format!("node app.mjs {port} {name}"), &part(1, &own));
            let result = fixture.run(request).expect("result");
            assert!(result.parts[0].ok, "{result:?}");
            let times = read(fixture.root.join("worktree/times"));
            let times: Vec<u64> = times
                .split(',')
                .filter_map(|time| time.parse().ok())
                .collect();
            (times[0], times[1])
        })
    });
    let mut times = threads.map(|thread| thread.join().expect("an app that saw itself"));
    times.sort();
    assert!(times[0].1 < times[1].0, "both ran at once: {times:?}");
}

/// Between the listing and the start, another program can take the port. The app then finds out,
/// and this runner is told nothing. Not confined, so that both are on one network everywhere.
#[test]
fn an_app_that_lost_its_port_is_not_mistaken_for_the_winner() {
    let Some(fixture) = Fixture::new() else {
        return;
    };
    let (port, visits) = stranger();
    let app = format!(
        "console.log('http://localhost:{port}/'); setTimeout(() => serve({port}, 'mine'), 600);"
    );
    let fixture = fixture.app(&app);
    fixture.request(START, &part(1, "hello"));
    let input = serde_json::json!({
        "start": START, "directory": fixture.root.join("worktree"), "port": 1, "takenPorts": [],
        "script": fixture.root.join("scratch/check.mjs"), "evidence": fixture.root.join("evidence"),
        "recordInto": null, "notFilmed": [], "browser": "", "commit": "", "startLimitMs": 20000,
        "partLimitMs": 1000,
    });
    write(&fixture.root, "input.json", &input.to_string());
    let output = Command::new(&fixture.browser.node)
        .arg(&fixture.browser.runner)
        .arg(fixture.root.join("input.json"))
        .output()
        .expect("runner");
    let text = String::from_utf8_lossy(&output.stdout);
    let line = text
        .lines()
        .find_map(|line| line.strip_prefix("MOON_RESULT "));
    let result: RunnerResult = serde_json::from_str(line.expect("a result")).expect("result");
    assert_eq!(result.port_taken, Some(port), "{result:?}");
    assert!(result.parts.is_empty());
    // The control: the runner did ask there, and did get an answer.
    assert!(visits.load(Ordering::SeqCst) > 0);
}

#[test]
fn a_command_that_takes_a_port_is_held_to_it() {
    let Some(fixture) = Fixture::new() else {
        return;
    };
    let fixture = fixture.app(
        r#"const port = Number(process.argv[2]);
        if (port !== given) throw new Error("two ports");
        serve(existsSync("elsewhere") ? 0 : port, "hello", function () { console.log(`http://127.0.0.1:${this.address().port}`); })
          .on("error", (error) => { console.log(`refused: ${error.code}`); setTimeout(() => {}, 1e6); });
        if (existsSync("elsewhere")) setTimeout(() => process.exit(), 3000);"#,
    );
    let result = fixture.run(fixture.request(START_WITH_PORT, &part(1, "hello")));
    assert!(result.expect("result").parts[0].ok);
    write(&fixture.root, "worktree/elsewhere", "");
    let failed = fixture.run(fixture.request(START_WITH_PORT, &part(1, "hello")));
    let Err(AppRunFailed::AppDidNotStart { log_tail }) = failed else {
        panic!("{failed:?}");
    };
    // macOS already refuses the other port to the app. Linux gives it a network of its own.
    let expected = if cfg!(target_os = "macos") {
        "refused: EPERM"
    } else {
        "The app was told to use port"
    };
    assert!(log_tail.contains(expected), "{log_tail}");
}

#[test]
fn fr_rec_05_the_app_has_its_own_data_and_none_of_moons_environment() {
    let Some(fixture) = Fixture::new() else {
        return;
    };
    let fixture = fixture.app(
        r#"writeFileSync("environment", JSON.stringify(process.env));
        writeFileSync(process.env.MOON_STUDIO_DATA_DIR + "/data", "");
        try { writeFileSync("../packages/planted", ""); } catch {}
        try { writeFileSync("../outside", ""); } catch {}
        serve(given, "hello");"#,
    );
    fixture
        .run(fixture.request(START, &part(1, "hello")))
        .expect("result");
    for (path, there) in [
        ("app-data/data", true),
        ("packages/planted", false),
        ("outside", false),
    ] {
        assert_eq!(fixture.root.join(path).exists(), there, "{path}");
    }
    let environment = read(fixture.root.join("worktree/environment"));
    let environment: std::collections::BTreeMap<String, String> =
        serde_json::from_str(&environment).expect("environment");
    assert!(environment.contains_key("PORT"));
    let packages = package_environment(Path::new("/"), Path::new("/"));
    // The ones that `agent_sandbox` passes on or sets, and what a shell adds.
    let known = "PATH HOME USER LOGNAME SHELL LANG LANGUAGE TERM COLORTERM NO_COLOR TZ CARGO_HOME \
        CARGO_INCREMENTAL CARGO_BUILD_JOBS RUSTUP_HOME RUSTUP_TOOLCHAIN RUST_BACKTRACE CC CXX AR \
        CFLAGS CXXFLAGS SDKROOT DEVELOPER_DIR MACOSX_DEPLOYMENT_TARGET LD_LIBRARY_PATH \
        LIBCLANG_PATH PKG_CONFIG_PATH TMPDIR TMP TEMP GIT_OPTIONAL_LOCKS GIT_TERMINAL_PROMPT \
        CARGO_NET_OFFLINE PORT MOON_STUDIO_DATA_DIR PWD OLDPWD SHLVL _ __CF_USER_TEXT_ENCODING";
    let known: BTreeSet<&str> = known.split_whitespace().collect();
    let extra: Vec<&String> = environment
        .keys()
        .filter(|name| !known.contains(name.as_str()) && !packages.contains_key(*name))
        .filter(|name| !name.starts_with("LC_"))
        .collect();
    assert!(extra.is_empty(), "{extra:?}");
    assert!(std::env::var_os("CARGO_PKG_NAME").is_some(), "the control");
}

#[test]
fn sbr_23_secrets_of_the_worktree_stay_out_of_results_and_recordings() {
    let Some(fixture) = Fixture::new() else {
        return;
    };
    let app =
        r#"console.log("log s3cr3t-value"); serve(given, "hello\nthrows page s3cr3t-value");"#;
    write(&fixture.root, "worktree/.env", "TOKEN=s3cr3t-value\n");
    write(
        &fixture.root,
        "worktree/apps/web/app.mjs",
        &format!("{APP}{app}"),
    );
    // An agent can make the app's folder look like a repository of its own.
    std::fs::create_dir(fixture.root.join("worktree/apps/web/.git")).expect("directory");
    let failing = r#"{ name: { kind: "new" }, sentence: "s", async run({ expect }) {
        expect("s3cr3t-value given-value").toBe(1); } },"#;
    let mut request = fixture.request(START, &format!("{}{failing}", part(1, "hello")));
    request.app_dir = "apps/web".into();
    let given = Secrets(vec!["given-value".to_owned()]);
    let stop = CancellationToken::new();
    let result = block_on(run(request, &fixture.browser, &given, stop)).expect("result");
    let text = serde_json::to_string(&result).expect("json");
    assert_eq!(text.matches("[secret]").count(), 4, "{text}");
    assert!(
        !text.contains("s3cr3t-value") && !text.contains("given-value"),
        "{text}"
    );

    let said = part(1, "hello").replace("It says hello", "It says s3cr3t-value");
    let mut request = fixture.request(START, &said);
    request.app_dir = "apps/web".into();
    request.record_into = Some(fixture.root.join("recording"));
    fixture.run(request).expect("result");
    let description = read(fixture.root.join("recording/recording.json"));
    assert!(description.contains("It says [secret]"), "{description}");
}

#[test]
fn real_paths_a_link_in_place_of_a_folder_is_refused() {
    let Some(fixture) = Fixture::new() else {
        return;
    };
    let root = &fixture.root;
    let start = "echo changed > notes; node app.mjs";
    write(root, "person/notes", "mine");
    write(
        root,
        "person/app.mjs",
        &format!("{APP}serve(given, 'hello');"),
    );
    std::fs::create_dir(root.join("worktree/apps")).expect("directory");
    symlink(root.join("person"), root.join("worktree/apps/web")).expect("link");
    for app_dir in ["apps/web", "../person", "/etc"] {
        let mut request = fixture.request(start, &part(1, "hello"));
        request.app_dir = app_dir.into();
        let failed = fixture
            .run(request)
            .expect_err("a folder that is somewhere else");
        assert!(matches!(failed, AppRunFailed::Other(_)), "{failed:?}");
    }
    let before = std::fs::read_dir(root.join("person"))
        .expect("folder")
        .count();

    // The agent owns the scratch folder, so it can do the same there.
    write(
        root,
        "worktree/app.mjs",
        &format!("{APP}serve(given, 'hello');"),
    );
    symlink(root.join("person"), root.join("scratch/evidence")).expect("link");
    let request = fixture.request(START, &part(1, "hello"));
    assert!(matches!(fixture.run(request), Err(AppRunFailed::Other(_))));
    let mut request = fixture.request(START, &part(1, "hello"));
    symlink(root.join("person/notes"), root.join("scratch/link.mjs")).expect("link");
    request.script = root.join("scratch/link.mjs");
    assert!(matches!(fixture.run(request), Err(AppRunFailed::Other(_))));

    assert_eq!(read(root.join("person/notes")), "mine");
    let after = std::fs::read_dir(root.join("person"))
        .expect("folder")
        .count();
    assert_eq!(after, before);
}

#[test]
fn nothing_that_the_app_started_is_left() {
    let Some(fixture) = Fixture::new() else {
        return;
    };
    let mark = format!("60{}", std::process::id());
    let fixture = fixture.app(&format!(
        "spawn('sleep', ['{mark}'], {{ detached: true, stdio: 'ignore' }}).unref();
         writeFileSync('started', ''); serve(given, 'hello');"
    ));
    let running = || {
        let output = Command::new("ps")
            .args(["-axo", "args"])
            .output()
            .expect("ps");
        String::from_utf8_lossy(&output.stdout).contains(&format!("sleep {mark}"))
    };
    fixture
        .run(fixture.request(START, &part(1, "hello")))
        .expect("result");
    assert!(!running());

    // The same when someone stops it halfway, and the next app does not wait for this one.
    std::fs::remove_file(fixture.root.join("worktree/started")).expect("the app ran");
    let waits =
        r#"{ name: { kind: "new" }, sentence: "s", async run() { await new Promise(() => {}); } }"#;
    let request = fixture.request(START, waits);
    let stop = CancellationToken::new();
    let (browser, stopped) = (fixture.browser.clone(), stop.clone());
    let thread =
        std::thread::spawn(move || block_on(run(request, &browser, &Secrets::default(), stopped)));
    let begun = Instant::now();
    while !(fixture.root.join("worktree/started").exists() && running()) {
        assert!(
            begun.elapsed() < Duration::from_secs(60),
            "the app did not start"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    stop.cancel();
    assert!(matches!(
        thread.join().expect("thread"),
        Err(AppRunFailed::Other(_))
    ));
    assert!(!running());
}

#[test]
fn fr_rec_02_ac4_a_recording_says_where_each_part_begins() {
    let Some(fixture) = Fixture::new() else {
        return;
    };
    let fixture = fixture.app(r#"serve(given, "hello");"#);
    let mut request = fixture.request(
        START_WITH_PORT,
        &[part(1, "hello"), part(2, "hello")].concat(),
    );
    request.record_into = Some(fixture.root.join("recordings/7"));
    request.not_filmed = vec![NotFilmed {
        number: 3,
        because: "It has no screen.".to_owned(),
    }];
    let not_filmed = request.not_filmed.clone();
    let result = fixture.run(request).expect("result");
    assert_eq!(result.recording_dropped, None);
    let folder = PathBuf::from(result.recording.expect("a recording"));
    assert_eq!(folder, fixture.root.join("recordings/7"));
    let file: RecordingFile =
        serde_json::from_str(&read(folder.join("recording.json"))).expect("recording.json");
    assert_eq!((file.commit.as_str(), file.not_filmed), ("abc", not_filmed));
    assert_eq!(file.parts[1].name, PartName::Requirement { number: 2 });
    assert_eq!(file.parts[0].start_ms, 0);
    // Each part stands still for a second after its `expect`.
    assert!(file.parts[1].start_ms > 1000 && file.parts[1].start_ms < file.duration_ms);
    let size = std::fs::metadata(folder.join("frames.bin"))
        .expect("frames")
        .len();
    let last = file.frames.last().expect("a frame");
    assert_eq!(last.offset + u64::from(last.length), size);
    assert!(
        file.frames
            .windows(2)
            .all(|pair| pair[1].at_ms - pair[0].at_ms >= 66)
    );
}

#[test]
fn e_14_a_recording_that_cannot_be_kept_leaves_the_pictures_and_a_reason() {
    let Some(fixture) = Fixture::new() else {
        return;
    };
    let fixture =
        fixture.app(r#"serve(given, (path) => path === "/huge" ? "hello huge" : "hello");"#);
    let huge = part(2, "hello").replace("goto(url)", "goto(url + \"/huge\")");
    for (script, reason) in [
        (
            [part(1, "goodbye"), part(2, "hello")].concat(),
            "a part failed",
        ),
        // `SNFR-06`.
        (
            [part(1, "hello"), huge].concat(),
            "it would be larger than 50 MB",
        ),
    ] {
        let mut request = fixture.request(START, &script);
        request.record_into = Some(fixture.root.join("recording"));
        let result = fixture.run(request).expect("result");
        assert_eq!(result.recording_dropped.as_deref(), Some(reason));
        assert_eq!(result.recording, None);
        assert_eq!(result.parts.len(), 2);
        assert!(result.parts[1].ok, "{result:?}");
        assert!(!fixture.root.join("recording").exists());
        assert!(fixture.pictures().contains("R2.png"));
    }
}

#[test]
fn e_14_without_a_browser_there_is_a_sentence() {
    let Some(mut fixture) = Fixture::new() else {
        return;
    };
    fixture.browser.browser = fixture.root.join("missing");
    let failed = fixture.run(fixture.request(START, &part(1, "hello")));
    let Err(AppRunFailed::NoBrowser { sentence }) = failed else {
        panic!("{failed:?}");
    };
    assert!(sentence.contains("not installed"), "{sentence}");
}

// --- with Playwright and a browser

/// Kept between runs, because it is 100 MB. The first test to ask downloads it.
fn real_browser() -> BrowserTools {
    let directory = std::env::var_os("MOON_BROWSER_TOOLS").map_or_else(
        || Path::new(env!("CARGO_TARGET_TMPDIR")).join("browser-tools"),
        PathBuf::from,
    );
    block_on(BrowserTools::install(&directory)).expect("browser")
}

const REAL_PARTS: [(&str, &str, &str); 5] = [
    (
        "react",
        "npm run dev -- --port {port}",
        r#"await page.goto(url);
           await page.getByLabel("Title").fill("Dune"); await page.getByLabel("Author").fill("Frank Herbert");
           await page.getByRole("button", { name: "Add book" }).click();
           await expect(page.getByTestId("summary")).toHaveText("0 of 1 finished");
           await page.getByRole("checkbox").check();
           await expect(page.getByTestId("summary")).toHaveText("1 of 1 finished");"#,
    ),
    (
        "next",
        "npm run dev -- --port {port}",
        r#"await page.goto(url, { waitUntil: "networkidle" });
           await page.getByLabel("Name").fill("Lunch"); await page.getByLabel("Amount").fill("12.5");
           await page.getByLabel("Category").selectOption("Food");
           await page.getByRole("button", { name: "Add expense" }).click();
           await expect(page.getByTestId("total")).toHaveText("Total: $12.50");"#,
    ),
    (
        "html",
        "npm run dev",
        r#"await page.goto(url);
           await page.getByLabel("Project").fill("Site"); await page.getByLabel("Minutes").fill("90");
           await page.getByRole("button", { name: "Log time" }).click();
           await expect(page.getByText(/^Total:/)).toHaveText("Total: 1 h 30 min");
           await page.getByRole("button", { name: "Delete" }).click();
           await expect(page.getByText("No time logged yet.")).toBeVisible();"#,
    ),
    (
        "vue",
        "npm run dev -- --port {port}",
        r#"await page.goto(url);
           await page.getByLabel("Habit").fill("Walk"); await page.getByRole("button", { name: "Add habit" }).click();
           await page.getByRole("checkbox").check();
           await expect(page.getByRole("listitem")).toContainText("Streak: 1");"#,
    ),
    (
        "express",
        "npm run dev",
        r#"await page.goto(url);
           await page.getByLabel("Name").fill("Ada"); await page.getByLabel("Email").fill("ada@example.com");
           await page.getByRole("button", { name: "Save contact" }).click();
           await expect(page.getByRole("listitem")).toHaveText([/Ada\s*ada@example\.com/]);
           await page.getByRole("button", { name: "Delete" }).click();
           await expect(page.getByText("No contacts yet.")).toBeVisible();"#,
    ),
];

/// Installs one of the sample apps in a worktree.
fn sample_app(browser: &BrowserTools, app: &str) -> Fixture {
    let mut fixture = Fixture::new().expect("this test needs the sandbox");
    fixture.browser = browser.clone();
    let from = format!("../agent_eval/studio/apps/{app}/.");
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join(from);
    let worktree = fixture.root.join("worktree");
    let copied = Command::new("cp")
        .arg("-R")
        .args([&from, &worktree])
        .status();
    assert!(copied.expect("cp").success());
    let install = ["install", "--no-package-lock", "--no-audit", "--no-fund"];
    let installed = Command::new("npm")
        .args(install)
        .current_dir(&worktree)
        .output();
    let installed = installed.expect("npm");
    assert!(installed.status.success(), "{installed:?}");
    fixture
}

/// `MOON_RECORDINGS` keeps what was recorded, for someone to look at.
#[test]
#[ignore = "downloads a browser and the libraries of five apps"]
fn real_five_sample_apps_are_recorded() {
    let browser = real_browser();
    let mut failed = Vec::new();
    for (app, start, body) in REAL_PARTS {
        let fixture = sample_app(&browser, app);
        let part = |number: i64| {
            format!(
                r#"{{ name: {{ kind: "requirement", number: {number} }}, sentence: "{app} works",
                async run({{ page, url, expect }}) {{ {body} }} }},"#
            )
        };
        let mut request = fixture.request(start, &[part(1), part(2)].concat());
        let folder =
            std::env::var_os("MOON_RECORDINGS").map_or(fixture.root.join("recording"), |to| {
                let to = PathBuf::from(to).canonicalize().expect("MOON_RECORDINGS");
                to.join(app)
            });
        request.record_into = Some(folder.clone());
        let result = fixture.run(request);
        let kept = result
            .as_ref()
            .is_ok_and(|result| result.recording.is_some());
        let size = |name: &str| std::fs::metadata(folder.join(name)).map_or(0, |file| file.len());
        let [frames, video] = ["frames.bin", "demo.webm"].map(size);
        println!("{app}: frames.bin {frames} bytes, demo.webm {video} bytes");
        if !kept || frames == 0 || frames + video > MAX_BYTES {
            failed.push(format!("{app}: {result:#?}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

#[test]
#[ignore = "downloads a browser"]
fn real_a_script_reaches_the_app_and_nothing_outside() {
    let mut fixture = Fixture::new().expect("this test needs the sandbox");
    fixture.browser = real_browser();
    let fixture = fixture.app(r#"serve(given, "<h1>hello</h1>");"#);
    // Spelled so that the runner's list of words does not see it: what is measured is the sandbox.
    let script = r#"{ name: { kind: "new" }, sentence: "s", async run({ page, url, expect }) {
        await page.goto(url);
        const { ["requ" + "est"]: outside } = page;
        await expect(await outside.get(url)).toBeOK();
        const answers = [];
        for (const address of ["https://example.com/", "http://1.1.1.1/"]) {
          answers.push(await outside.get(address, { timeout: 5000 }).then(() => "answer", () => "nothing"));
          answers.push(await page.goto(address, { timeout: 5000 }).then(() => "answer", () => "nothing"));
        }
        await expect(answers.join(" ")).toBe("nothing nothing nothing nothing"); } }"#;
    let result = fixture.run(fixture.request(START, script)).expect("result");
    assert!(result.parts[0].ok, "{result:#?}");
}
