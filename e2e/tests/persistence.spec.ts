import { v4 as uuidv4 } from "uuid";
import type { Page } from "@playwright/test";
import { test, expect, navigateToList, addItem, apiCreateListWithToken, backendUrl, waitForApp } from "../fixtures/base";

/**
 * Items are persisted individually to IndexedDB and survive page reload.
 * Lists are NOT individually persisted (known gap — ListAdd mutations don't
 * write to the IndexedDB 'lists' store directly). So these tests reload by
 * navigating directly to the known /list/:id URL rather than going through
 * the dashboard.
 */
test.describe("Persistence (IndexedDB)", () => {
  test("items persist after page reload", async ({ page, snap }) => {
    const listId = await navigateToList(page, `Persist-${Date.now()}`);
    await addItem(page, "Survive reload 1");
    await addItem(page, "Survive reload 2");
    await snap("persistence-before-reload");

    await page.reload();
    await page.waitForSelector(".todoapp", { state: "visible", timeout: 10_000 });
    await snap("persistence-after-reload");

    await expect(page.locator("li.item .summary-text", { hasText: "Survive reload 1" })).toBeVisible({
      timeout: 5_000,
    });
    await expect(page.locator("li.item .summary-text", { hasText: "Survive reload 2" })).toBeVisible({
      timeout: 5_000,
    });
    // URL should still be on the same list
    expect(page.url()).toContain(listId);
  });

  test("completed state persists after reload", async ({ page, snap }) => {
    await navigateToList(page, `PersistComplete-${Date.now()}`);
    await addItem(page, "Mark me done");
    // Switch to All so the item stays visible after completing
    await page.locator("ul.filters a", { hasText: "All" }).click();
    await page.locator("li.item", { hasText: "Mark me done" }).locator("input.toggle").click();
    await expect(page.locator("li.item", { hasText: "Mark me done" })).toHaveClass(/completed/);
    await snap("persistence-completed-before-reload");

    await page.reload();
    await page.waitForSelector(".todoapp", { state: "visible", timeout: 10_000 });
    // Switch to All after reload (default is Active, completed items are hidden)
    await page.locator("ul.filters a", { hasText: "All" }).click();
    await snap("persistence-completed-after-reload");

    // Item should still be completed
    await expect(page.locator("li.item", { hasText: "Mark me done" })).toHaveClass(/completed/, {
      timeout: 5_000,
    });
  });

  test("item title edits persist after reload", async ({ page }) => {
    await navigateToList(page, `PersistEdit-${Date.now()}`);
    await addItem(page, "Edit me");
    // Use .first() so the locator stays valid after the title changes
    const item = page.locator("li.item").first();
    await item.locator("button.summary").click();
    await item.locator("input.edit-title").fill("Edited title");
    await item.locator("input.edit-title").press("Enter");
    await expect(item.locator(".summary-text")).toHaveText("Edited title");

    await page.reload();
    await page.waitForSelector(".todoapp", { state: "visible", timeout: 10_000 });
    await expect(page.locator("li.item .summary-text", { hasText: "Edited title" })).toBeVisible({
      timeout: 5_000,
    });
  });
});

test("a browser holding an older schema starts empty and can use share links again", async ({ page }) => {
  const listId = uuidv4();
  const token = await apiCreateListWithToken(listId, "Old list");
  // A page of the same origin without the app, which would open the database itself.
  await page.route("**/blank", (route) => route.fulfill({ contentType: "text/html", body: "" }));
  await page.goto("/blank");
  await page.evaluate(
    async ({ listId, token }) => {
      const list = { id: listId, name: "Old list", position: "a0", is_default: false, created_at: 1, updated_at: 1 };
      localStorage.setItem("pending_mutations_journal:v1", JSON.stringify([{ ListAdd: list }]));
      await new Promise<void>((resolve, reject) => {
        const open = indexedDB.open("database", 6);
        open.onupgradeneeded = () => {
          const db = open.result;
          db.createObjectStore("store", { keyPath: "id" });
          db.createObjectStore("pending_mutations");
          db.createObjectStore("lists", { keyPath: "id" }).put(list);
          const tokens = db.createObjectStore("tokens", { keyPath: "list_id" });
          tokens.put({ list_id: listId, token, permission: "write", created_at: 1 });
        };
        open.onsuccess = () => (open.result.close(), resolve());
        open.onerror = () => reject(open.error);
      });
    },
    { listId, token }
  );

  await page.goto("/");
  await waitForApp(page);
  // Long enough for the stored state to load and a sync round to run.
  await page.waitForTimeout(3_000);
  await expect(page.locator(".list-card")).toHaveCount(0);

  await page.goto(`/join#${token}`);
  await page.locator("button.join-accept").click({ timeout: 15_000 });
  await expect(page.locator(".header h1")).toHaveText("Old list", { timeout: 15_000 });
  await addItem(page, "Still works");
  await page.reload();
  await expect(page.locator("li.item .summary-text", { hasText: "Still works" })).toBeVisible({ timeout: 10_000 });
});

