import { test, expect, waitForApp, seedListWithToken, apiCreateListWithToken } from "../fixtures/base";
import { v4 as uuidv4 } from "uuid";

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
  const SYNC_TIMEOUT = 15_000; // WS broadcast < 1s; HTTP poll ≤ 5s + margin; extra for auth reconnect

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
    await page.waitForSelector(".todoapp", { state: "visible", timeout: 10_000 });
    // Give WS time to authenticate: first connect (empty tokens) + 1s backoff + reconnect with token
    await page.waitForTimeout(3_000);
  });

  test("item created in tab 1 appears in tab 2", async ({ page, context, snap }) => {
    const page2 = await context.newPage();
    await page2.goto(`/list/${listId}`);
    await page2.waitForSelector(".todoapp", { state: "visible", timeout: 10_000 });
    await page2.waitForTimeout(3_000); // let WS auth complete (first connect + 1s backoff + reconnect with token)

    // Create item in tab 1
    const input = page.locator('input[placeholder="Grab anything?"]');
    await input.fill("Synced item");
    await input.press("Enter");
    await expect(page.locator("li.item label", { hasText: "Synced item" })).toBeVisible({
      timeout: 3_000,
    });
    await snap("sync-tab1-created");

    // Should appear in tab 2
    await expect(page2.locator("li.item label", { hasText: "Synced item" })).toBeVisible({
      timeout: SYNC_TIMEOUT,
    });
    await snap("sync-tab2-received");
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
        position: 1.0,
      }),
    });

    const page2 = await context.newPage();
    await page2.goto(`/list/${listId}`);
    await page2.waitForSelector(".todoapp", { state: "visible", timeout: 10_000 });
    await page2.waitForTimeout(3_000); // let WS auth complete (first connect + 1s backoff + reconnect with token)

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
        position: 1.0,
      }),
    });

    const page2 = await context.newPage();
    await page2.goto(`/list/${listId}`);
    await page2.waitForSelector(".todoapp", { state: "visible", timeout: 10_000 });
    await page2.waitForTimeout(1_500);

    await expect(page.locator("li.item", { hasText: "Delete via tab 1" })).toBeVisible({
      timeout: SYNC_TIMEOUT,
    });
    await expect(page2.locator("li.item", { hasText: "Delete via tab 1" })).toBeVisible({
      timeout: SYNC_TIMEOUT,
    });

    // Delete in tab 1
    await page.locator("li.item", { hasText: "Delete via tab 1" }).locator("button.destroy").click();
    await snap("sync-deleted-tab1");

    // Should disappear from tab 2
    await expect(
      page2.locator("li.item", { hasText: "Delete via tab 1" })
    ).not.toBeVisible({ timeout: SYNC_TIMEOUT });
    await snap("sync-deleted-tab2");
    await page2.close();
  });
});
