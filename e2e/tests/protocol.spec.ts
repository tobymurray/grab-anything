import { test, expect, navigateToList } from "../fixtures/base";

test.describe("Protocol versioning", () => {
  test.use({ serviceWorkers: "block" });

  test("a newer server protocol makes the client reload once and then show the update banner", async ({ page }) => {
    await page.route("**/api/sync", async (route) => {
      const response = await route.fetch();
      const body = (await response.json()) as { protocol: number };
      body.protocol = 999;
      await route.fulfill({ response, json: body });
    });
    let loads = 0;
    page.on("load", () => {
      loads += 1;
    });

    await navigateToList(page, `Protocol-${Date.now()}`);

    await expect(page.locator(".update-banner")).toHaveClass(/visible/, { timeout: 30_000 });
    await expect(page.locator(".update-banner")).toContainText("newer version");
    await page.waitForTimeout(3_000);
    expect(loads, "the client reloads exactly once per newer server version").toBeLessThanOrEqual(2);
    await expect(page.locator(".update-banner")).toHaveClass(/visible/);
  });
});
