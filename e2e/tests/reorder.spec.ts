import type { Locator } from "@playwright/test";
import { test, expect, navigateToList, addItem } from "../fixtures/base";

async function centre(target: Locator): Promise<{ x: number; y: number }> {
  const box = await target.boundingBox();
  if (!box) throw new Error("drag handle is not visible");
  return { x: box.x + box.width / 2, y: box.y + box.height / 2 };
}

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

    // Drag Item C to the top in the steps a person would: SortableJS ignores dragover
    // events until it has set the drag up (one tick after dragstart), so a single jump
    // straight to the target, as dragTo() does, can drop before anything has moved.
    const handleC = await centre(items.nth(2).locator("span.drag-handle"));
    const handleA = await centre(items.nth(0).locator("span.drag-handle"));
    await page.mouse.move(handleC.x, handleC.y);
    await page.mouse.down();
    await page.mouse.move(handleC.x, handleC.y - 10, { steps: 5 });
    await expect(page.locator("li.item.sortable-ghost")).toHaveText(/Item C/);
    // SortableJS also ignores rows that are still animating out of the way, so keep the
    // pointer moving over the target until the row gets there.
    await expect(async () => {
      await page.mouse.move(handleA.x, handleA.y + 4);
      await page.mouse.move(handleA.x, handleA.y);
      await expect(items.nth(0).locator("label")).toHaveText("Item C", { timeout: 100 });
    }).toPass({ timeout: 5_000 });
    await page.mouse.up();

    await snap("reorder-after-drag");

    // The drop is stored as a new position, so the order survives a reload.
    await expect(page.locator("li.item.sortable-ghost")).toHaveCount(0);
    await expect(items.locator("label")).toHaveText(["Item C", "Item A", "Item B"]);
    await page.reload();
    await expect(items.locator("label")).toHaveText(["Item C", "Item A", "Item B"]);
  });
});
