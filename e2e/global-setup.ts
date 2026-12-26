import { spawn, ChildProcess, execSync } from "child_process";
import * as fs from "fs";
import * as path from "path";
import * as http from "http";
import { serveDist } from "./static-server";

const REPO_ROOT = path.resolve(__dirname, "..");
const BACKEND_PORT = Number(process.env.E2E_BACKEND_PORT ?? 17301);
const FRONTEND_PORT = Number(process.env.E2E_FRONTEND_PORT ?? 17380);
// A frontend already built with API_URL and WS_URL pointing at BACKEND_PORT. Unset: `trunk serve` builds it.
const PREBUILT_DIST = process.env.E2E_DIST;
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

const PORT_RELEASE_GRACE_MS = 300;

function sleepSync(ms: number) {
  Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms);
}

function pidsListeningOn(port: number): number[] {
  try {
    const out = execSync(`lsof -ti tcp:${port} -sTCP:LISTEN`, {
      stdio: ["ignore", "pipe", "ignore"],
    })
      .toString()
      .trim();
    return out
      .split(/\s+/)
      .filter(Boolean)
      .map(Number)
      .filter((pid) => Number.isInteger(pid) && pid > 0 && pid !== process.pid);
  } catch {
    return [];
  }
}

function clearPort(port: number) {
  let killed = false;
  if (process.platform === "linux") {
    try {
      execSync(`fuser -k ${port}/tcp`, { stdio: "ignore" });
      killed = true;
    } catch {}
  } else {
    for (const pid of pidsListeningOn(port)) {
      try {
        process.kill(pid, "SIGKILL");
        killed = true;
      } catch {}
    }
  }
  if (killed) {
    sleepSync(PORT_RELEASE_GRACE_MS);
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
        RATE_LIMIT_PER_MINUTE: "0",
        RATE_LIMIT_UNAUTH_PER_MINUTE: "0",
        WS_MAX_CONNECTIONS_PER_CLIENT: "0",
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

  if (PREBUILT_DIST) {
    await serveDist(path.resolve(PREBUILT_DIST), FRONTEND_PORT);
    console.log(`[setup] Serving ${PREBUILT_DIST} on :${FRONTEND_PORT}. Running tests.\n`);
    return;
  }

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
  await waitForPort(FRONTEND_PORT, 10 * 60_000);
  console.log(`[setup] Frontend ready. Running tests.\n`);
}
