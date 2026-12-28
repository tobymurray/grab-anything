import { test, expect, navigateToList, addItem, getTokenForList, backendUrl, apiCreateListWithToken, waitForApp, seedListWithToken } from "../fixtures/base";
import { v4 as uuidv4 } from "uuid";

async function waitForToken(page: import("@playwright/test").Page, listId: string): Promise<string> {
  const deadline = Date.now() + 15_000;
  while (Date.now() < deadline) {
    const token = await getTokenForList(page, listId);
    if (token) return token;
    await page.waitForTimeout(250);
  }
  throw new Error(`no token stored for list ${listId} within 15s`);
}

async function apiItems(token: string): Promise<Array<{ title: string; list_id: string }>> {
  const res = await fetch(backendUrl("items"), { headers: { Authorization: `Bearer ${token}` } });
  if (!res.ok) throw new Error(`GET /api/items -> ${res.status}`);
  return res.json();
}

async function apiAddItem(token: string, listId: string, title: string) {
  const item = { id: uuidv4(), list_id: listId, title, completed: false, position: "a0", updated_at: Date.now() };
  const res = await fetch(backendUrl("sync"), {
    method: "POST",
    headers: { "Content-Type": "application/json", Authorization: `Bearer ${token}` },
    body: JSON.stringify({ mutations: [{ ItemAdd: item }], since: null, device_id: "peer", protocol: 3 }),
  });
  expect(res.status).toBe(200);
}

