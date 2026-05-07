import { test, expect, navigateToList, addItem } from "../fixtures/base";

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
    await expect(items.nth(0).locator("label")).toHaveText("Item A");
    await expect(items.nth(1).locator("label")).toHaveText("Item B");
    await expect(items.nth(2).locator("label")).toHaveText("Item C");
    await snap("reorder-before");

    // Drag Item C (index 2) to the top (above Item A, index 0)
    const handleC = items.nth(2).locator("span.drag-handle");
    const handleA = items.nth(0).locator("span.drag-handle");
    await handleC.dragTo(handleA);

    await snap("reorder-after-drag");

    // After drag: C should be first, order should have changed
    // SortableJS reorders the DOM; wait a moment for Leptos to reconcile
    await page.waitForTimeout(500);

    const labels = await page.locator("li.item label").allTextContents();
    // C moved to position 0
    expect(labels[0]).toBe("Item C");
    expect(labels).toContain("Item A");
    expect(labels).toContain("Item B");
  });

});
