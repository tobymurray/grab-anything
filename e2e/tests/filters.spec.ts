import { test, expect, navigateToList, addItem } from "../fixtures/base";

test.describe("Filters", () => {
  test.beforeEach(async ({ page }) => {
    await navigateToList(page, `Filters-${Date.now()}`);
    // Set up 4 items: 2 active, 2 completed
    await addItem(page, "Active 1");
    await addItem(page, "Active 2");
    await addItem(page, "Done 1");
    await addItem(page, "Done 2");
    // Complete the last two — use .click() (not .check()) so Playwright doesn't
    // retry after the item disappears from the Active-mode filtered view
    await page.locator("li.item", { hasText: "Done 1" }).locator("input.toggle").click();
    await page.locator("li.item", { hasText: "Done 2" }).locator("input.toggle").click();
  });

  test("All filter shows all 4 items", async ({ page, snap }) => {
    await page.locator("ul.filters a", { hasText: "All" }).click();
    await expect(page.locator("li.item")).toHaveCount(4);
    await snap("filters-all");
  });

  test("Active filter shows only incomplete items", async ({ page, snap }) => {
    await page.locator("ul.filters a", { hasText: "Active" }).click();
    await expect(page.locator("li.item")).toHaveCount(2);
    await expect(page.locator("li.item .summary-text", { hasText: "Active 1" })).toBeVisible();
    await expect(page.locator("li.item .summary-text", { hasText: "Active 2" })).toBeVisible();
    await expect(page.locator("li.item .summary-text", { hasText: "Done 1" })).not.toBeVisible();
    await snap("filters-active");
  });

  test("Completed filter shows only done items", async ({ page, snap }) => {
    await page.locator("ul.filters a", { hasText: "Completed" }).click();
    await expect(page.locator("li.item")).toHaveCount(2);
    await expect(page.locator("li.item .summary-text", { hasText: "Done 1" })).toBeVisible();
    await expect(page.locator("li.item .summary-text", { hasText: "Done 2" })).toBeVisible();
    await expect(page.locator("li.item .summary-text", { hasText: "Active 1" })).not.toBeVisible();
    await snap("filters-completed");
  });

  test("completing an item in Active view removes it immediately", async ({ page }) => {
    await page.locator("ul.filters a", { hasText: "Active" }).click();
    await expect(page.locator("li.item")).toHaveCount(2);
    // Complete one of the active items
    await page.locator("li.item", { hasText: "Active 1" }).locator("input.toggle").click();
    // Should now show only 1 active
    await expect(page.locator("li.item")).toHaveCount(1);
    await expect(page.locator("li.item .summary-text", { hasText: "Active 2" })).toBeVisible();
  });

  test("uncompleting an item in Completed view removes it immediately", async ({ page }) => {
    await page.locator("ul.filters a", { hasText: "Completed" }).click();
    await expect(page.locator("li.item")).toHaveCount(2);
    // Uncheck one completed item
    await page.locator("li.item", { hasText: "Done 1" }).locator("input.toggle").click();
    // Should now show only 1 completed
    await expect(page.locator("li.item")).toHaveCount(1);
    await expect(page.locator("li.item .summary-text", { hasText: "Done 2" })).toBeVisible();
  });

  test("filter selection is highlighted", async ({ page }) => {
    await page.locator("ul.filters a", { hasText: "Active" }).click();
    await expect(page.locator("ul.filters a", { hasText: "Active" })).toHaveClass(/selected/);
    await expect(page.locator("ul.filters a", { hasText: "All" })).not.toHaveClass(/selected/);

    await page.locator("ul.filters a", { hasText: "Completed" }).click();
    await expect(page.locator("ul.filters a", { hasText: "Completed" })).toHaveClass(/selected/);
    await expect(page.locator("ul.filters a", { hasText: "Active" })).not.toHaveClass(/selected/);
  });
});
