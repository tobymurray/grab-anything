import { test, expect, waitForApp, seedListWithToken, apiCreateListWithToken } from "../fixtures/base";
import { v4 as uuidv4 } from "uuid";

const WS_AUTH_SELECTOR = '.todoapp[data-ws-state="authenticated"]';
const WS_AUTH_TIMEOUT = 10_000;

/**
 * Multi-tab sync tests.
 *
 * The frontend's list-creation bootstrap path is currently broken (it tries
 * to create a token before the list exists on the server). To test real
 * WebSocket broadcast sync, we create the list + token via the API directly,
 * seed IndexedDB in both tabs, then reload so the frontend picks up the token.
 * This exercises the same WS auth → broadcast → apply path that would run in
 * production once the frontend bootstrap is fixed.
 */
test.describe("Multi-Tab Sync (WebSocket broadcast)", () => {
  let listId: string;
  let token: string;
  const SYNC_TIMEOUT = 15_000; // WS broadcast < 1s; HTTP poll ≤ 5s + margin

  test.beforeEach(async ({ page, context }) => {
    listId = uuidv4();
    const listName = `Sync-${Date.now()}`;
    token = await apiCreateListWithToken(listId, listName);

    // Seed page (tab 1)
    await page.goto("/");
    await waitForApp(page);
    await seedListWithToken(page, listId, listName, token);
    // Reload so the app picks up token from IndexedDB and reconnects WS
    await page.reload();
    await page.waitForSelector(".todoapp,  .dashboard", { state: "visible", timeout: 10_000 });
    // Navigate to the list
    await page.goto(`/list/${listId}`);
    // Wait for WS to authenticate (first connect has empty tokens; reconnects after IndexedDB loads)
    await page.waitForSelector(WS_AUTH_SELECTOR, { timeout: WS_AUTH_TIMEOUT });
  });

  test("item created in tab 1 appears in tab 2", async ({ page, context, snap }) => {
    const page2 = await context.newPage();
    await page2.goto(`/list/${listId}`);
    await page2.waitForSelector(WS_AUTH_SELECTOR, { timeout: WS_AUTH_TIMEOUT });

    // Create item in tab 1
    const input = page.locator('input[placeholder="Grab anything?"]');
    await input.fill("Synced item");
    await input.press("Enter");
    await expect(page.locator("li.item .summary-text", { hasText: "Synced item" })).toBeVisible({
      timeout: 3_000,
    });
    await snap("sync-tab1-created");

    // Should appear in tab 2
    await expect(page2.locator("li.item .summary-text", { hasText: "Synced item" })).toBeVisible({
      timeout: SYNC_TIMEOUT,
    });
    await snap("sync-tab2-received");
    await page2.close();
  });

  test("list renamed in tab 1 is renamed on tab 2's dashboard", async ({ page, context }) => {
    const page2 = await context.newPage();
    await page2.goto("/");
    const card = page2.locator(".list-card", { has: page2.locator(`a[href="/list/${listId}"]`) });
    await expect(card).toBeVisible();

    await page.locator(".rename-list").click();
    await page.locator("input.rename-input").fill("Renamed list");
    await page.keyboard.press("Enter");

    await expect(card.locator("h3")).toHaveText("Renamed list", { timeout: SYNC_TIMEOUT });
    await page2.close();
  });

  test("item completed in tab 1 reflects in tab 2", async ({ page, context, snap }) => {
    // Seed one item via API so both tabs start with it
    await fetch(`http://localhost:${(await import("../fixtures/base")).getState().backendPort}/api/items`, {
      method: "POST",
      headers: { "Content-Type": "application/json", Authorization: `Bearer ${token}` },
      body: JSON.stringify({
        id: uuidv4(),
        list_id: listId,
        title: "Complete via tab 1",
        completed: false,
        position: "a0",
      }),
    });

    const page2 = await context.newPage();
    await page2.goto(`/list/${listId}`);
    await page2.waitForSelector(WS_AUTH_SELECTOR, { timeout: WS_AUTH_TIMEOUT });

    // Switch both tabs to All filter so completed items remain visible
    await page.locator("ul.filters a", { hasText: "All" }).click();
    await page2.locator("ul.filters a", { hasText: "All" }).click();

    // Both tabs should see the item (from HTTP sync on load)
    await expect(page.locator("li.item", { hasText: "Complete via tab 1" })).toBeVisible({
      timeout: SYNC_TIMEOUT,
    });
    await expect(page2.locator("li.item", { hasText: "Complete via tab 1" })).toBeVisible({
      timeout: SYNC_TIMEOUT,
    });

    // Complete in tab 1 — use .click() (not .check()) so Playwright doesn't
    // retry after the item disappears from the Active-mode filtered view
    await page.locator("li.item", { hasText: "Complete via tab 1" }).locator("input.toggle").click();
    await snap("sync-completed-tab1");

    // Should be completed in tab 2 (checked via All filter so item stays visible)
    await expect(
      page2.locator("li.item.completed", { hasText: "Complete via tab 1" })
    ).toBeVisible({ timeout: SYNC_TIMEOUT });
    await snap("sync-completed-tab2");
    await page2.close();
  });

  test("item deleted in tab 1 disappears from tab 2", async ({ page, context, snap }) => {
    // Seed an item via API
    await fetch(`http://localhost:${(await import("../fixtures/base")).getState().backendPort}/api/items`, {
      method: "POST",
      headers: { "Content-Type": "application/json", Authorization: `Bearer ${token}` },
      body: JSON.stringify({
        id: uuidv4(),
        list_id: listId,
        title: "Delete via tab 1",
        completed: false,
        position: "a0",
      }),
    });

    const page2 = await context.newPage();
    await page2.goto(`/list/${listId}`);
    await page2.waitForSelector(WS_AUTH_SELECTOR, { timeout: WS_AUTH_TIMEOUT });

    await expect(page.locator("li.item", { hasText: "Delete via tab 1" })).toBeVisible({
      timeout: SYNC_TIMEOUT,
    });
    await expect(page2.locator("li.item", { hasText: "Delete via tab 1" })).toBeVisible({
      timeout: SYNC_TIMEOUT,
    });

    // Delete in tab 1
    const doomed = page.locator("li.item", { hasText: "Delete via tab 1" });
    await doomed.locator("button.summary").click();
    await doomed.locator("button.delete-item").click();
    await snap("sync-deleted-tab1");

    // Should disappear from tab 2
    await expect(
      page2.locator("li.item", { hasText: "Delete via tab 1" })
    ).not.toBeVisible({ timeout: SYNC_TIMEOUT });
    await snap("sync-deleted-tab2");
    await page2.close();
  });
});