test.describe("List bootstrap under enforced auth", () => {
  test("a list created in the UI is registered on the server with its own token", async ({ page, consoleMessages }) => {
    const name = `Bootstrap-${Date.now()}`;
    const listId = await navigateToList(page, name);
    expect(listId).not.toBe("");

    const token = await waitForToken(page, listId);

    const listsRes = await fetch(backendUrl("lists"), { headers: { Authorization: `Bearer ${token}` } });
    expect(listsRes.status).toBe(200);
    const lists = (await listsRes.json()) as Array<{ id: string; name: string }>;
    expect(lists).toHaveLength(1);
    expect(lists[0].id).toBe(listId);
    expect(lists[0].name).toBe(name);

    await addItem(page, "Reaches the server");
    await expect.poll(async () => (await apiItems(token)).map((i) => i.title), { timeout: 15_000 }).toContain(
      "Reaches the server"
    );

    const errors = consoleMessages.filter((m) => m.type === "error" || m.type === "pageerror");
    expect(errors, `Console errors: ${JSON.stringify(errors)}`).toHaveLength(0);
  });

  test("a token that never reached IndexedDB is recovered after a reload", async ({ page }) => {
    const listId = await navigateToList(page, `Unsaved-${Date.now()}`);
    const token = await waitForToken(page, listId);
    await page.evaluate(
      (id) =>
        new Promise<void>((resolve, reject) => {
          const open = indexedDB.open("database");
          open.onerror = () => reject(open.error);
          open.onsuccess = () => {
            const tx = open.result.transaction("tokens", "readwrite");
            tx.objectStore("tokens").delete(id);
            tx.oncomplete = () => (open.result.close(), resolve());
            tx.onerror = () => reject(tx.error);
          };
        }),
      listId
    );
    await page.reload();
    expect(await waitForToken(page, listId)).toBe(token);
  });

  test("offline edits across two lists sync per list when back online", async ({ page }) => {
    const nameA = `MultiA-${Date.now()}`;
    const listA = await navigateToList(page, nameA);
    const tokenA = await waitForToken(page, listA);
    await page.locator("button", { hasText: "Back" }).click();
    await waitForApp(page);
    const listB = await navigateToList(page, `MultiB-${Date.now()}`);
    const tokenB = await waitForToken(page, listB);

    await page.context().setOffline(true);
    await expect(page.locator("div.offline-banner")).toHaveClass(/visible/, { timeout: 15_000 });

    await addItem(page, "Offline B");
    await page.locator("button", { hasText: "Back" }).click();
    await waitForApp(page);
    await page.locator(".list-card", { hasText: nameA }).click();
    await page.waitForSelector(".todoapp", { state: "visible", timeout: 10_000 });
    await expect(page.locator(".header h1")).toHaveText(nameA);
    await addItem(page, "Offline A");

    await page.context().setOffline(false);
    await expect(page.locator("div.offline-banner")).not.toHaveClass(/visible/, { timeout: 10_000 });

    await expect.poll(async () => (await apiItems(tokenA)).map((i) => i.title), { timeout: 20_000 }).toContain(
      "Offline A"
    );
    await expect.poll(async () => (await apiItems(tokenB)).map((i) => i.title), { timeout: 20_000 }).toContain(
      "Offline B"
    );
  });

  test("accepting a share link shows the list's existing items", async ({ page }) => {
    const listId = uuidv4();
    const name = `Shared-${Date.now()}`;
    const token = await apiCreateListWithToken(listId, name);
    const created = await fetch(backendUrl("items"), {
      method: "POST",
      headers: { "Content-Type": "application/json", Authorization: `Bearer ${token}` },
      body: JSON.stringify({ title: "Already on the server" }),
    });
    expect(created.status).toBe(200);

    const tokenRequests: string[] = [];
    page.on("request", (req) => {
      if (req.url().includes(token)) tokenRequests.push(req.url());
    });
    await page.goto(`/join#${token}`);
    await expect(page.locator(".join-prompt")).toBeVisible({ timeout: 15_000 });
    expect(page.url()).not.toContain(token);
    await expect(page.locator(".join-prompt")).toContainText(name);
    await page.locator("button.join-accept").click();

    await page.waitForSelector(".todoapp", { state: "visible", timeout: 10_000 });
    await expect(page.locator("li.item .summary-text", { hasText: "Already on the server" })).toBeVisible({
      timeout: 15_000,
    });
    await expect(page.locator(".header h1")).toHaveText(name);
    expect(tokenRequests, "the share token must never appear in a request URL").toEqual([]);
  });

  test("a reload resumes from the stored cursor instead of replaying history", async ({ page }) => {
    const listId = await navigateToList(page, `Cursor-${Date.now()}`);
    const token = await waitForToken(page, listId);
    await addItem(page, "First");
    await expect.poll(async () => (await apiItems(token)).map((i) => i.title), { timeout: 15_000 }).toContain("First");

    const syncBodies: Array<{ since: number | null }> = [];
    page.on("request", (req) => {
      if (req.url().endsWith("/api/sync") && req.method() === "POST") {
        const body = req.postDataJSON() as { since: number | null };
        syncBodies.push(body);
      }
    });
    await page.reload();
    await page.waitForSelector(".todoapp", { state: "visible", timeout: 10_000 });
    await expect(page.locator("li.item .summary-text", { hasText: "First" })).toBeVisible({ timeout: 10_000 });
    await expect.poll(() => syncBodies.length, { timeout: 15_000 }).toBeGreaterThan(0);
    expect(syncBodies.every((b) => typeof b.since === "number" && b.since > 0)).toBe(true);
  });

  test("a list deleted on another device disappears after reconnecting", async ({ page }) => {
    const name = `Deleted-${Date.now()}`;
    const listId = await navigateToList(page, name);
    const ownerToken = await waitForToken(page, listId);

    const minted = await fetch(backendUrl(`lists/${listId}/tokens/authorized`), {
      method: "POST",
      headers: { "Content-Type": "application/json", Authorization: `Bearer ${ownerToken}` },
      body: JSON.stringify({ permission: "write", expires_at: null }),
    });
    expect(minted.status).toBe(200);
    const { token: otherDevice } = (await minted.json()) as { token: string };

    await page.context().setOffline(true);
    await expect(page.locator("div.offline-banner")).toHaveClass(/visible/, { timeout: 15_000 });

    const deleted = await fetch(backendUrl("sync"), {
      method: "POST",
      headers: { "Content-Type": "application/json", Authorization: `Bearer ${otherDevice}` },
      body: JSON.stringify({ mutations: [{ ListDelete: listId }], since: 1, device_id: "other" }),
    });
    expect(deleted.status).toBe(200);
    const gone = await fetch(backendUrl("items"), { headers: { Authorization: `Bearer ${ownerToken}` } });
    expect(gone.status).toBe(410);

    await page.context().setOffline(false);
    await page.locator("button", { hasText: "Back" }).click();
    await waitForApp(page);
    await expect(page.locator(".list-card", { hasText: name })).toHaveCount(0, { timeout: 20_000 });
    expect(await getTokenForList(page, listId)).toBeNull();
  });

  test("the access panel lists tokens and revokes a shared one", async ({ page }) => {
    const listId = await navigateToList(page, `Access-${Date.now()}`);
    const ownerToken = await waitForToken(page, listId);
    const minted = await fetch(backendUrl(`lists/${listId}/tokens/authorized`), {
      method: "POST",
      headers: { "Content-Type": "application/json", Authorization: `Bearer ${ownerToken}` },
      body: JSON.stringify({ permission: "read", expires_at: null }),
    });
    expect(minted.status).toBe(200);
    const { token: sharedToken } = (await minted.json()) as { token: string };
    expect((await fetch(backendUrl("items"), { headers: { Authorization: `Bearer ${sharedToken}` } })).status).toBe(200);

    await page.locator("button.access-toggle").click();
    await expect(page.locator("button.access-toggle")).toHaveAttribute("aria-expanded", "true");
    const rows = page.locator(".access-row");
    await expect(rows).toHaveCount(2, { timeout: 15_000 });
    await expect(page.locator(".access-row", { hasText: "this device" })).toHaveCount(1);

    const sharedRow = page.locator(".access-row", { hasText: "shared link" });
    await sharedRow.locator("button.access-revoke").click();
    await expect(sharedRow).toHaveClass(/revoked/, { timeout: 15_000 });
    await expect(page.locator(".reorder-live")).toContainText("Revoked read-only access for shared link");

    const afterwards = await fetch(backendUrl("items"), { headers: { Authorization: `Bearer ${sharedToken}` } });
    expect(afterwards.status).toBe(403);
    expect(((await afterwards.json()) as { errcode: string }).errcode).toBe("TOKEN_REVOKED");
    expect((await fetch(backendUrl("items"), { headers: { Authorization: `Bearer ${ownerToken}` } })).status).toBe(200);
  });

  test("the access panel creates an expiring read link", async ({ page }) => {
    const listId = await navigateToList(page, `Expiry-${Date.now()}`);
    await waitForToken(page, listId);
    await page.locator("button.access-toggle").click();
    await expect(page.locator(".access-row")).toHaveCount(1, { timeout: 15_000 });

    await page.locator("select.access-permission").selectOption("read");
    await page.locator("select.access-lifetime").selectOption("3600000");
    const before = Date.now();
    await page.locator("button.access-create").click();
    const linkText = page.locator(".access-link-text");
    await expect(linkText).toContainText("/join#", { timeout: 15_000 });
    const token = (await linkText.textContent())!.split("/join#")[1];

    const info = await fetch(backendUrl("tokens/info"), { headers: { Authorization: `Bearer ${token}` } });
    expect(info.status).toBe(200);
    const body = (await info.json()) as { permission: string; expires_at: number | null };
    expect(body.permission).toBe("read");
    expect(body.expires_at).not.toBeNull();
    expect(body.expires_at! - before).toBeGreaterThan(55 * 60 * 1000);
    expect(body.expires_at! - before).toBeLessThan(65 * 60 * 1000);

    await expect(page.locator(".access-row")).toHaveCount(2);
    await expect(page.locator(".access-row", { hasText: "shared link (created here)" })).toContainText("expires");
  });

  test("an edit from a device whose clock is behind still wins on the server", async ({ page }) => {
    const listId = await navigateToList(page, `Skew-${Date.now()}`);
    const token = await waitForToken(page, listId);
    await addItem(page, "Old title");
    await expect.poll(async () => (await apiItems(token)).map((i) => i.title), { timeout: 15_000 }).toContain(
      "Old title"
    );

    await page.clock.install({ time: Date.now() - 10 * 60 * 1000 });
    const item = page.locator("li.item", { hasText: "Old title" });
    await item.locator("button.summary").click();
    await item.locator("input.edit-title").fill("New title");
    await item.locator("input.edit-title").press("Enter");
    await expect(page.locator("li.item .summary-text", { hasText: "New title" })).toBeVisible();

    await expect.poll(async () => (await apiItems(token)).map((i) => i.title), { timeout: 15_000 }).toContain(
      "New title"
    );
  });
});

