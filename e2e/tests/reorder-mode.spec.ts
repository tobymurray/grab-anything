import { test, expect, navigateToList, addItem } from "../fixtures/base";

/**
 * Accessible reorder mode: an explicit "Reorder" button in the list header
 * switches every row to show "Move up" / "Move down" buttons, hides the
 * new-item form and the delete buttons, disables the checkboxes, and announces
 * each move through a polite live region. Focus must remain on the moved
 * item's button so a keyboard user can keep pressing Enter.
 */
test.describe("Reorder mode (keyboard)", () => {
  test.beforeEach(async ({ page }) => {
    await navigateToList(page, `ReorderMode-${Date.now()}`);
    await addItem(page, "Item A");
    await addItem(page, "Item B");
    await addItem(page, "Item C");
  });

  test("Reorder button toggles mode and swaps row controls", async ({ page }) => {
    const toggle = page.locator("button.reorder-toggle");
    await expect(toggle).toHaveText("Reorder");
    await expect(toggle).toHaveAttribute("aria-pressed", "false");

    // Normal mode: delete buttons present (opacity-hidden until hover), no move buttons.
    await expect(page.locator("button.destroy")).toHaveCount(3);
    await expect(page.locator("button.move-up")).toHaveCount(0);

    await toggle.click();

    await expect(toggle).toHaveText("Done");
    await expect(toggle).toHaveAttribute("aria-pressed", "true");
    await expect(page.locator(".todoapp")).toHaveClass(/reordering/);
    await expect(page.locator(".reorder-live")).toContainText("Reorder mode on");

    // Rows show only reorder-relevant content.
    await expect(page.locator("button.destroy")).toHaveCount(0);
    await expect(page.locator("button.move-up")).toHaveCount(3);
    await expect(page.locator("button.move-down")).toHaveCount(3);
    await expect(page.locator('input[placeholder="Grab anything?"]')).toBeHidden();
    for (let i = 0; i < 3; i++) {
      await expect(page.locator("li.item input.toggle").nth(i)).toBeDisabled();
    }

    // Boundary buttons are disabled; the rest are enabled.
    const rows = page.locator("li.item");
    await expect(rows.nth(0).locator("button.move-up")).toBeDisabled();
    await expect(rows.nth(0).locator("button.move-down")).toBeEnabled();
    await expect(rows.nth(2).locator("button.move-down")).toBeDisabled();
    await expect(rows.nth(2).locator("button.move-up")).toBeEnabled();

    // Accessible names carry the item title.
    await expect(rows.nth(0).locator("button.move-down")).toHaveAttribute(
      "aria-label",
      "Move Item A down"
    );
    await expect(rows.nth(1).locator("button.move-up")).toHaveAttribute(
      "aria-label",
      "Move Item B up"
    );

    // Filters footer stays available.
    await expect(page.locator(".filters")).toBeVisible();
  });

  test("moving an item down with the keyboard reorders, keeps focus and announces", async ({
    page,
    snap,
  }) => {
    await page.locator("button.reorder-toggle").click();
    await expect(page.locator("button.reorder-toggle")).toHaveText("Done");

    const rows = page.locator("li.item");
    await expect(rows.nth(0).locator("label")).toHaveText("Item A");

    // Put focus on the first row's "Move down" button. (Tabbing there would be
    // the natural path, but WebKit skips <button>s on Tab unless the OS-level
    // "press Tab to highlight each item" setting is on, so the test focuses
    // the control directly and drives it with the keyboard from there.)
    // The first row's "Move up" is disabled, so "Move down" is its first control.
    await expect(rows.nth(0).locator("button.move-up")).toBeDisabled();
    await rows.nth(0).locator("button.move-down").focus();
    await expect(rows.nth(0).locator("button.move-down")).toBeFocused();

    await page.keyboard.press("Enter");

    // Order: B, A, C
    await expect(rows.nth(0).locator("label")).toHaveText("Item B");
    await expect(rows.nth(1).locator("label")).toHaveText("Item A");
    await expect(rows.nth(2).locator("label")).toHaveText("Item C");
    await snap("reorder-mode-after-move-down");

    // Focus stays on the moved item's "Move down" button (now in row 2).
    const movedDown = page.locator('li.item', { hasText: "Item A" }).locator("button.move-down");
    await expect(movedDown).toBeFocused();
    await expect(page.locator(":focus")).toHaveAttribute("aria-label", "Move Item A down");

    // Live region announced the move.
    await expect(page.locator(".reorder-live")).toHaveText("Item A moved to position 2 of 3");

    // Press Enter again: A goes to the bottom, its "Move down" becomes disabled,
    // so focus falls back to its "Move up" button.
    await page.keyboard.press("Enter");
    await expect(rows.nth(2).locator("label")).toHaveText("Item A");
    await expect(page.locator(".reorder-live")).toHaveText("Item A moved to position 3 of 3");
    await expect(rows.nth(2).locator("button.move-down")).toBeDisabled();
    await expect(page.locator(":focus")).toHaveAttribute("aria-label", "Move Item A up");

    // Move it back up once via keyboard.
    await page.keyboard.press("Enter");
    await expect(rows.nth(1).locator("label")).toHaveText("Item A");
    await expect(page.locator(".reorder-live")).toHaveText("Item A moved to position 2 of 3");
    await expect(page.locator(":focus")).toHaveAttribute("aria-label", "Move Item A up");
  });

  test("Done leaves reorder mode and restores delete buttons and the form", async ({
    page,
  }) => {
    const toggle = page.locator("button.reorder-toggle");
    await toggle.click();
    await expect(toggle).toHaveText("Done");
    await expect(page.locator("button.destroy")).toHaveCount(0);

    await toggle.click();

    await expect(toggle).toHaveText("Reorder");
    await expect(toggle).toHaveAttribute("aria-pressed", "false");
    await expect(page.locator(".todoapp")).not.toHaveClass(/reordering/);
    await expect(page.locator(".reorder-live")).toHaveText("Reorder mode off.");

    // Delete buttons are back in the DOM (they are opacity:0 until hover/focus,
    // so assert on attachment + accessible name, then reveal via hover).
    const destroy = page.locator("button.destroy");
    await expect(destroy).toHaveCount(3);
    await expect(destroy.first()).toHaveAttribute("aria-label", "Delete Item A");
    await page.locator("li.item").first().hover();
    await expect(destroy.first()).toBeVisible();

    await expect(page.locator("button.move-up")).toHaveCount(0);
    await expect(page.locator('input[placeholder="Grab anything?"]')).toBeVisible();
    for (let i = 0; i < 3; i++) {
      await expect(page.locator("li.item input.toggle").nth(i)).toBeEnabled();
    }
  });
});
