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

  test("each new item appears at the top", async ({ page, snap }) => {
    await addItem(page, "First item");
    await addItem(page, "Second item");
    await addItem(page, "Third item");
    const titles = page.locator("li.item .summary-text");
    await expect(titles).toHaveText(["Third item", "Second item", "First item"]);
    await snap("items-multiple");
    await page.reload();
    await expect(titles).toHaveText(["Third item", "Second item", "First item"]);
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

  test("delete item from its expanded view", async ({ page, snap }) => {
    await addItem(page, "Delete me");
    const item = page.locator("li.item", { hasText: "Delete me" });
    await item.locator("button.summary").click();
    await item.locator("button.delete-item").click();
    await expect(page.locator("li.item", { hasText: "Delete me" })).not.toBeVisible({
      timeout: 3_000,
    });
    await snap("items-after-delete");
  });

  test("footer counts unfinished items in the open list", async ({ page }) => {
    const listName = await page.locator("header.header h1").innerText();
    await addItem(page, "Item A");
    await addItem(page, "Item B");
    await addItem(page, "Item C");
    // Switch to All so completing an item doesn't remove it from view
    await page.locator("ul.filters a", { hasText: "All" }).click();
    await page.locator("li.item", { hasText: "Item A" }).locator("input.toggle").click();
    const count = page.locator("footer .item-count strong");
    await expect(count).toHaveText("2");

    await navigateToList(page, "Other list");
    await addItem(page, "Item in other list");
    await expect(count).toHaveText("1");

    await page.getByRole("button", { name: "Back to lists" }).click();
    await page.getByRole("link", { name: listName, exact: true }).click();
    await expect(count).toHaveText("2");
  });

  test("main and footer are hidden for an empty list even when another list has items", async ({ page }) => {
    await addItem(page, "Item in first list");
    await navigateToList(page, "Empty list");
    await expect(page.locator("section.main")).toBeHidden();
    await expect(page.locator("footer.footer")).toBeHidden();
  });

  test("back button returns to dashboard", async ({ page, snap }) => {
    await page.locator("button", { hasText: "← Back" }).click();
    await expect(page).toHaveURL("/");
    await waitForApp(page);
    await snap("items-back-to-dashboard");
  });
});