test.describe("List bootstrap with a lost response", () => {
  // In WebKit, page.route does not see requests from a page a service worker controls.
  test.use({ serviceWorkers: "block" });

  test("a list whose registration response is lost still gets its token", async ({ page }) => {
    let dropped = 0;
    await page.route("**/api/lists", async (route) => {
      if (route.request().method() === "POST" && dropped === 0) {
        dropped++;
        await route.fetch();
        await route.abort();
      } else {
        await route.continue();
      }
    });
    const listId = await navigateToList(page, `Lost-${Date.now()}`);
    const token = await waitForToken(page, listId);
    expect(dropped).toBe(1);
    await addItem(page, "Still syncs");
    await expect.poll(async () => (await apiItems(token)).map((i) => i.title), { timeout: 15_000 }).toContain(
      "Still syncs"
    );
  });

  test("another tab creating a list does not lose the token of one still being registered", async ({ page, context }) => {
    const other = await context.newPage();
    await other.goto("/");
    await waitForApp(other);

    let answered = 0;
    let dropResponses = true;
    await page.route("**/api/lists", async (route) => {
      const response = await route.fetch();
      answered++;
      await (dropResponses ? route.abort() : route.fulfill({ response }));
    });
    const listId = await navigateToList(page, `Lost-${Date.now()}`);
    await expect.poll(() => answered, { timeout: 15_000 }).toBeGreaterThan(0);
    await navigateToList(other, `Other-${Date.now()}`);

    dropResponses = false;
    await page.reload();
    await waitForToken(page, listId);
  });
});

test("edits by others arrive while the server refuses the live connection", async ({ page }) => {
  const listId = uuidv4();
  const name = `Refused-${Date.now()}`;
  const token = await apiCreateListWithToken(listId, name);
  let attempts = 0;
  await page.routeWebSocket("**/api/ws", (ws) => {
    attempts++;
    void ws.close();
  });
  await page.goto("/");
  await waitForApp(page);
  await seedListWithToken(page, listId, name, token);
  await page.goto(`/list/${listId}`);
  await expect(page.locator("h1")).toHaveText(name);
  // Past the round every page load runs.
  await page.waitForTimeout(3_000);
  await apiAddItem(token, listId, "Eggs");
  await expect(page.locator(".todo-list li")).toHaveCount(1, { timeout: 30_000 });

  const before = attempts;
  await page.waitForTimeout(10_000);
  expect(attempts - before, "each refusal doubles the wait").toBeLessThan(4);
});
