// Opens a project's app, runs an agent's script against it in a browser, takes pictures and, when
// asked, a recording. Run as `node runner.mjs <input.json>`; the last line it prints is
// `MOON_RESULT <json>`. `app_run.rs` starts it, `studio_core::recording` has the types and limits.
//
// It shares one sandbox with the app, the script and the browser, and nothing here keeps any of
// them from doing harm. What it promises is to be right about what it saw.
import { spawn, spawnSync } from "node:child_process";
import { closeSync, mkdirSync, openSync, readFileSync, rmSync, statSync, writeFileSync, writeSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { chromium } from "playwright";
import { expect as playwrightExpect } from "playwright/test";

const VIEWPORT = { width: 1280, height: 800 };
const JPEG_QUALITY = 60;
const MAX_FPS = 15;
const SLOW_FPS = 8;
const SLOW_AFTER_BYTES = 30 * 1024 * 1024;
const MAX_BYTES = 50 * 1024 * 1024;
const MAX_DURATION_MS = 3 * 60 * 1000;
const PAUSE_BETWEEN_PARTS_MS = 600;
// Long enough to see a state that the script is about to change.
const PAUSE_AFTER_EXPECT_MS = 1000;
const PICTURES_PER_PART = 10;
const MAX_PARTS = 100;
const LOG_TAIL_LINES = 40;
const LOG_CHARACTERS = 64 * 1024;
// How long an app that found its port in use has to settle for another one.
const SETTLE_MS = 5000;
const NO_BROWSER = 3;

const sleep = (ms) => new Promise((done) => setTimeout(done, ms));
const log = (text) => process.stdout.write(`runner: ${text}\n`);
const plain = (text) => String(text).replace(/\u001b\[[0-9;?]*[A-Za-z]/g, "");
const short = (text, length) => (text.length > length ? `${text.slice(0, length)}…` : text);

const input = JSON.parse(readFileSync(process.argv[2], "utf8"));
const pageErrors = [];
const screenshots = [];

// --- the script

// Says early what the sandbox would refuse later and less clearly. Not a barrier: JavaScript has
// many ways to spell the same call.
const FORBIDDEN = new Set(
  `import require process globalThis global eval Function constructor prototype __proto__ child_process
  fetch WebSocket XMLHttpRequest EventSource sendBeacon request newContext context browser newCDPSession
  exposeFunction exposeBinding setInputFiles addScriptTag storageState route routeFromHAR screenshot pdf
  Reflect Proxy`.split(/\s+/),
);
const BEFORE_A_PATTERN = new Set("return typeof case in of delete void throw new else do await yield".split(" "));

// The words, signs and texts of a script, without what is inside the texts and comments. What
// stands in `${…}` is code again.
function* tokens(source) {
  let at = 0;
  let line = 1;
  let previous = null;
  // For each `${` that is open: how many braces are open inside it.
  const templates = [];
  const token = (kind, text) => (previous = { kind, text, line });
  const skip = (pattern) => {
    pattern.lastIndex = at;
    const found = pattern.exec(source)?.[0] ?? null;
    if (found !== null) {
      at += found.length;
      line += found.split("\n").length - 1;
    }
    return found;
  };
  const template = () => {
    if (skip(/(?:[^`\\$]|\\[\s\S]|\$(?!\{))*\$\{/y) !== null) templates.push(0);
    else skip(/(?:[^`\\]|\\[\s\S])*`?/y);
  };
  while (at < source.length) {
    if (skip(/\s+|\/\/[^\n]*|\/\*[\s\S]*?\*\//y) !== null) continue;
    const start = line;
    const word = skip(/[\p{ID_Start}$_][\p{ID_Continue}$]*|\d[\w.]*/uy);
    if (word !== null) {
      yield token("word", word);
      continue;
    }
    const sign = source[at];
    if (skip(/"(?:[^"\\\n]|\\[\s\S])*"?|'(?:[^'\\\n]|\\[\s\S])*'?/y) !== null) {
      yield { ...token("text", ""), line: start };
      continue;
    }
    const divides =
      previous?.kind === "text" ||
      (previous?.kind === "word" && !BEFORE_A_PATTERN.has(previous.text)) ||
      [")", "]", "}"].includes(previous?.text);
    if (sign === "/" && !divides && skip(/\/(?:[^\\/[\n]|\\.|\[(?:[^\]\\\n]|\\.)*\])+\/[a-z]*/y) !== null) {
      yield token("text", "");
      continue;
    }
    at += 1;
    if (sign === "`") {
      yield token("text", "");
      template();
      continue;
    }
    if (sign === "{" && templates.length > 0) templates[templates.length - 1] += 1;
    if (sign === "}" && templates.length > 0) {
      if (templates.at(-1) === 0) {
        templates.pop();
        previous = { kind: "text", text: "", line };
        template();
        continue;
      }
      templates[templates.length - 1] -= 1;
    }
    yield token("sign", sign);
  }
}

function objection(source) {
  const all = [...tokens(source)];
  for (const [index, { kind, text, line }] of all.entries()) {
    if ((kind === "word" && FORBIDDEN.has(text)) || text === "\\") {
      return `The script was not run. Line ${line} uses \`${text}\`. A script may only use page, url and expect.`;
    }
    const before = all[index - 1];
    const reads =
      before && ((before.kind === "word" && !BEFORE_A_PATTERN.has(before.text)) || before.kind === "text" || ")]".includes(before.text));
    if (text === "[" && reads && all[index + 1]?.kind === "text") {
      return `The script was not run. Line ${line} reads a property by its quoted name. A script may only use page, url and expect.`;
    }
  }
  return null;
}

const label = (name) => (name.kind === "requirement" ? `R${name.number}` : name.kind);

function checkedPart(part, index) {
  const which = `Part ${index + 1} of the script`;
  const kind = part?.name?.kind;
  const number = part?.name?.number;
  if (!["requirement", "new", "before", "after"].includes(kind)) {
    throw new Error(`${which} has no name such as { kind: "requirement", number: 1 }.`);
  }
  if (kind === "requirement" && !(Number.isInteger(number) && number >= 0 && number < 1e6)) {
    throw new Error(`${which} needs a whole number in its name.`);
  }
  if (typeof part.sentence !== "string" || typeof part.run !== "function") {
    throw new Error(`${which} needs a sentence and a run function.`);
  }
  // Copied, so that the script cannot change it while it runs.
  const name = kind === "requirement" ? { kind, number } : { kind };
  return { name, sentence: short(part.sentence, 500), run: part.run.bind(part) };
}

/** `{ parts }`, or `{ error }` with a sentence for the agent. */
async function loadScript() {
  const refused = objection(readFileSync(input.script, "utf8"));
  if (refused) return { error: refused };
  let loaded;
  try {
    const tooLong = sleep(10_000).then(() => Promise.reject(new Error("it did not finish loading in 10 seconds")));
    loaded = await Promise.race([import(pathToFileURL(input.script)), tooLong]);
  } catch (error) {
    // Node keeps the place of a syntax error to itself, and only prints it.
    const printed = error instanceof SyntaxError && spawnSync(process.execPath, ["--check", input.script], { encoding: "utf8" }).stderr;
    const line = String(printed || error?.stack).match(/check\.mjs:(\d+)/)?.[1];
    return { error: `The script does not load${line ? `, line ${line}` : ""}: ${short(plain(error?.message ?? error), 500)}` };
  }
  if (!Array.isArray(loaded.parts) || loaded.parts.length === 0) {
    return { error: "The script must export `parts`, a list of { name, sentence, run }." };
  }
  if (loaded.parts.length > MAX_PARTS) return { error: `The script has more than ${MAX_PARTS} parts.` };
  const parts = [];
  const seen = new Map();
  try {
    for (const [index, given] of loaded.parts.entries()) {
      const part = checkedPart(given, index);
      const name = label(part.name);
      const count = (seen.get(name) ?? 0) + 1;
      seen.set(name, count);
      if (count > 1 && input.recordInto) {
        return { error: `When recording, every part needs its own name. More than one part is ${name}.` };
      }
      parts.push({ ...part, label: count > 1 ? `${name}.${count}` : name });
    }
  } catch (error) {
    return { error: short(String(error?.message ?? error), 500) };
  }
  return { parts };
}

// --- the app

const taken = new Set(input.takenPorts);
let app;
let appLog = "";
const alive = () => app?.pid && app.exitCode === null && app.signalCode === null;

const ports = (text, pattern) => [...text.matchAll(pattern)].map((found) => Number(found[1] ?? 80));
/** The ports in the addresses that the app printed, first one first. */
const printedPorts = () => [
  ...new Set(ports(appLog, /https?:\/\/(?:localhost|127\.0\.0\.1|0\.0\.0\.0|\[::1?\])(?::(\d+))?/g)),
];
/** Ports that the app said it could not have. */
const refusedPorts = () => {
  const lines = appLog.split("\n").filter((line) => /EADDRINUSE|already in use|is in use/i.test(line));
  return lines.flatMap((line) => ports(line, /(?::|\bport:? )(\d{2,5})\b/gi));
};

async function answers(url, deadline) {
  const gone = new AbortController();
  const left = () => gone.abort();
  app.once("exit", left);
  try {
    // A server may compile for a while before its first answer. Where it sends the visitor next
    // does not matter yet, and could be outside.
    const limit = AbortSignal.timeout(Math.max(1, Math.min(30_000, deadline - Date.now())));
    const response = await fetch(url, { redirect: "manual", signal: AbortSignal.any([gone.signal, limit]) });
    await response.body?.cancel();
    return true;
  } catch {
    return false;
  } finally {
    app.off("exit", left);
  }
}

/** `{ url }` of an app that is certainly the one started here, `{ taken }`, or `{}`. */
async function startApp() {
  const given = input.port;
  const gets = input.start.includes("{port}");
  if (taken.has(given)) return { taken: given };
  const environment = { ...process.env, PORT: String(given) };
  delete environment.PLAYWRIGHT_BROWSERS_PATH;
  app = spawn("/bin/sh", ["-c", input.start.replaceAll("{port}", String(given))], {
    cwd: input.directory,
    env: environment,
    // A group of its own, so that whatever `npm run dev` starts can be stopped with it.
    detached: true,
    stdio: ["ignore", "pipe", "pipe"],
  });
  app.on("error", (error) => (appLog += `${error.message}\n`));
  for (const stream of [app.stdout, app.stderr]) {
    stream.setEncoding("utf8");
    stream.on("data", (text) => (appLog = plain(appLog + text).slice(-LOG_CHARACTERS)));
  }
  const deadline = Date.now() + input.startLimitMs;
  let stuckSince = null;
  while (Date.now() < deadline && alive()) {
    const others = gets ? [] : printedPorts().filter((port) => port !== given && !taken.has(port));
    for (const port of [given, ...others]) {
      for (const host of ["127.0.0.1", "localhost"]) {
        const url = `http://${host}:${port}`;
        if (!(await answers(url, deadline))) continue;
        // An app that lost a race for the port says so, or ends, right after it tried.
        await sleep(1000);
        if (alive() && !refusedPorts().includes(port)) return { url };
      }
    }
    const wanted = refusedPorts()[0] ?? printedPorts().find((port) => taken.has(port));
    if (wanted === undefined || others.length > 0) stuckSince = null;
    else if (Date.now() - (stuckSince ??= Date.now()) > SETTLE_MS) return { taken: wanted };
    await sleep(200);
  }
  const wanted = refusedPorts()[0];
  if (wanted !== undefined) return { taken: wanted };
  const elsewhere = printedPorts().find((port) => port !== given);
  if (gets && elsewhere !== undefined) {
    appLog += `\nThe app was told to use port ${given}, and it uses port ${elsewhere}.\n`;
  }
  return {};
}

async function stopApp() {
  if (!app?.pid) return;
  const signal = (name) => {
    try {
      process.kill(-app.pid, name);
      return true;
    } catch {
      return false;
    }
  };
  if (!signal("SIGTERM")) return;
  for (let waited = 0; waited < 3000 && signal(0); waited += 100) await sleep(100);
  signal("SIGKILL");
}

// --- one part

// What the running part has done so far. A promise that the script never waited for still counts.
let part;
process.on("unhandledRejection", (error) => {
  if (part) part.unhandled ??= error;
  log(`a promise failed that nobody waited for: ${short(plain(error?.message ?? error), 500)}`);
});

async function picture(name) {
  try {
    const image = await part.page.screenshot({ timeout: 10_000 });
    if (part.last?.equals(image)) return;
    part.last = image;
    const path = join(input.evidence, `${name}.png`);
    writeFileSync(path, image);
    screenshots.push(path);
    return true;
  } catch (error) {
    log(`no picture ${name}: ${plain(error.message).split("\n")[0]}`);
  }
}

// A part stops at the first `expect` that fails, so what the ones before it saw would be lost.
async function afterExpect(now) {
  if (now.over) return;
  if (now.pictures < PICTURES_PER_PART && (await picture(`${now.label}-${now.pictures + 1}`))) now.pictures += 1;
  if (now.recorded) await sleep(PAUSE_AFTER_EXPECT_MS);
}

function watchedMatchers(matchers) {
  return new Proxy(matchers, {
    get(target, key) {
      const value = Reflect.get(target, key);
      if (["not", "resolves", "rejects"].includes(key)) return watchedMatchers(value);
      if (typeof value !== "function") return value;
      return (...given) => {
        const now = part;
        now.asserted += 1;
        const result = value.apply(target, given);
        if (typeof result?.then !== "function") return result;
        now.pending.push(result);
        // Only the script waits for this one. When it does not, Node reports a failure to us.
        return result.then(() => afterExpect(now));
      };
    },
  });
}

function watchedExpect(expect) {
  return new Proxy(expect, {
    apply: (target, self, given) => watchedMatchers(Reflect.apply(target, self, given)),
    get(target, key) {
      const value = Reflect.get(target, key);
      if (key === "configure") return (...given) => watchedExpect(value.apply(target, given));
      if (key === "soft" || key === "poll") return (...given) => watchedMatchers(value.apply(target, given));
      return value;
    },
  });
}
const expect = watchedExpect(playwrightExpect.configure({ timeout: 10_000 }));

/** Runs one part. Returns what went wrong with it, or null. */
async function runPart(given, page, url, recorded) {
  part = { label: given.label, page, recorded, asserted: 0, pictures: 0, pending: [], last: null, unhandled: null, over: false };
  const now = part;
  let timer;
  const limit = new Promise((_, fail) => {
    const seconds = input.partLimitMs / 1000;
    timer = setTimeout(() => fail(new Error(`The part did not finish in ${seconds} seconds.`)), input.partLimitMs);
  });
  const run = async () => {
    await given.run({ page, url, expect });
    await Promise.allSettled(now.pending);
    // Node reports a promise that nobody waited for only once everything else is done.
    await new Promise(setImmediate);
    if (now.unhandled) throw now.unhandled;
  };
  let error = null;
  try {
    await Promise.race([run(), limit]);
  } catch (failure) {
    error = short(plain(failure?.message ?? failure), 2000) || "The part failed.";
  } finally {
    clearTimeout(timer);
    now.over = true;
  }
  if (recorded) await sleep(PAUSE_BETWEEN_PARTS_MS);
  now.last = null;
  await picture(given.label);
  return { error, asserted: now.asserted > 0 };
}

const CONTEXT = { viewport: VIEWPORT, deviceScaleFactor: 1, acceptDownloads: false };

async function openTab(browser) {
  const context = await browser.newContext(CONTEXT);
  const page = await context.newPage();
  page.setDefaultTimeout(10_000);
  const note = (text) => pageErrors.length < 50 && pageErrors.push(short(plain(text), 500));
  page.on("pageerror", (error) => note(error.message));
  page.on("console", (message) => {
    if (message.type() === "error" && !message.location().url.endsWith("/favicon.ico")) note(message.text());
  });
  return { context, page };
}

// --- the recording

// Frames arrive whenever the picture changes. One that comes too soon is held, not dropped: if
// nothing follows it, it is what the screen looks like from then on.
function recorder(directory) {
  const file = openSync(join(directory, "frames.bin"), "w");
  const origin = Date.now();
  const frames = [];
  let bytes = 0;
  let held = null;
  let timer = null;
  let muted = true;
  let unseen = null;
  const interval = () => Math.ceil(1000 / (bytes > SLOW_AFTER_BYTES ? SLOW_FPS : MAX_FPS));
  const write = (at, data) => {
    // One frame past the limit is enough to know that it was passed.
    if (bytes > MAX_BYTES) return;
    writeSync(file, data);
    frames.push({ at_ms: at, offset: bytes, length: data.length });
    bytes += data.length;
  };
  const release = () => {
    clearTimeout(timer);
    timer = null;
    if (held) write(Math.max(held.at, frames.at(-1).at_ms + interval()), held.data);
    held = null;
  };
  return {
    frames,
    bytes: () => bytes,
    now: () => Date.now() - origin,
    // While the tab is emptied, the recording keeps showing what the part before ended on.
    mute() {
      release();
      muted = true;
      unseen = null;
    },
    /** Returns when the new page appears in the recording. */
    unmute() {
      muted = false;
      const at = frames.length === 0 ? 0 : Math.max(Date.now() - origin, frames.at(-1).at_ms + interval());
      if (unseen) write(at, unseen);
      return at;
    },
    take({ data, timestamp }) {
      if (muted) {
        unseen = data;
        return;
      }
      const at = Math.max(0, Math.round(timestamp - origin));
      if (frames.length === 0) return write(0, data);
      const due = frames.at(-1).at_ms + interval();
      if (at >= due) {
        clearTimeout(timer);
        timer = null;
        held = null;
        return write(at, data);
      }
      held = { at, data };
      timer ??= setTimeout(release, due - at);
    },
    finish() {
      release();
      closeSync(file);
    },
  };
}

// Playwright makes one video for each tab, so a recording has one tab for all parts. Between them
// it loses everything that the part before it left.
async function emptyTab({ context, page }, url) {
  for (const other of context.pages()) if (other !== page) await other.close();
  await page.unrouteAll({ behavior: "ignoreErrors" });
  if (page.url().startsWith(url)) await page.evaluate(() => sessionStorage.clear()).catch(() => {});
  await page.goto("about:blank");
  await context.clearCookies();
  const session = await context.newCDPSession(page);
  await session.send("Storage.clearDataForOrigin", { origin: new URL(url).origin, storageTypes: "all" });
  await session.detach();
  await page.setViewportSize(VIEWPORT);
}

async function startRecording(browser) {
  const directory = input.recordInto;
  mkdirSync(directory, { recursive: true });
  const tab = await openTab(browser);
  const tape = recorder(directory);
  const video = join(directory, "demo.webm");
  const cast = { size: VIEWPORT, quality: JPEG_QUALITY, onFrame: (frame) => tape.take(frame) };
  try {
    await tab.page.screencast.start({ path: video, ...cast });
  } catch (error) {
    // Only the video needs ffmpeg, and Moon plays `frames.bin`. A start that failed still counts as
    // started, so it has to be stopped before the next one.
    log(`no demo.webm: ${plain(error.message).split("\n")[0]}`);
    await tab.page.screencast.stop().catch(() => {});
    await tab.page.screencast.start(cast);
  }
  await tab.page.screencast.showActions();
  return {
    tab,
    tape,
    why() {
      if (tape.now() > MAX_DURATION_MS) return "it would be longer than 3 minutes";
      return tape.bytes() > MAX_BYTES ? "it would be larger than 50 MB" : null;
    },
    /** Returns why it cannot be kept, or null. */
    async finish(parts) {
      const duration = tape.now();
      let size = 0;
      try {
        await tab.page.screencast.stop();
        size = statSync(video, { throwIfNoEntry: false })?.size ?? 0;
      } catch (error) {
        log(`no demo.webm: ${plain(error.message).split("\n")[0]}`);
        rmSync(video, { force: true });
      }
      tape.finish();
      if (tape.frames.length === 0) return "it has no picture";
      if (duration > MAX_DURATION_MS) return "it would be longer than 3 minutes";
      if (tape.bytes() + size > MAX_BYTES) return "it would be larger than 50 MB";
      const description = {
        version: 1,
        commit: input.commit,
        ...VIEWPORT,
        duration_ms: duration,
        parts,
        not_filmed: input.notFilmed,
        frames: tape.frames,
      };
      writeFileSync(join(directory, "recording.json"), JSON.stringify(description));
      return null;
    },
  };
}

// --- all of it

async function runParts(browser, parts, url) {
  const results = [];
  let scriptError = null;
  let dropped = null;
  let recording = input.recordInto ? await startRecording(browser) : null;
  const began = Date.now();
  const drop = async (why) => {
    log(`recording dropped: ${why}`);
    dropped = why;
    // The parts that are left still give pictures, each in a tab that the failed one cannot touch.
    await recording.tab.context.close();
    recording = null;
  };
  for (const [index, given] of parts.entries()) {
    log(`part ${given.label} begins`);
    const tape = recording?.tape;
    const tab = recording?.tab ?? (await openTab(browser));
    let start = Date.now() - began;
    let painted;
    let appear = null;
    if (tape) {
      tape.mute();
      if (index > 0) await emptyTab(tab, url);
      // For the person watching, a part begins when its own page is on screen.
      appear = () => {
        start = tape.unmute();
        appear = null;
      };
      tab.page.once("load", () => {
        // Two animation frames for the page to be drawn, then a moment for that picture to arrive.
        painted = tab.page
          .evaluate(() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))))
          .catch(() => {})
          .then(() => sleep(100))
          .then(() => appear?.());
      });
    }
    const { error, asserted } = await runPart(given, tab.page, url, Boolean(tape));
    await painted;
    appear?.();
    if (error === null && !asserted) {
      scriptError ??= `Part ${given.label} has no \`expect\`, so it shows nothing. Every part needs at least one.`;
    }
    const ok = error === null && asserted;
    results.push({
      name: given.name,
      sentence: given.sentence,
      start_ms: start,
      ok,
      error: ok ? null : (error ?? "The part has no `expect`."),
    });
    log(`part ${given.label} ${ok ? "ok" : "failed"}`);
    if (!tape) await tab.context.close();
    else if (!ok) await drop("a part failed");
    else if (recording.why()) await drop(recording.why());
  }
  if (recording) dropped = await recording.finish(results);
  const kept = Boolean(input.recordInto) && dropped === null;
  return { parts: results, script_error: scriptError, recording: kept ? input.recordInto : null, recording_dropped: dropped };
}

