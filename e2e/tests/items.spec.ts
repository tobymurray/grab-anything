import { test, expect, waitForApp, navigateToList, addItem } from "../fixtures/base";

test.describe("Item List View — CRUD", () => {
  let listId: string;

  test.beforeEach(async ({ page }) => {
    listId = await navigateToList(page, `Items-${Date.now()}`);
  });

  test("renders list header and input", async ({ page, snap }) => {
    await expect(page.locator("header.header h1")).toBeVisible();
    await expect(page.locator('input[placeholder="Grab anything?"]')).toBeVisible();
    await snap("items-initial");
  });

  test("create item via Enter key", async ({ page, snap }) => {
    await addItem(page, "Buy milk");
    await snap("items-after-create");
    await expect(page.locator("li.item")).toHaveCount(1);
  });

  test("create multiple items in sequence", async ({ page, snap }) => {
    await addItem(page, "First item");
    await addItem(page, "Second item");
    await addItem(page, "Third item");
    await expect(page.locator("li.item")).toHaveCount(3);
    await snap("items-multiple");
  });

  test("complete item via checkbox", async ({ page, snap }) => {
    await addItem(page, "Complete me");
    // Switch to All mode so completed item stays visible after clicking
    await page.locator("ul.filters a", { hasText: "All" }).click();
    const item = page.locator("li.item", { hasText: "Complete me" });
    await item.locator("input.toggle").click();
    await expect(item).toHaveClass(/completed/);
    await snap("items-completed");
  });

  test("uncomplete item by unchecking", async ({ page, snap }) => {
    await addItem(page, "Toggle me");
    await page.locator("ul.filters a", { hasText: "All" }).click();
    const item = page.locator("li.item", { hasText: "Toggle me" });
    await item.locator("input.toggle").click();
    await expect(item).toHaveClass(/completed/);
    await item.locator("input.toggle").click();
    await expect(item).not.toHaveClass(/completed/);
    await snap("items-uncompleted");
  });

  test("edit item title via double-click then Enter", async ({ page, snap }) => {
    await addItem(page, "Old title");
    // Use .first() so the locator stays valid after the title changes
    const item = page.locator("li.item").first();
    await item.locator("label").dblclick();
    await expect(item).toHaveClass(/editing/);
    await snap("items-editing");

    const editInput = item.locator("input.edit");
    await editInput.fill("New title");
    await editInput.press("Enter");

    await expect(item).not.toHaveClass(/editing/);
    await expect(item.locator("label")).toHaveText("New title");
    await snap("items-after-edit");
  });

  test("edit item title with the keyboard only", async ({ page }) => {
    await addItem(page, "Old title");
    const item = page.locator("li.item").first();
    const editButton = item.getByRole("button", { name: "Edit Old title" });
    await editButton.focus();
    await page.keyboard.press("Enter");

    const editInput = item.locator("input.edit");
    await expect(editInput).toBeFocused();
    // The text starts selected, so typing replaces it.
    await page.keyboard.type("New title");
    await page.keyboard.press("Enter");

    await expect(editInput).toHaveCount(0);
    await expect(item.locator("label")).toHaveText("New title");
    await expect(item.getByRole("button", { name: "Edit New title" })).toBeFocused();
  });

  test("leaving the edit box saves", async ({ page }) => {
    await addItem(page, "Old title");
    const item = page.locator("li.item").first();
    await item.hover();
    await item.locator(".edit-title").click();
    await item.locator("input.edit").fill("New title");
    await page.locator('input[placeholder="Grab anything?"]').click();
    await expect(item).not.toHaveClass(/editing/);
    await expect(item.locator("label")).toHaveText("New title");
  });

  test("rename the list, and keep the new name after a reload", async ({ page, snap }) => {
    await page.locator(".rename-list").focus();
    await page.keyboard.press("Enter");
    const input = page.locator("input.rename-input");
    await expect(input).toBeFocused();
    await snap("list-renaming");
    await page.keyboard.type("Weekend shop");
    await page.keyboard.press("Enter");
    await expect(page.locator("h1")).toHaveText("Weekend shop");
    await expect(page.locator(".rename-list")).toBeFocused();

    await page.reload();
    await expect(page.locator("h1")).toHaveText("Weekend shop");
    await page.getByRole("button", { name: "Back to lists" }).click();
    await expect(page.getByRole("link", { name: "Weekend shop" })).toBeVisible();
  });

  test("Escape and an empty name both keep the list name", async ({ page }) => {
    const name = await page.locator("h1").innerText();
    for (const [text, key] of [["Discarded", "Escape"], ["  ", "Enter"]]) {
      await page.locator(".rename-list").click();
      await page.locator("input.rename-input").fill(text);
      await page.keyboard.press(key);
      await expect(page.locator("h1")).toHaveText(name);
    }
  });

  test("Escape cancels edit without saving", async ({ page }) => {
    await addItem(page, "Original");
    const item = page.locator("li.item", { hasText: "Original" });
    await item.locator("label").dblclick();
    await item.locator("input.edit").fill("Discarded");
    await item.locator("input.edit").press("Escape");
    await expect(item).not.toHaveClass(/editing/);
    await expect(item.locator("label")).toHaveText("Original");
  });

  test("delete item via destroy button", async ({ page, snap }) => {
    await addItem(page, "Delete me");
    const item = page.locator("li.item", { hasText: "Delete me" });
    await item.locator("button.destroy").click();
    await expect(page.locator("li.item", { hasText: "Delete me" })).not.toBeVisible({
      timeout: 3_000,
    });
    await snap("items-after-delete");
  });

  test("footer shows active item count", async ({ page }) => {
    await addItem(page, "Item A");
    await addItem(page, "Item B");
    await addItem(page, "Item C");
    // Switch to All so completing an item doesn't remove it from view
    await page.locator("ul.filters a", { hasText: "All" }).click();
    await page.locator("li.item", { hasText: "Item A" }).locator("input.toggle").click();
    // Footer should show 2 active
    await expect(page.locator("span.item-count strong")).toHaveText("2");
  });

  test("main and footer are hidden when list is empty", async ({ page }) => {
    // Nothing added: main and footer should be hidden
    await expect(page.locator("section.main")).toHaveClass(/hidden/);
    await expect(page.locator("footer.footer")).toHaveClass(/hidden/);
  });

  test("back button returns to dashboard", async ({ page, snap }) => {
    await page.locator("button", { hasText: "← Back" }).click();
    await expect(page).toHaveURL("/");
    await waitForApp(page);
    await snap("items-back-to-dashboard");
  });
});
