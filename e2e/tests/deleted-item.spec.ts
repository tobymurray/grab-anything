import type { Page } from "@playwright/test";
import { v4 as uuidv4 } from "uuid";
import { test, expect, addItem, apiCreateListWithToken, backendUrl, seedListWithToken, waitForApp } from "../fixtures/base";

const QUEUE = "pending_mutations_journal:v1";
const SYNC = "**/api/sync";

const row = (page: Page, title: string) => page.locator("li.item", { hasText: title });
const queue = (page: Page) => page.evaluate((key) => localStorage.getItem(key) ?? "[]", QUEUE);

test.describe("A deleted item stays deleted", () => {
  // In WebKit, page.route does not see requests from a page a service worker controls.
  test.use({ serviceWorkers: "block" });

  let listId: string;
  let token: string;

  const headers = () => ({ Authorization: `Bearer ${token}`, "Content-Type": "application/json" });

  async function serverTitles(): Promise<string[]> {
    const items = (await (await fetch(backendUrl("items"), { headers: headers() })).json()) as { title: string }[];
    return items.map((i) => i.title).sort();
  }

  async function push(mutations: unknown[]) {
    const body = JSON.stringify({ mutations, since: null, device_id: "peer", protocol: 0 });
    const res = await fetch(backendUrl("sync"), { method: "POST", headers: headers(), body });
    expect(res.ok).toBe(true);
  }

  async function open(page: Page) {
    await page.goto(`/list/${listId}`);
    await page.waitForSelector(".todoapp", { state: "visible" });
  }

  async function openLive(page: Page) {
    await open(page);
    await page.waitForSelector('.todoapp[data-ws-state="authenticated"]', { timeout: 15_000 });
  }

  /** Nothing the page does reaches the server until the returned function is called. */
  async function cutOff(page: Page) {
    await page.routeWebSocket(/\/api\/ws/, (ws) => ws.close());
    await page.route(SYNC, (route) => route.abort());
    return () => page.unroute(SYNC);
  }

  test.beforeEach(async ({ page }) => {
    listId = uuidv4();
    token = await apiCreateListWithToken(listId, "Deleted");
    await page.goto("/");
    await waitForApp(page);
    await seedListWithToken(page, listId, "Deleted", token);
  });

  test("when a second tab that also queued the add deletes it first", async ({ page, context }) => {
    const reconnect = await cutOff(page);
    await open(page);
    await addItem(page, "Gone");

    const other = await context.newPage();
    await openLive(other);
    await row(other, "Gone").locator("button.summary").click();
    await row(other, "Gone").locator("button.delete-item").click();
    await expect(other.locator(".undo-toast-btn")).toHaveCount(0, { timeout: 12_000 });
    await expect.poll(serverTitles).toEqual([]);

    const sent = page.waitForResponse(
      (r) => r.url().endsWith("/api/sync") && r.ok() && !!r.request().postData()?.includes("ItemAdd"),
      { timeout: 15_000 }
    );
    await reconnect();
    await sent;
    await addItem(page, "Later");
    await expect.poll(serverTitles, { timeout: 15_000 }).toEqual(["Later"]);

    for (const tab of [page, other]) {
      await expect(tab.locator(".summary-text")).toHaveText(["Later"]);
      await expect.poll(() => queue(tab)).toBe("[]");
      await expect(tab.locator(".error-banner.visible")).toHaveCount(0);
    }
    await other.reload();
    await expect(other.locator(".summary-text")).toHaveText(["Later"]);
  });

  test("when its add is still queued on a device that already saw the deletion", async ({ page, context }) => {
    const live = await context.newPage();
    await openLive(live);
    const reconnect = await cutOff(page);
    await open(page);
    await addItem(page, "Gone");
    await row(page, "Gone").locator("button.summary").click();
    await row(page, "Gone").locator("textarea.edit-notes").fill("an edit queued behind the add");
    await row(page, "Gone").locator("button.summary").click();
    await expect.poll(() => queue(page)).toContain("ItemUpdateNotes");

    // The server got the add, but the answer was lost; then someone else deleted the item.
    const [add] = JSON.parse(await queue(page));
    await push([add]);
    await expect(row(live, "Gone")).toBeVisible();
    await push([{ ItemDelete: { id: add.ItemAdd.id, list_id: listId } }]);
    await expect(row(live, "Gone")).toHaveCount(0);

    await reconnect();
    await page.reload();
    await expect.poll(() => queue(page), { timeout: 15_000 }).toBe("[]");
    await expect(row(page, "Gone")).toHaveCount(0);
    expect(await serverTitles()).toEqual([]);
    await page.reload();
    await addItem(page, "Later");
    await expect(page.locator(".summary-text")).toHaveText(["Later"]);
  });

  test("when a slow answer from before the deletion arrives after it", async ({ page }) => {
    const id = uuidv4();
    const item = { id, list_id: listId, title: "Gone", completed: false, position: "a0", updated_at: 1 };
    await push([{ ItemAdd: item }, { ItemAdd: { ...item, id: uuidv4(), title: "Kept" } }]);

    let release = () => {};
    const released = new Promise<void>((resolve) => (release = resolve));
    let held = 0;
    await page.route(SYNC, async (route) => {
      const response = await route.fetch();
      held += 1;
      await released;
      await route.fulfill({ response });
    });
    let deletionSeen = false;
    page.on("websocket", (ws) =>
      ws.on("framereceived", (f) => (deletionSeen ||= f.payload.toString().includes("ItemDelete")))
    );
    await openLive(page);
    await expect.poll(() => held).toBeGreaterThan(0);

    await push([{ ItemDelete: { id, list_id: listId } }]);
    await expect.poll(() => deletionSeen).toBe(true);
    release();
    // The page stores its cursor after applying the answer. A later sync would hide the fault, so look at once.
    await page.waitForFunction((id) => localStorage.getItem("sync_cursors:v2")?.includes(id), listId);
    await page.waitForTimeout(300);
    expect(await page.locator(".summary-text").allTextContents()).toEqual(["Kept"]);
  });
});
