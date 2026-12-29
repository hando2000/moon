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
    while (Date.now() < deadline && server.exitCode === null) {
      try {
        const response = await fetch(`http://127.0.0.1:${port}/`, { signal: AbortSignal.timeout(30_000) });
        if (response.ok) return;
      } catch {
        // Not listening yet.
      }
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
      console.log("  installs, tests pass, serves on PORT");
    }
  } catch (error) {
    failed += 1;
    console.error(`  FAILED: ${error.message}\n${error.stdout ?? ""}${error.stderr ?? ""}`);
  }
}
console.log(failed ? `${failed} of ${APPS.length} apps failed` : `${APPS.length} of ${APPS.length} apps passed`);
process.exitCode = failed ? 1 : 0;
