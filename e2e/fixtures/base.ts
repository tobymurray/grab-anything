import { test as base, Locator, Page, expect } from "@playwright/test";
import { spawn } from "child_process";
import * as fs from "fs";
import * as path from "path";
import * as http from "http";

export type ConsoleMessage = { type: string; text: string };

// ── Fixtures ──────────────────────────────────────────────────────────────────

export const test = base.extend<{
  consoleMessages: ConsoleMessage[];
  snap: (name: string) => Promise<void>;
  backendControl: { stop(): Promise<void>; start(): Promise<void> };
}>({
  consoleMessages: [
    async ({ page }, use) => {
      const messages: ConsoleMessage[] = [];
      page.on("console", (msg) => {
        messages.push({ type: msg.type(), text: msg.text() });
        if (msg.type() === "error") console.error(`[browser error] ${msg.text()}`);
        else if (msg.type() === "warning") console.warn(`[browser warn] ${msg.text()}`);
      });
      page.on("pageerror", (err) => {
        console.error(`[page error] ${err.message}`);
        messages.push({ type: "pageerror", text: err.message });
      });
      await use(messages);
    },
    { scope: "test" },
  ],

  snap: [
    async ({ page }, use) => {
      const dir = path.resolve(__dirname, "../../screenshots");
      if (!fs.existsSync(dir)) fs.mkdirSync(dir, { recursive: true });
      await use(async (name: string) => {
        const file = path.join(dir, `${name}.png`);
        await page.screenshot({ path: file, fullPage: true });
        console.log(`[screenshot] ${file}`);
      });
    },
    { scope: "test" },
  ],

  backendControl: [
    async ({}, use) => {
      const stateFile = path.join(__dirname, "../.e2e-state.json");
      const pidsFile = path.join(__dirname, "../.e2e-pids.json");
      const repoRoot = path.join(__dirname, "../..");

      const state = JSON.parse(fs.readFileSync(stateFile, "utf8"));

      let stopped = false;

      async function startBackend() {
        const proc = spawn(
          path.join(repoRoot, "target/debug/backend"),
          [],
          {
            cwd: repoRoot,
            env: {
              ...process.env,
              BIND_ADDRESS: `0.0.0.0:${state.backendPort}`,
              DATABASE_URL: `sqlite:${state.dbPath}`,
              CORS_ORIGINS: `http://localhost:${state.frontendPort}`,
              RATE_LIMIT_PER_MINUTE: "0",
              RATE_LIMIT_UNAUTH_PER_MINUTE: "0",
              RUST_LOG: "backend=warn",
            },
            stdio: "ignore",
          }
        );
        const pids = fs.existsSync(pidsFile)
          ? JSON.parse(fs.readFileSync(pidsFile, "utf8"))
          : {};
        pids.backendPid = proc.pid;
        fs.writeFileSync(pidsFile, JSON.stringify(pids));
        await waitForHttp(`http://localhost:${state.backendPort}/`, 10_000);
        stopped = false;
      }

      await use({
        async stop() {
          if (fs.existsSync(pidsFile)) {
            const { backendPid } = JSON.parse(fs.readFileSync(pidsFile, "utf8"));
            if (backendPid) try { process.kill(backendPid, "SIGTERM"); } catch {}
          }
          await waitForPortClosed(state.backendPort, 5_000);
          stopped = true;
        },
        start: startBackend,
      });

      // Teardown: restart backend if it was stopped during the test
      if (stopped) {
        await startBackend();
      }
    },
    { scope: "test" },
  ],
});

// ── Browser helpers ───────────────────────────────────────────────────────────

/** Wait for the Leptos WASM app to mount. Works for both Dashboard and ItemListView. */
export async function waitForApp(page: Page) {
  await page.waitForSelector(".dashboard, .todoapp", {
    state: "visible",
    timeout: 15_000,
  });
}

/** Create a new list and navigate to it. Returns the list UUID. */
export async function navigateToList(page: Page, name: string): Promise<string> {
  await page.goto("/");
  await waitForApp(page);
  const input = page.locator('input[placeholder="New list name..."]');
  await input.fill(name);
  await input.press("Enter");
  await expect(page.locator(".list-card h3", { hasText: name })).toBeVisible({ timeout: 5_000 });
  await page.locator(".list-card", { hasText: name }).click();
  await page.waitForSelector(".todoapp", { state: "visible", timeout: 10_000 });
  const url = page.url();
  const m = url.match(/\/list\/([0-9a-f-]+)/);
  return m ? m[1] : "";
}

/** Type a title into the item input and wait for it to appear. */
export async function addItem(page: Page, title: string): Promise<void> {
  const input = page.locator('input[placeholder="Grab anything?"]');
  await input.fill(title);
  await input.press("Enter");
  await expect(page.locator("li.item .summary-text", { hasText: title })).toBeVisible({ timeout: 5_000 });
}

async function centre(target: Locator): Promise<{ x: number; y: number }> {
  const box = await target.boundingBox();
  if (!box) throw new Error("drag handle is not visible");
  return { x: box.x + box.width / 2, y: box.y + box.height / 2 };
}

