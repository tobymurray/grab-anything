import { test, expect, navigateToList, addItem, getTokenForList, backendUrl, apiCreateListWithToken, waitForApp } from "../fixtures/base";
import { v4 as uuidv4 } from "uuid";

/**
 * Regression tests for AUDIT R1c / R1d: a list created in the UI must be
 * registered with the server and get its own capability token, and the
 * pending queue must sync per list even when it spans several lists.
 */

/** Poll IndexedDB until the frontend has stored a token for `listId`. */
async function waitForToken(page: import("@playwright/test").Page, listId: string): Promise<string> {
  const deadline = Date.now() + 15_000;
  while (Date.now() < deadline) {
    const token = await getTokenForList(page, listId);
    if (token) return token;
    await page.waitForTimeout(250);
  }
  throw new Error(`no token stored for list ${listId} within 15s`);
}

async function apiItems(token: string): Promise<Array<{ title: string; list_id: string }>> {
  const res = await fetch(backendUrl("items"), { headers: { Authorization: `Bearer ${token}` } });
  if (!res.ok) throw new Error(`GET /api/items -> ${res.status}`);
  return res.json();
}

test.describe("List bootstrap under enforced auth", () => {
  test("a list created in the UI is registered on the server with its own token", async ({ page, consoleMessages }) => {
    const name = `Bootstrap-${Date.now()}`;
    const listId = await navigateToList(page, name);
    expect(listId).not.toBe("");

    const token = await waitForToken(page, listId);

    // The list exists server-side and the token is scoped to it.
    const listsRes = await fetch(backendUrl("lists"), { headers: { Authorization: `Bearer ${token}` } });
    expect(listsRes.status).toBe(200);
    const lists = (await listsRes.json()) as Array<{ id: string; name: string }>;
    expect(lists).toHaveLength(1);
    expect(lists[0].id).toBe(listId);
    expect(lists[0].name).toBe(name);

    // Items added in the UI reach the server through the list's token.
    await addItem(page, "Reaches the server");
    await expect.poll(async () => (await apiItems(token)).map((i) => i.title), { timeout: 15_000 }).toContain(
      "Reaches the server"
    );

    // No 403/404 noise: the bootstrap flow must not hit endpoints that fail.
    const errors = consoleMessages.filter((m) => m.type === "error" || m.type === "pageerror");
    expect(errors, `Console errors: ${JSON.stringify(errors)}`).toHaveLength(0);
  });

  test("offline edits across two lists sync per list when back online", async ({ page }) => {
    const nameA = `MultiA-${Date.now()}`;
    const listA = await navigateToList(page, nameA);
    const tokenA = await waitForToken(page, listA);
    await page.locator("button", { hasText: "Back" }).click();
    await waitForApp(page);
    const listB = await navigateToList(page, `MultiB-${Date.now()}`);
    const tokenB = await waitForToken(page, listB);

    await page.context().setOffline(true);
    await expect(page.locator("div.offline-banner")).toHaveClass(/visible/, { timeout: 15_000 });

    // Edit list B (current view) then list A, both offline. Navigate inside
    // the SPA: a full page load while offline depends on the service worker,
    // which is not what this test is about.
    await addItem(page, "Offline B");
    await page.locator("button", { hasText: "Back" }).click();
    await waitForApp(page);
    await page.locator(".list-card", { hasText: nameA }).click();
    await page.waitForSelector(".todoapp", { state: "visible", timeout: 10_000 });
    await expect(page.locator(".header h1")).toHaveText(nameA);
    await addItem(page, "Offline A");

    await page.context().setOffline(false);
    await expect(page.locator("div.offline-banner")).not.toHaveClass(/visible/, { timeout: 10_000 });

    await expect.poll(async () => (await apiItems(tokenA)).map((i) => i.title), { timeout: 20_000 }).toContain(
      "Offline A"
    );
    await expect.poll(async () => (await apiItems(tokenB)).map((i) => i.title), { timeout: 20_000 }).toContain(
      "Offline B"
    );
  });

  test("accepting a share link shows the list's existing items", async ({ page }) => {
    const listId = uuidv4();
    const name = `Shared-${Date.now()}`;
    const token = await apiCreateListWithToken(listId, name);
    const created = await fetch(backendUrl("items"), {
      method: "POST",
      headers: { "Content-Type": "application/json", Authorization: `Bearer ${token}` },
      body: JSON.stringify({ title: "Already on the server" }),
    });
    expect(created.status).toBe(200);

    await page.goto(`/join/${token}`);
    await expect(page.locator(".join-prompt")).toBeVisible({ timeout: 15_000 });
    await expect(page.locator(".join-prompt")).toContainText(name);
    await page.locator("button.join-accept").click();

    await page.waitForSelector(".todoapp", { state: "visible", timeout: 10_000 });
    await expect(page.locator("li.item label", { hasText: "Already on the server" })).toBeVisible({
      timeout: 15_000,
    });
    await expect(page.locator(".header h1")).toHaveText(name);
  });
});
