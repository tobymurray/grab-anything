import { test, expect, navigateToList, addItem, dragToTop } from "../fixtures/base";

test.describe("Drag-and-drop reordering", () => {
  test.beforeEach(async ({ page }) => {
    await navigateToList(page, `Reorder-${Date.now()}`);
    // Add three items — they appear top-to-bottom in creation order
    await addItem(page, "Item A");
    await addItem(page, "Item B");
    await addItem(page, "Item C");
  });

  test("dragging an item changes its order", async ({ page, snap }) => {
    // Verify initial order: A, B, C
    const items = page.locator("li.item");
    await expect(items.nth(0).locator(".summary-text")).toHaveText("Item A");
    await expect(items.nth(1).locator(".summary-text")).toHaveText("Item B");
    await expect(items.nth(2).locator(".summary-text")).toHaveText("Item C");
    await snap("reorder-before");

    await dragToTop(page, "Item C");

    await snap("reorder-after-drag");

    // The drop is stored as a new position, so the order survives a reload.
    await expect(page.locator("li.item.sortable-ghost")).toHaveCount(0);
    await expect(items.locator(".summary-text")).toHaveText(["Item C", "Item A", "Item B"]);
    await page.reload();
    await expect(items.locator(".summary-text")).toHaveText(["Item C", "Item A", "Item B"]);
  });
});
