import { spawn, ChildProcess, execSync } from "child_process";
import * as fs from "fs";
import * as path from "path";
import * as http from "http";

const REPO_ROOT = path.resolve(__dirname, "..");
// Overridable so a second runner (or a dev with something else on these
// ports) can use different ones. playwright.config.ts reads the same env var
// for baseURL, so the two always agree.
const BACKEND_PORT = Number(process.env.E2E_BACKEND_PORT ?? 17301);
const FRONTEND_PORT = Number(process.env.E2E_FRONTEND_PORT ?? 17380);
const DB_PATH = `/tmp/grab-anything-e2e-${Date.now()}.db`;

function waitForPort(port: number, timeoutMs = 30_000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  return new Promise((resolve, reject) => {
    function attempt() {
      const req = http.get(`http://localhost:${port}/`, () => {
        resolve();
      });
      req.on("error", () => {
        if (Date.now() > deadline) {
          reject(new Error(`Port ${port} not ready after ${timeoutMs}ms`));
        } else {
          setTimeout(attempt, 300);
        }
      });
      req.setTimeout(500, () => {
        req.destroy();
        if (Date.now() > deadline) {
          reject(new Error(`Port ${port} not ready after ${timeoutMs}ms`));
        } else {
          setTimeout(attempt, 300);
        }
      });
    }
    attempt();
  });
}

let backendProc: ChildProcess;
let frontendProc: ChildProcess;

/**
 * Kill whatever is listening on `port` so a crashed previous run cannot leave
 * a stale backend/trunk behind. Portable across macOS/BSD (lsof) and Linux
 * (fuser). Every step is wrapped: a missing tool, or nothing listening, must
 * never fail setup.
 */
function clearPort(port: number) {
  let killed = false;
  if (process.platform === "linux") {
    try {
      execSync(`fuser -k ${port}/tcp`, { stdio: "ignore" });
      killed = true;
    } catch {
      // non-zero when nothing is listening, or fuser is not installed
    }
  } else {
    // macOS/BSD: `fuser` exists but has no `-k`, so resolve PIDs via lsof.
    try {
      const out = execSync(`lsof -ti tcp:${port} -sTCP:LISTEN`, {
        stdio: ["ignore", "pipe", "ignore"],
      })
        .toString()
        .trim();
      for (const pidStr of out.split(/\s+/).filter(Boolean)) {
        const pid = Number(pidStr);
        if (!Number.isInteger(pid) || pid <= 0 || pid === process.pid) continue;
        try {
          process.kill(pid, "SIGKILL");
          killed = true;
        } catch {
          // already gone, or not ours to kill
        }
      }
    } catch {
      // lsof exits 1 when nothing matches, or is not installed — fine
    }
  }
  if (killed) {
    // Give the OS a moment to release the port
    Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 300);
  }
}

export default async function globalSetup() {
  // Clear any leftover processes from previous runs
  clearPort(BACKEND_PORT);
  clearPort(FRONTEND_PORT);

  // Write DB path and ports to a file so teardown and tests can read them
  fs.writeFileSync(
    path.join(__dirname, ".e2e-state.json"),
    JSON.stringify({ dbPath: DB_PATH, backendPort: BACKEND_PORT, frontendPort: FRONTEND_PORT })
  );

  console.log(`\n[setup] Starting backend on :${BACKEND_PORT} with DB ${DB_PATH}`);
  backendProc = spawn(
    path.join(REPO_ROOT, "target/debug/backend"),
    [],
    {
      cwd: REPO_ROOT,
      env: {
        ...process.env,
        BIND_ADDRESS: `0.0.0.0:${BACKEND_PORT}`,
        DATABASE_URL: `sqlite:${DB_PATH}`,
        CORS_ORIGINS: `http://localhost:${FRONTEND_PORT}`,
        // The suite creates dozens of lists per minute from one IP; the per-client
        // limiter is covered by the backend integration tests, not here.
        RATE_LIMIT_PER_MINUTE: "0",
        RATE_LIMIT_UNAUTH_PER_MINUTE: "0",
        RUST_LOG: "backend=info",
      },
      stdio: ["ignore", "pipe", "pipe"],
    }
  );
  let backendExited = false;
  backendProc.stdout?.on("data", (d) => process.stdout.write(`[backend] ${d}`));
  backendProc.stderr?.on("data", (d) => process.stderr.write(`[backend] ${d}`));
  backendProc.on("exit", (code) => {
    backendExited = true;
    if (code !== null && code !== 0) console.error(`[backend] exited with code ${code}`);
  });

  // Store PIDs for teardown
  fs.writeFileSync(
    path.join(__dirname, ".e2e-pids.json"),
    JSON.stringify({ backendPid: backendProc.pid })
  );

  console.log(`[setup] Waiting for backend on :${BACKEND_PORT}...`);
  await waitForPort(BACKEND_PORT, 15_000);
  if (backendExited) throw new Error("Backend crashed during startup — see logs above");
  console.log(`[setup] Backend ready.`);

  console.log(`[setup] Starting trunk serve on :${FRONTEND_PORT}...`);
  frontendProc = spawn(
    "trunk",
    ["serve", "--port", String(FRONTEND_PORT), "--no-autoreload"],
    {
      cwd: path.join(REPO_ROOT, "crates/frontend"),
      env: {
        ...process.env,
        API_URL: `http://localhost:${BACKEND_PORT}`,
        WS_URL: `ws://localhost:${BACKEND_PORT}`,
        // Trunk.toml has `open = true`; don't pop a browser tab at :8080 for a headless run.
        TRUNK_SERVE_OPEN: "false",
      },
      stdio: ["ignore", "pipe", "pipe"],
    }
  );
  frontendProc.stdout?.on("data", (d) => process.stdout.write(`[frontend] ${d}`));
  frontendProc.stderr?.on("data", (d) => process.stderr.write(`[frontend] ${d}`));

  // Update PIDs file with frontend PID
  fs.writeFileSync(
    path.join(__dirname, ".e2e-pids.json"),
    JSON.stringify({ backendPid: backendProc.pid, frontendPid: frontendProc.pid })
  );

  console.log(`[setup] Waiting for frontend on :${FRONTEND_PORT}...`);
  await waitForPort(FRONTEND_PORT, 120_000); // trunk build takes a while
  console.log(`[setup] Frontend ready. Running tests.\n`);
}
