import { test, expect, waitForApp } from "../fixtures/base";

test.describe("Dashboard", () => {
  test.beforeEach(async ({ page }) => {
    await page.goto("/");
    await waitForApp(page);
  });

  test("renders dashboard with My Lists heading", async ({ page, snap }) => {
    await snap("dashboard-initial");
    await expect(page.locator("h1")).toHaveText("My Lists");
  });

  test("create list input and button are present", async ({ page, snap }) => {
    await expect(page.locator('input[placeholder="New list name..."]')).toBeVisible();
    await expect(page.locator("button", { hasText: "Create List" })).toBeVisible();
    await snap("dashboard-form-visible");
  });

  test("create a new list via button click", async ({ page, snap, consoleMessages }) => {
    const input = page.locator('input[placeholder="New list name..."]');
    await input.fill("E2E Test List");
    await snap("dashboard-before-create");

    await page.locator("button", { hasText: "Create List" }).click();

    await expect(page.locator(".list-card h3", { hasText: "E2E Test List" })).toBeVisible({
      timeout: 5_000,
    });
    await snap("dashboard-after-create");

    await expect(input).toHaveValue("");

    const errors = consoleMessages.filter((m) => m.type === "error" || m.type === "pageerror");
    expect(errors, `Console errors: ${JSON.stringify(errors)}`).toHaveLength(0);
  });

  test("create a list via Enter key", async ({ page, snap }) => {
    const input = page.locator('input[placeholder="New list name..."]');
    await input.fill("Keyboard List");
    await input.press("Enter");

    await expect(page.locator(".list-card h3", { hasText: "Keyboard List" })).toBeVisible({
      timeout: 5_000,
    });
    await snap("dashboard-enter-key-create");
  });

  test("does not create list with empty name", async ({ page }) => {
    const before = await page.locator(".list-card").count();
    await page.locator("button", { hasText: "Create List" }).click();
    await page.waitForTimeout(500);
    const after = await page.locator(".list-card").count();
    expect(after).toBe(before);
  });

  test("navigate to a list by clicking its card", async ({ page, snap }) => {
    const input = page.locator('input[placeholder="New list name..."]');
    await input.fill("Navigable List");
    await input.press("Enter");
    await expect(page.locator(".list-card h3", { hasText: "Navigable List" })).toBeVisible({
      timeout: 5_000,
    });
    await snap("dashboard-before-navigate");

    await page.locator(".list-card", { hasText: "Navigable List" }).click();

    await expect(page).toHaveURL(/\/list\/[0-9a-f-]+/);
    await snap("dashboard-after-navigate");
  });

  test("delete a non-default list", async ({ page, snap }) => {
    const input = page.locator('input[placeholder="New list name..."]');
    await input.fill("Delete Me");
    await input.press("Enter");
    const card = page.locator(".list-card", { hasText: "Delete Me" });
    await expect(card).toBeVisible({ timeout: 5_000 });

    await card.locator(".delete-button").click();
    await snap("dashboard-delete-confirmation");

    await expect(card.locator(".confirm-delete")).toBeVisible();

    await card.locator(".confirm-yes").click();

    await expect(page.locator(".list-card h3", { hasText: "Delete Me" })).not.toBeVisible({
      timeout: 5_000,
    });
    await snap("dashboard-after-delete");
  });

  test("cancel delete keeps the list", async ({ page, snap }) => {
    const input = page.locator('input[placeholder="New list name..."]');
    await input.fill("Keep Me");
    await input.press("Enter");
    const card = page.locator(".list-card", { hasText: "Keep Me" });
    await expect(card).toBeVisible({ timeout: 5_000 });

    await card.locator(".delete-button").click();
    await card.locator(".confirm-no").click();
    await snap("dashboard-delete-cancelled");

    await expect(card.locator("h3")).toBeVisible();
  });
});
