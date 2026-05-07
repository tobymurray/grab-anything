import * as fs from "fs";
import * as path from "path";

export default async function globalTeardown() {
  const pidsFile = path.join(__dirname, ".e2e-pids.json");
  const stateFile = path.join(__dirname, ".e2e-state.json");

  if (fs.existsSync(pidsFile)) {
    const { backendPid, frontendPid } = JSON.parse(fs.readFileSync(pidsFile, "utf8"));
    if (frontendPid) {
      try { process.kill(frontendPid, "SIGTERM"); } catch {}
    }
    if (backendPid) {
      try { process.kill(backendPid, "SIGTERM"); } catch {}
    }
    fs.unlinkSync(pidsFile);
  }

  if (fs.existsSync(stateFile)) {
    const { dbPath } = JSON.parse(fs.readFileSync(stateFile, "utf8"));
    for (const suffix of ["", "-shm", "-wal"]) {
      try { fs.unlinkSync(dbPath + suffix); } catch {}
    }
    fs.unlinkSync(stateFile);
  }

  console.log("\n[teardown] Servers stopped, test database cleaned up.");
}
