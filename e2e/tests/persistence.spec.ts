import { test, expect, navigateToList, addItem } from "../fixtures/base";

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
