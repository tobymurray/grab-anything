import { test, expect, navigateToList, addItem, backendUrl, getState, getTokenForList, apiCreateListWithToken, seedListWithToken, waitForApp } from "../fixtures/base";
import { v4 as uuidv4 } from "uuid";

test.describe("Offline behavior", () => {
  test("offline banner is hidden when online", async ({ page }) => {
    await navigateToList(page, `OfflineBanner-${Date.now()}`);
    // Banner exists but should not have the 'visible' class
    await expect(page.locator("div.offline-banner")).not.toHaveClass(/visible/);
  });

  test("offline banner appears when network is cut", async ({ page, snap }) => {
    await navigateToList(page, `OfflineCut-${Date.now()}`);
    await page.context().setOffline(true);
    // Banner should become visible once the WS notices the disconnect
    await expect(page.locator("div.offline-banner")).toHaveClass(/visible/, { timeout: 15_000 });
    await snap("offline-banner-visible");
    await page.context().setOffline(false);
  });

  test("item created offline appears in UI immediately", async ({ page, snap }) => {
    await navigateToList(page, `OfflineCreate-${Date.now()}`);
    await page.context().setOffline(true);
    await expect(page.locator("div.offline-banner")).toHaveClass(/visible/, { timeout: 15_000 });

    // Create item while offline — should appear without a server round-trip
    const input = page.locator('input[placeholder="Grab anything?"]');
    await input.fill("Offline item");
    await input.press("Enter");

    await expect(page.locator("li.item .summary-text", { hasText: "Offline item" })).toBeVisible({
      timeout: 3_000,
    });
    await snap("offline-item-created");
    await page.context().setOffline(false);
  });

  test("offline items sync to server when reconnected", async ({ page, snap }) => {
    // Use API-created list+token so HTTP sync has auth credentials
    const listId = uuidv4();
    const token = await apiCreateListWithToken(listId, `OfflineSync-${Date.now()}`);

    await page.goto("/");
    await waitForApp(page);
    await seedListWithToken(page, listId, `OfflineSync`, token);
    await page.reload();
    await page.goto(`/list/${listId}`);
    await page.waitForSelector(".todoapp", { state: "visible", timeout: 10_000 });
    await page.waitForTimeout(1_500);

    // Go offline and create item
    await page.context().setOffline(true);
    await expect(page.locator("div.offline-banner")).toHaveClass(/visible/, { timeout: 15_000 });
    await addItem(page, "Queued item");
    await snap("offline-sync-queued");

    // Go online — HTTP sync should pick it up within 6s (5s interval + margin)
    await page.context().setOffline(false);
    await expect(page.locator("div.offline-banner")).not.toHaveClass(/visible/, {
      timeout: 10_000,
    });

    // Wait for sync cycle
    await page.waitForTimeout(7_000);

    // Verify via API
    const { backendPort } = getState();
    const res = await fetch(`http://localhost:${backendPort}/api/items`, {
      headers: { Authorization: `Bearer ${token}` },
    });
    const items = (await res.json()) as Array<{ title: string }>;
    const found = items.some((i) => i.title === "Queued item");
    expect(found, `"Queued item" not found in server items: ${JSON.stringify(items)}`).toBe(true);
    await snap("offline-sync-resolved");
  });
});

test.describe("Something in front of the server answers instead of it", () => {
  // In WebKit, page.route does not see requests from a page a service worker controls.
  test.use({ serviceWorkers: "block" });

  test("its 404 does not make the device drop a list", async ({ page }) => {
    const listId = await navigateToList(page, "Kept");
    await addItem(page, "Milk");
    await expect.poll(() => getTokenForList(page, listId)).not.toBeNull();

    await page.route("**/api/sync", (route) =>
      route.fulfill({ status: 404, contentType: "text/html", body: "<h1>404 Not Found</h1>" })
    );
    const answered = page.waitForResponse((r) => r.url().endsWith("/api/sync") && r.status() === 404);
    await page.reload();
    await answered;
    // Dropping the list would follow the answer, with nothing on screen to wait for.
    await page.waitForTimeout(1_000);
    await expect(page.locator("li.item .summary-text")).toHaveText(["Milk"]);
    expect(await getTokenForList(page, listId)).not.toBeNull();
  });

  test("its answers do not make the device give up a new list or its items", async ({ page }) => {
    const answer = (status: number) => ({
      status,
      headers: { "access-control-allow-origin": "*" },
      contentType: "text/html",
      body: "<h1>Something else</h1>",
    });
    // Otherwise the changes could arrive over the live connection.
    await page.routeWebSocket("**/api/ws", (ws) => void ws.close());
    await page.route("**/api/lists", (route) => route.fulfill(answer(200)));
    const listId = await navigateToList(page, "Kept");
    await addItem(page, "Milk");
    // The second attempt shows that the first was not taken for a registration.
    const registering = () => page.waitForResponse((r) => r.url().endsWith("/api/lists"), { timeout: 15_000 });
    await registering();
    await registering();
    expect(await getTokenForList(page, listId)).toBeNull();

    await page.unroute("**/api/lists");
    await page.route("**/api/sync", (route) => route.fulfill(answer(400)));
    const refused = () => page.waitForResponse((r) => r.url().endsWith("/api/sync"), { timeout: 15_000 });
    await refused();
    await refused();
    await expect(page.locator(".error-banner")).not.toHaveClass(/visible/);

    await page.reload();
    await page.unroute("**/api/sync");
    const token = await getTokenForList(page, listId);
    const titles = async () => {
      const response = await fetch(backendUrl("items"), { headers: { Authorization: `Bearer ${token}` } });
      return ((await response.json()) as Array<{ title: string }>).map((i) => i.title);
    };
    await expect.poll(titles, { timeout: 15_000 }).toEqual(["Milk"]);
  });
});
