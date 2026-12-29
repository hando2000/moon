// node check.mjs          installs, tests and starts every app
// node check.mjs --bugs   applies every planted bug to a copy and runs the tests there
import { execFileSync, spawn } from "node:child_process";
import { cpSync, existsSync, mkdtempSync, readdirSync, rmSync, symlinkSync } from "node:fs";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { basename, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL(".", import.meta.url));
const APPS = ["react", "next", "html", "vue", "express"];
const npm = (directory, ...args) => execFileSync("npm", args, { cwd: directory, stdio: "pipe" });

function install(directory) {
  if (!existsSync(join(directory, "node_modules"))) {
    npm(directory, "install", "--no-audit", "--no-fund", "--no-package-lock");
  }
}

function freePort() {
  return new Promise((resolve, reject) => {
    const server = createServer().on("error", reject);
    server.listen(0, "127.0.0.1", () => {
      const { port } = server.address();
      server.close(() => resolve(port));
    });
  });
}

// A page can answer 200 and still draw nothing, so it is opened in a real browser.
async function renders(url) {
  const { chromium } = await import("playwright-core");
  const executablePath = process.env.CHROME;
  const browser = await chromium.launch(executablePath ? { executablePath } : { channel: "chrome" });
  try {
    const page = await browser.newPage();
    const errors = [];
    page.on("pageerror", (error) => errors.push(error.message));
    await page.goto(url, { waitUntil: "load", timeout: 60_000 });
    await page.locator("h1").waitFor({ timeout: 30_000 }).catch((error) => errors.push(error.message));
    if (errors.length > 0) throw new Error(`the page does not draw\n${errors.join("\n")}`);
  } finally {
    await browser.close();
  }
}

async function serves(directory) {
  const port = await freePort();
  const env = { ...process.env, PORT: String(port), NEXT_TELEMETRY_DISABLED: "1" };
  // A group of its own, so that stopping it also stops whatever npm started.
  const server = spawn("npm", ["run", "dev"], { cwd: directory, env, detached: true, stdio: "pipe" });
  let output = "";
  server.stdout.on("data", (chunk) => (output += chunk));
  server.stderr.on("data", (chunk) => (output += chunk));
  try {
    const deadline = Date.now() + 90_000;
    let ready = false;
    while (Date.now() < deadline && server.exitCode === null) {
      try {
        const response = await fetch(`http://127.0.0.1:${port}/`, { signal: AbortSignal.timeout(30_000) });
        ready = response.ok;
      } catch {
        // Not listening yet.
      }
      if (ready) return await renders(`http://127.0.0.1:${port}/`);
      await new Promise((resolve) => setTimeout(resolve, 200));
    }
    throw new Error(`no page on port ${port}\n${output}`);
  } finally {
    if (server.exitCode === null) process.kill(-server.pid, "SIGTERM");
  }
}

function testBugs(directory) {
  const patches = readdirSync(join(directory, "bugs")).filter((name) => name.endsWith(".patch"));
  if (patches.length !== 4) throw new Error(`expected 4 patches, found ${patches.length}`);
  for (const patch of patches) {
    const copy = mkdtempSync(join(tmpdir(), `moon-${basename(directory)}-`));
    try {
      cpSync(directory, copy, { recursive: true, filter: (source) => basename(source) !== "node_modules" });
      if (existsSync(join(directory, "node_modules"))) {
        symlinkSync(join(directory, "node_modules"), join(copy, "node_modules"));
      }
      // Without the ceiling, git would look for a repository above the copy and skip paths outside its root.
      const env = { ...process.env, GIT_CEILING_DIRECTORIES: tmpdir() };
      execFileSync("git", ["apply", join("bugs", patch)], { cwd: copy, env, stdio: "pipe" });
      npm(copy, "test");
      console.log(`  ${patch} applies, tests pass`);
    } finally {
      rmSync(copy, { recursive: true, force: true });
    }
  }
}

const bugs = process.argv.includes("--bugs");
let failed = 0;
// The browser driver that opens the pages.
if (!bugs) install(root);
for (const app of APPS) {
  const directory = join(root, app);
  try {
    console.log(app);
    install(directory);
    if (bugs) {
      testBugs(directory);
    } else {
      npm(directory, "test");
      await serves(directory);
      console.log("  installs, tests pass, draws its page from PORT");
    }
  } catch (error) {
    failed += 1;
    console.error(`  FAILED: ${error.message}\n${error.stdout ?? ""}${error.stderr ?? ""}`);
  }
}
console.log(failed ? `${failed} of ${APPS.length} apps failed` : `${APPS.length} of ${APPS.length} apps passed`);
process.exitCode = failed ? 1 : 0;
