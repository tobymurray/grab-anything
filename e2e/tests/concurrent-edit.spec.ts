// Edits that overlap with another device, played by direct API calls.
import { test, expect, waitForApp, seedListWithToken, apiCreateListWithToken, backendUrl, addItem } from "../fixtures/base";
import type { Page } from "@playwright/test";
import { v4 as uuidv4 } from "uuid";

const AUTH = '.todoapp[data-ws-state="authenticated"]';
let listId: string, token: string, name: string;

/** Apply one mutation as another device. */
async function peer(mutation: unknown) {
  const res = await fetch(backendUrl("sync"), {
    method: "POST",
    headers: { "Content-Type": "application/json", Authorization: `Bearer ${token}` },
    body: JSON.stringify({ mutations: [mutation], since: 0, device_id: "peer", protocol: 3 }),
  });
  expect(res.status).toBe(200);
}

function peerRenamesList(newName = "Renamed by peer") {
  return peer({ ListSet: { id: listId, field: { Name: newName }, updated_at: Date.now() } });
}

function peerAddsItem(title: string) {
  return peer({
    ItemAdd: { id: uuidv4(), list_id: listId, title, completed: false, position: "a0", updated_at: Date.now() },
  });
}

async function onServer<T>(endpoint: "items" | "lists"): Promise<T[]> {
  const res = await fetch(backendUrl(endpoint), { headers: { Authorization: `Bearer ${token}` } });
  return res.json();
}

/** Add an item and wait for the server to have it, so every earlier write has landed too. */
async function flush(page: Page) {
  await addItem(page, "flushed");
  await expect
    .poll(async () => (await onServer<{ title: string }>("items")).map((i) => i.title))
    .toContain("flushed");
}

function storedListName(page: Page): Promise<string | undefined> {
  return page.evaluate(
    (id) =>
      new Promise((resolve, reject) => {
        const open = indexedDB.open("database");
        open.onerror = () => reject(open.error);
        open.onsuccess = () => {
          const get = open.result.transaction("lists", "readonly").objectStore("lists").get(id);
          get.onsuccess = () => { open.result.close(); resolve(get.result?.name); };
          get.onerror = () => reject(get.error);
        };
      }),
    listId
  );
}

test.beforeEach(async ({ page }) => {
  listId = uuidv4();
  name = `Shop-${Date.now()}`;
  token = await apiCreateListWithToken(listId, name);
  await page.goto("/");
  await waitForApp(page);
  await seedListWithToken(page, listId, name, token);
  await page.goto(`/list/${listId}`);
  await page.waitForSelector(AUTH, { timeout: 15_000 });
});

test("leaving an item edit with only a space added keeps a peer's new title", async ({ page }) => {
  await addItem(page, "Milk");
  await expect.poll(async () => (await onServer("items")).length).toBe(1);
  const [{ id }] = await onServer<{ id: string }>("items");
  const row = page.locator(`li.item[data-id="${id}"]`);
  await row.locator("button.summary").click();
  const field = row.locator("input.edit-title");
  await field.press("End");
  await page.keyboard.type(" ");
  await peer({ ItemSet: { id, list_id: listId, field: { Title: "Oat milk" }, updated_at: Date.now() } });
  await expect(row.locator(".summary-text")).toHaveText("Oat milk", { timeout: 10_000 });
  await expect(field).toHaveValue("Milk ");

  await flush(page);
  await expect(field).toHaveValue("Oat milk");
  await expect(row.locator(".summary-text")).toHaveText("Oat milk");
  const items = await onServer<{ id: string; title: string }>("items");
  expect(items.find((i) => i.id === id)?.title).toBe("Oat milk");
});

test("leaving an untouched list rename keeps a peer's new name", async ({ page }) => {
  await page.locator(".rename-list").click();
  await expect(page.locator("input.rename-input")).toBeFocused();
  await peerRenamesList();
  await peerAddsItem("marker");
  await expect(page.locator("li.item .summary-text", { hasText: "marker" })).toBeVisible({ timeout: 10_000 });

  await flush(page);
  await expect(page.locator("h1")).toHaveText("Renamed by peer");
  expect((await onServer<{ name: string }>("lists"))[0].name).toBe("Renamed by peer");
});

