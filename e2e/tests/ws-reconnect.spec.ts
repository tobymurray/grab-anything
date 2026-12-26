import { test, expect, navigateToList, addItem, getState, apiCreateListWithToken, seedListWithToken, waitForApp } from "../fixtures/base";
import { v4 as uuidv4 } from "uuid";

const WS_CONNECTED_SELECTOR = '.todoapp[data-ws-state="connected"], .todoapp[data-ws-state="authenticated"]';
const WS_AUTH_SELECTOR = '.todoapp[data-ws-state="authenticated"]';

test.describe("WebSocket reconnection", () => {
  /**
   * These tests kill and restart the backend mid-test via the backendControl
   * fixture.  We use an API-created list + token so that HTTP sync has valid
   * credentials and mutations can actually reach the server after restart.
   *
   * Note: killing the backend does NOT trigger the browser's offline event
   * (that only fires when the OS reports no network).  We detect backend-down
   * via a timed wait after the kill rather than the offline banner.
   */

  test("items remain visible while backend is down", async ({
    page,
    backendControl,
    snap,
  }) => {
    await navigateToList(page, `WsReconnect-${Date.now()}`);
    await addItem(page, "Before outage");
    await snap("ws-reconnect-before-outage");

    // Kill the backend; wait briefly for WS to notice the disconnect
    await backendControl.stop();
    await page.waitForTimeout(2_000);

    // Item should still be visible from IndexedDB / in-memory state
    await expect(page.locator("li.item .summary-text", { hasText: "Before outage" })).toBeVisible();
    await snap("ws-reconnect-offline");

    await backendControl.start();
    // Wait for WS to reconnect (no token for this list so state reaches "connected", not "authenticated")
    await page.waitForSelector(WS_CONNECTED_SELECTOR, { timeout: 10_000 });
    // Item should still be visible after reconnect
    await expect(page.locator("li.item .summary-text", { hasText: "Before outage" })).toBeVisible();
    await snap("ws-reconnect-recovered");
  });

  test("mutations queued during outage sync when backend restarts", async ({
    page,
    context,
    backendControl,
    snap,
  }) => {
    const listId = uuidv4();
    const token = await apiCreateListWithToken(listId, `WsSync-${Date.now()}`);

    await page.goto("/");
    await waitForApp(page);
    await seedListWithToken(page, listId, "WsSync", token);
    await page.reload();
    await page.goto(`/list/${listId}`);
    await page.waitForSelector(WS_AUTH_SELECTOR, { timeout: 10_000 });

    // Create an item while online first (confirmed on server)
    await addItem(page, "Pre-outage item");
    await page.waitForTimeout(6_000); // let HTTP sync push it

    // Kill backend
    await backendControl.stop();
    await page.waitForTimeout(2_000); // let WS notice the disconnect

    // Create item while backend is down (queued in pending_mutations)
    await addItem(page, "During-outage item");
    await snap("ws-reconnect-offline-mutation");

    // Restart backend
    await backendControl.start();
    // Give HTTP sync a full cycle to push the queued mutation (5s interval)
    await page.waitForTimeout(8_000);

    // Both items should be on the server
    const { backendPort } = getState();
    const res = await fetch(`http://localhost:${backendPort}/api/items`, {
      headers: { Authorization: `Bearer ${token}` },
    });
    const items = (await res.json()) as Array<{ title: string }>;
    const titles = items.map((i) => i.title);
    expect(titles).toContain("Pre-outage item");
    expect(titles).toContain("During-outage item");
    await snap("ws-reconnect-synced");
  });
});