let browser;
async function main() {
  const { parts, error } = await loadScript();
  if (error) return { app_started: false, script_error: error };
  mkdirSync(input.evidence, { recursive: true });
  const { url, taken: port } = await startApp();
  if (!url) return { app_started: false, port_taken: port ?? null };
  log(`the app answers at ${url}`);
  try {
    // It is confined with everything else here, and cannot set up a second sandbox inside.
    browser = await chromium.launch({ executablePath: input.browser, timeout: 60_000, chromiumSandbox: false });
  } catch (failure) {
    throw Object.assign(failure, { code: NO_BROWSER });
  }
  // A development server compiles a page when it is first asked for, which would be in the first part.
  const { context, page } = await openTab(browser);
  await page.goto(url, { waitUntil: "load", timeout: 60_000 }).catch(() => {});
  await context.close();
  pageErrors.length = 0;
  return { app_started: true, ...(await runParts(browser, parts, url)) };
}

let code = 0;
let result;
try {
  result = await main();
} catch (error) {
  code = error?.code === NO_BROWSER ? NO_BROWSER : 1;
  process.stderr.write(`runner: ${plain(error?.stack ?? error)}\n`);
}
await browser?.close().catch(() => {});
await stopApp();
if (result) {
  const empty = { parts: [], recording: null, recording_dropped: null, script_error: null, port_taken: null };
  const tail = appLog.trimEnd().split("\n").slice(-LOG_TAIL_LINES).join("\n");
  const line = JSON.stringify({ ...empty, ...result, screenshots, page_errors: pageErrors, app_log_tail: tail });
  await new Promise((done) => process.stdout.write(`\nMOON_RESULT ${line}\n`, done));
}
process.exit(code);