test("Enter in a rename box opened before a joined list loads changes nothing", async ({ browser, baseURL }) => {
  await peerAddsItem("marker");
  // The service worker would send the sync itself, past page.route.
  const context = await browser.newContext({ baseURL, serviceWorkers: "block" });
  const page = await context.newPage();
  let release = () => {};
  const held = new Promise<void>((resolve) => (release = resolve));
  await page.route("**/api/sync", async (route) => {
    await held;
    await route.continue().catch(() => {});
  });
  await page.goto(`/join#${token}`);
  await page.locator(".join-accept").click();
  await expect(page.locator("h1")).toHaveText("List");
  await page.locator(".rename-list").click();
  release();
  await expect(page.locator("li.item .summary-text", { hasText: "marker" })).toBeVisible({ timeout: 10_000 });
  await page.locator("input.rename-input").press("Enter");

  await flush(page);
  expect((await onServer<{ name: string }>("lists"))[0].name).toBe(name);
  await context.close();
});

test("a rename made while away is still there after a second load", async ({ page }) => {
  // Without a cursor the next load gets a snapshot, not the rename itself.
  await expect
    .poll(
      () => page.evaluate(() => Object.entries(localStorage).filter(([key]) => key.startsWith("sync_cursors:")).join()),
      { timeout: 10_000 }
    )
    .toContain(listId);
  await page.goto("about:blank");
  await peerRenamesList();
  await page.goto(`/list/${listId}`);
  await expect(page.locator("h1")).toHaveText("Renamed by peer", { timeout: 15_000 });
  await expect.poll(() => storedListName(page)).toBe("Renamed by peer");
  await page.reload();
  await page.waitForSelector(AUTH, { timeout: 15_000 });
  await expect(page.locator("h1")).toHaveText("Renamed by peer");
});

// Only Chromium fires focusout when a focused input is removed.
test("closing an edit box raises no page error", async ({ page }) => {
  const errors: string[] = [];
  page.on("pageerror", (e) => errors.push(e.message));
  page.on("console", (m) => { if (m.type() === "error") errors.push(m.text()); });
  await addItem(page, "Milk");
  const row = page.locator("li.item").first();
  for (const key of ["Enter", "Escape"]) {
    await row.locator("button.summary").click();
    await row.locator("input.edit-title").press(key);
    await expect(row.locator("input.edit-title")).toHaveCount(0);
    await page.locator(".rename-list").click();
    await page.locator("input.rename-input").press(key);
    await expect(page.locator("input.rename-input")).toHaveCount(0);
  }
  await addItem(page, "Still works");
  expect(errors).toEqual([]);
});

test("the heading keeps words whole beside its buttons", async ({ page }) => {
  await peerRenamesList("Housekeeping");
  await expect(page.locator("h1")).toHaveText("Housekeeping", { timeout: 10_000 });
  await addItem(page, "One");
  for (const width of [1280, 360]) {
    await page.setViewportSize({ width, height: 800 });
    expect((await page.locator("h1").boundingBox())!.height, `at ${width}px`).toBeLessThan(50);
  }
  await page.setViewportSize({ width: 1280, height: 800 });
  const [heading, rename] = [await page.locator("h1").boundingBox(), await page.locator(".rename-list").boundingBox()];
  expect(rename!.x, "Rename sits beside the name").toBeGreaterThan(heading!.x + heading!.width);
});

test("renaming a list just deleted elsewhere is not announced as done", async ({ page }) => {
  await page.locator(".rename-list").click();
  await page.locator("input.rename-input").fill("Too late");
  await peer({ ListDelete: listId });
  await expect.poll(() => storedListName(page), { timeout: 10_000 }).toBeUndefined();
  await page.locator("input.rename-input").press("Enter");
  await expect(page.locator("input.rename-input")).toHaveCount(0);
  await expect(page.locator(".reorder-live")).not.toContainText("renamed");
});