test("closing the page while a list is being stored does not hide its items afterwards", async ({ browser }) => {
  const listId = uuidv4();
  const token = await apiCreateListWithToken(listId, "Interrupted");
  const milk = { id: uuidv4(), list_id: listId, title: "Milk", completed: false, position: "a0", updated_at: 1000 };
  const added = await fetch(backendUrl("sync"), {
    method: "POST",
    headers: { "Content-Type": "application/json", Authorization: `Bearer ${token}` },
    body: JSON.stringify({ mutations: [{ ItemAdd: milk }], since: null, protocol: 3 }),
  });
  expect(added.status).toBe(200);

  const context = await browser.newContext();
  const page = await context.newPage();
  // Stands in for the page closing: from the first item on, nothing more is stored in IndexedDB.
  await page.addInitScript(() => {
    if (sessionStorage.getItem("reopened")) return;
    let closed = false;
    const put = IDBObjectStore.prototype.put;
    IDBObjectStore.prototype.put = function (...args: Parameters<typeof put>) {
      closed ||= this.name === "store";
      if (closed) document.documentElement.dataset.closed = "";
      if (closed) throw new DOMException("closed", "AbortError");
      return put.apply(this, args);
    };
  });
  await page.goto(`/join#${token}`);
  await page.locator("button.join-accept").click();
  const titles = page.locator("li.item .summary-text");
  await expect(titles).toHaveText(["Milk"], { timeout: 15_000 });
  await expect(page.locator("html[data-closed]")).toBeAttached();

  await page.evaluate(() => sessionStorage.setItem("reopened", "1"));
  await page.goto(`/list/${listId}`);
  await expect(titles).toHaveText(["Milk"], { timeout: 15_000 });
  await context.close();
});

test.describe("The disk is full", () => {
  // In WebKit, page.route does not see requests from a page a service worker controls.
  test.use({ serviceWorkers: "block" });

  // A browser may only notice that when it commits, after every request has succeeded.
  test.beforeEach(async ({ page }) => {
    await page.addInitScript(() => {
      const put = IDBObjectStore.prototype.put;
      IDBObjectStore.prototype.put = function (...args: Parameters<typeof put>) {
        const request = put.apply(this, args);
        if (this.name !== "store" || !sessionStorage.getItem("full")) return request;
        const items = this;
        const undo = () => {
          items.count().onsuccess = () => {
            document.documentElement.dataset.full = "";
            items.transaction.abort();
          };
        };
        // Runs after the app's own handler, which it sets once `put` has returned.
        queueMicrotask(() => request.addEventListener("success", undo));
        return request;
      };
    });
  });

  const titles = (page: Page) => page.locator("li.item .summary-text");

  async function fillDisk(page: Page) {
    // The writes for what is already on screen come first.
    await page.waitForTimeout(2_000);
    await page.evaluate(() => sessionStorage.setItem("full", "1"));
  }

  async function reopen(page: Page) {
    await expect(page.locator("html[data-full]")).toBeAttached();
    // What follows a failed write, on the device and from the server, leaves nothing on screen.
    await page.waitForTimeout(1_000);
    await page.evaluate(() => sessionStorage.removeItem("full"));
    await page.reload();
  }

  test("someone else's item that could not be stored is fetched again", async ({ page }) => {
    const listId = uuidv4();
    const token = await apiCreateListWithToken(listId, "Shared");
    const add = async (title: string, position: string) => {
      const item = { id: uuidv4(), list_id: listId, title, completed: false, position, updated_at: 1000 };
      const response = await fetch(backendUrl("sync"), {
        method: "POST",
        headers: { "Content-Type": "application/json", Authorization: `Bearer ${token}` },
        body: JSON.stringify({ mutations: [{ ItemAdd: item }], since: null, protocol: 3 }),
      });
      expect(response.status).toBe(200);
    };
    await add("Milk", "a0");
    await page.goto(`/join#${token}`);
    await page.locator("button.join-accept").click();
    await expect(titles(page)).toHaveText(["Milk"], { timeout: 15_000 });

    await fillDisk(page);
    await add("Bread", "a1");
    await expect(titles(page)).toHaveText(["Milk", "Bread"]);
    await reopen(page);
    await expect(titles(page)).toHaveText(["Milk", "Bread"], { timeout: 10_000 });
  });

  test("an item that was sent but could not be stored is there when reopened offline", async ({ page }) => {
    await navigateToList(page, "Mine");
    await addItem(page, "Milk");
    await fillDisk(page);
    await addItem(page, "Bread");
    await page.route("**/api/**", (route) => route.abort());
    await reopen(page);
    await expect(titles(page)).toHaveText(["Milk", "Bread"], { timeout: 10_000 });
  });
});