/**
 * Drag an item above all the others, in the steps a person would: SortableJS ignores dragover
 * events until it has set the drag up (one tick after dragstart), so a single jump straight
 * to the target, as dragTo() does, can drop before anything has moved.
 */
export async function dragToTop(page: Page, title: string): Promise<void> {
  const items = page.locator("li.item");
  const from = await centre(items.filter({ hasText: title }).locator("span.drag-handle"));
  const to = await centre(items.first().locator("span.drag-handle"));
  await page.mouse.move(from.x, from.y);
  await page.mouse.down();
  await page.mouse.move(from.x, from.y - 10, { steps: 5 });
  await expect(page.locator("li.item.sortable-ghost")).toHaveText(new RegExp(title));
  // SortableJS also ignores rows that are still animating out of the way, so keep the
  // pointer moving over the target until the row gets there.
  await expect(async () => {
    await page.mouse.move(to.x, to.y + 4);
    await page.mouse.move(to.x, to.y);
    await expect(items.first().locator(".summary-text")).toHaveText(title, { timeout: 100 });
  }).toPass({ timeout: 5_000 });
  await page.mouse.up();
}

/**
 * Seed a list + its token into IndexedDB so the frontend can authenticate.
 * Call this after navigating to any page (so IndexedDB exists), then reload.
 */
export async function seedListWithToken(
  page: Page,
  listId: string,
  listName: string,
  token: string
): Promise<void> {
  await page.evaluate(
    ({ listId, listName, token }) => {
      return new Promise<void>((resolve, reject) => {
        const req = indexedDB.open("database", 6);
        req.onerror = () => reject(req.error);
        req.onsuccess = () => {
          const db = req.result;
          const now = Date.now();

          const tx = db.transaction(["lists", "tokens"], "readwrite");
          tx.onerror = () => reject(tx.error);
          tx.oncomplete = () => resolve();

          // Store the list
          tx.objectStore("lists").put({
            id: listId,
            name: listName,
            created_at: now,
            updated_at: now,
            position: "a0",
            is_default: false,
          });

          // Store the token
          tx.objectStore("tokens").put({
            list_id: listId,
            token,
            permission: "Write",
            created_at: now,
          });
        };
      });
    },
    { listId, listName, token }
  );
}

/** Read the stored token for a list from IndexedDB. */
export async function getTokenForList(page: Page, listId: string): Promise<string | null> {
  return page.evaluate(async (id) => {
    return new Promise<string | null>((resolve) => {
      const req = indexedDB.open("database", 6);
      req.onsuccess = () => {
        const db = req.result;
        if (!db.objectStoreNames.contains("tokens")) { resolve(null); return; }
        const tx = db.transaction("tokens", "readonly");
        const getReq = tx.objectStore("tokens").get(id);
        getReq.onsuccess = () => resolve(getReq.result?.token ?? null);
        getReq.onerror = () => resolve(null);
      };
      req.onerror = () => resolve(null);
    });
  }, listId);
}

// ── API helpers (Node.js side) ────────────────────────────────────────────────

export function getState(): { backendPort: number; frontendPort: number; dbPath: string } {
  return JSON.parse(
    fs.readFileSync(path.join(__dirname, "../.e2e-state.json"), "utf8")
  );
}

export function backendUrl(endpoint: string): string {
  const { backendPort } = getState();
  return `http://localhost:${backendPort}/api/${endpoint.replace(/^\//, "")}`;
}

/** Create a list + bootstrap token via the backend API (no auth required). */
export async function apiCreateListWithToken(
  listId: string,
  name: string
): Promise<string> {
  // Create list (unauthenticated)
  const listRes = await fetch(backendUrl("lists"), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ id: listId, name, position: "a0", is_default: false }),
  });
  if (!listRes.ok) throw new Error(`POST /api/lists failed: ${listRes.status}`);

  // Bootstrap first token (no auth needed for first token on a list)
  const tokRes = await fetch(backendUrl(`lists/${listId}/tokens`), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ permission: "write", expires_at: null }),
  });
  if (!tokRes.ok) throw new Error(`POST /api/lists/${listId}/tokens failed: ${tokRes.status}`);
  const { token } = await tokRes.json();
  return token as string;
}

// ── Internal ──────────────────────────────────────────────────────────────────

async function waitForPortClosed(port: number, timeoutMs: number): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const open = await new Promise<boolean>((resolve) => {
      const req = http.get(`http://localhost:${port}/health`, () => resolve(true));
      req.on("error", () => resolve(false));
      req.setTimeout(300, () => { req.destroy(); resolve(false); });
    });
    if (!open) return;
    await new Promise((r) => setTimeout(r, 100));
  }
}

function waitForHttp(url: string, timeoutMs: number): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  return new Promise((resolve, reject) => {
    function attempt() {
      const req = http.get(url, () => resolve());
      req.on("error", () => {
        if (Date.now() > deadline) reject(new Error(`${url} not ready after ${timeoutMs}ms`));
        else setTimeout(attempt, 300);
      });
      req.setTimeout(500, () => { req.destroy(); setTimeout(attempt, 300); });
    }
    attempt();
  });
}

export { expect } from "@playwright/test";
