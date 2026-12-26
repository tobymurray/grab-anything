import { test, expect, navigateToList, addItem, waitForApp } from "../fixtures/base";

test.describe("Two tabs of one browser", () => {
  // In WebKit, page.route does not see requests from a page a service worker controls.
  test.use({ serviceWorkers: "block" });

  test("a tab keeps its unsent list and item when another tab creates a list", async ({ page, context }) => {
    const other = await context.newPage();
    await other.goto("/");
    await waitForApp(other);

    await page.route("**/api/**", (route) => route.abort());
    const name = `Unsent-${Date.now()}`;
    await navigateToList(page, name);
    await addItem(page, "Unsent item");

    const synced = other.waitForResponse((r) => r.url().endsWith("/api/sync") && r.ok());
    const input = other.locator('input[placeholder="New list name..."]');
    await input.fill("Other list");
    await input.press("Enter");
    await synced;
    // The other tab writes to storage after the response, with nothing on screen to wait for.
    await other.waitForTimeout(1000);

    await page.reload();
    await expect(page.locator(".header h1")).toHaveText(name);
    await expect(page.locator("li.item .summary-text", { hasText: "Unsent item" })).toBeVisible();
  });
});
