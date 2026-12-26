import type { Browser, Locator, Page } from "@playwright/test";
import { v4 as uuidv4 } from "uuid";
import {
  test,
  expect,
  addItem,
  apiCreateListWithToken,
  backendUrl,
  dragToTop,
  navigateToList,
  seedListWithToken,
  waitForApp,
} from "../fixtures/base";

const SYNC_TIMEOUT = 15_000;

type ApiItem = { title: string; notes: string; completed: boolean; position: string };

const row = (page: Page, title: string) => page.locator("li.item", { hasText: title });
const summary = (item: Locator) => item.locator("button.summary");
const titleField = (item: Locator) => item.locator("input.edit-title");
const notesField = (item: Locator) => item.locator("textarea.edit-notes");

async function apiItems(token: string): Promise<ApiItem[]> {
  const res = await fetch(backendUrl("items"), { headers: { Authorization: `Bearer ${token}` } });
  return (await res.json()) as ApiItem[];
}

async function openListWithToken(page: Page, listId: string, name: string, token: string) {
  await page.goto("/");
  await waitForApp(page);
  await seedListWithToken(page, listId, name, token);
  await page.goto(`/list/${listId}`);
  await page.waitForSelector('.todoapp[data-ws-state="authenticated"]', { timeout: 15_000 });
}

/** Another person's device: its own storage, sharing only the list's token. */
async function secondDevice(browser: Browser, listId: string, name: string, token: string) {
  const context = await browser.newContext();
  const page = await context.newPage();
  await openListWithToken(page, listId, name, token);
  return { context, page };
}

test.describe("Expanding an item", () => {
  test.beforeEach(async ({ page }) => {
    await navigateToList(page, `Details-${Date.now()}`);
    await addItem(page, "Milk");
  });

  test("summary and notes are edited in place and survive a reload", async ({ page }) => {
    const item = page.locator("li.item").first();
    await expect(summary(item)).toHaveAttribute("aria-expanded", "false");
    await expect(item.locator(".notes-marker")).toHaveCount(0);

    await summary(item).click();
    await expect(summary(item)).toHaveAttribute("aria-expanded", "true");
    await titleField(item).fill("Oat milk");
    await notesField(item).fill("2 litres\n\tnot the vanilla one");
    await summary(item).click();

    await expect(item.locator(".details")).toHaveCount(0);
    await expect(item.locator(".summary-text")).toHaveText("Oat milk");
    await expect(item.locator(".notes-marker")).toBeVisible();
    await expect(summary(item)).toHaveAccessibleName("Oat milk , has notes");

    await page.reload();
    await waitForApp(page);
    await expect(item.locator(".summary-text")).toHaveText("Oat milk");
    await expect(item.locator(".details"), "expansion is not remembered").toHaveCount(0);
    await summary(item).click();
    await expect(notesField(item)).toHaveValue("2 litres\n\tnot the vanilla one");
  });

  test("works from the keyboard alone", async ({ page }) => {
    const item = page.locator("li.item").first();
    await item.locator("input.toggle").focus();
    await page.keyboard.press("Tab");
    await expect(summary(item)).toBeFocused();
    await page.keyboard.press("Enter");
    await expect(summary(item)).toBeFocused();
    await page.keyboard.press("Tab");
    await expect(titleField(item)).toBeFocused();
    await page.keyboard.press("End");
    await page.keyboard.type(" and eggs");
    await page.keyboard.press("Tab");
    await expect(notesField(item)).toBeFocused();
    await page.keyboard.type("one");
    await page.keyboard.press("Enter");
    await page.keyboard.type("two");
    await page.keyboard.press("Escape");
    await expect(summary(item)).toBeFocused();
    await expect(summary(item)).toHaveAttribute("aria-expanded", "false");
    await expect(item.locator(".summary-text")).toHaveText("Milk and eggs");

    await page.keyboard.press("Space");
    await expect(notesField(item)).toHaveValue("one\ntwo");
    await titleField(item).fill("Milk");
    await titleField(item).press("Enter");
    await expect(summary(item)).toBeFocused();
    await expect(summary(item)).toHaveAttribute("aria-expanded", "false");
    await expect(item.locator(".summary-text")).toHaveText("Milk");
  });

  test("Escape in the summary discards that edit", async ({ page }) => {
    const item = row(page, "Milk");
    await summary(item).click();
    await titleField(item).fill("Discarded");
    await titleField(item).press("Escape");
    await expect(item.locator(".details")).toHaveCount(0);
    await expect(item.locator(".summary-text")).toHaveText("Milk");
  });

  test("an emptied summary goes back to what it was", async ({ page }) => {
    const item = page.locator("li.item").first();
    await summary(item).click();
    await titleField(item).fill("   ");
    await notesField(item).focus();
    await expect(titleField(item)).toHaveValue("Milk");
    await expect(page.locator(".reorder-live")).toContainText("can't be empty");
    await titleField(item).fill("");
    await titleField(item).press("Enter");
    await expect(item.locator(".summary-text")).toHaveText("Milk");
  });

  test("text still being typed is saved by going back, reloading and changing filter", async ({ page }) => {
    const item = row(page, "Milk");
    const reopen = async () => {
      await expect(item).toBeVisible();
      await summary(item).click();
    };
    await summary(item).click();
    await notesField(item).pressSequentially("back");
    await page.goBack();
    await expect(page.locator(".dashboard")).toBeVisible();
    await page.goForward();
    await reopen();
    await expect(notesField(item)).toHaveValue("back");

    await notesField(item).pressSequentially(", reload");
    await page.reload();
    await waitForApp(page);
    await reopen();
    await expect(notesField(item)).toHaveValue("back, reload");

    await notesField(item).pressSequentially(", filter");
    await page.evaluate(() => (document.querySelector(".filters li:nth-child(1) a") as HTMLElement).click());
    await expect(item.locator(".details")).toHaveCount(0);
    await reopen();
    await expect(notesField(item)).toHaveValue("back, reload, filter");
  });

  test("ticking an expanded item keeps it open until it is collapsed", async ({ page }) => {
    const item = row(page, "Milk");
    await summary(item).click();
    await item.locator("input.toggle").click();
    await expect(item).toHaveClass(/completed/);
    await expect(notesField(item)).toBeVisible();
    await summary(item).click();
    await expect(item).toHaveCount(0);
  });

  test("dragging still reorders while an item is expanded", async ({ page }) => {
    await addItem(page, "Eggs");
    await addItem(page, "Bread");
    await summary(row(page, "Eggs")).click();
    await dragToTop(page, "Bread");
    await expect.poll(() => page.locator(".summary-text").allTextContents()).toEqual(["Bread", "Milk", "Eggs"]);
  });

  test("collapsed and expanded at phone width", async ({ page, snap }) => {
    await page.setViewportSize({ width: 390, height: 844 });
    await addItem(page, "Eggs");
    await addItem(page, "Something with a much longer summary that has to wrap onto a second line on a phone");
    const milk = row(page, "Milk");
    await summary(milk).click();
    await notesField(milk).fill("2 litres\nSemi-skimmed if they have it");
    await summary(milk).click();
    await snap("details-phone-collapsed");
    await summary(milk).click();
    await snap("details-phone-expanded");
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(390);
    await milk.locator("button.delete-item").click();
    await expect(page.locator(".undo-toast-btn")).toBeVisible();
    await snap("details-phone-undo");
    await page.locator("button.access-toggle").click();
    await expect(page.locator(".access-field").first()).toBeVisible();
    await snap("details-phone-access-panel");
  });
});

test("items and unsynced changes stored before notes existed are kept", async ({ page }) => {
  const listId = uuidv4();
  const token = await apiCreateListWithToken(listId, "Upgraded");
  await page.goto("/");
  await waitForApp(page);
  await seedListWithToken(page, listId, "Upgraded", token);
  const milk = { id: uuidv4(), list_id: listId, title: "Milk", completed: false, position: "a0", updated_at: 1000 };
  await page.evaluate(async (milk) => {
    localStorage.setItem("pending_mutations_journal:v1", JSON.stringify([{ ItemAdd: milk }]));
    await new Promise<void>((resolve, reject) => {
      const open = indexedDB.open("database", 6);
      open.onerror = () => reject(open.error);
      open.onsuccess = () => {
        const tx = open.result.transaction("store", "readwrite");
        tx.objectStore("store").put(milk);
        tx.oncomplete = () => resolve();
        tx.onerror = () => reject(tx.error);
      };
    });
  }, milk);
  await page.goto(`/list/${listId}`);
  await expect(row(page, "Milk")).toBeVisible();
  await expect
    .poll(() => apiItems(token), { timeout: SYNC_TIMEOUT })
    .toEqual([expect.objectContaining({ title: "Milk", notes: "", updated_at: 1000 })]);
});

test.describe("Undoing a deletion", () => {
  let listId: string;
  let token: string;

  test.beforeEach(async ({ page }) => {
    listId = uuidv4();
    token = await apiCreateListWithToken(listId, "Undo");
    await openListWithToken(page, listId, "Undo", token);
    for (const title of ["Milk", "Eggs", "Bread"]) await addItem(page, title);
    await page.locator("ul.filters a", { hasText: "All" }).click();
    await expect.poll(async () => (await apiItems(token)).length, { timeout: SYNC_TIMEOUT }).toBe(3);
  });

  test("restores title, notes, completed state and position", async ({ page }) => {
    const eggs = page.locator("li.item").nth(1);
    await eggs.locator("input.toggle").click();
    await summary(eggs).click();
    await notesField(eggs).fill("a dozen");
    await titleField(eggs).fill("Free-range eggs");
    await eggs.locator("button.delete-item").click();

    await expect(page.locator(".summary-text")).toHaveText(["Milk", "Bread"]);
    await expect(page.locator(".undo-toast-text")).toHaveText("Deleted Free-range eggs");
    await expect(page.locator(".undo-toast-btn")).toBeFocused();
    await page.keyboard.press("Enter");

    await expect(page.locator(".summary-text")).toHaveText(["Milk", "Free-range eggs", "Bread"]);
    await expect(page.locator(".undo-toast-btn")).toHaveCount(0);
    await expect(eggs).toHaveClass(/completed/);
    await expect(summary(eggs)).toBeFocused();
    await summary(eggs).click();
    await expect(notesField(eggs)).toHaveValue("a dozen");

    await page.waitForTimeout(9_000);
    await expect(page.locator("li.item")).toHaveCount(3);
    const stored = (await apiItems(token)).find((i) => i.title === "Free-range eggs");
    expect(stored).toMatchObject({ notes: "a dozen", completed: true });
  });

  test("without undo the deletion reaches the server, and a second one settles the first", async ({ page }) => {
    for (const title of ["Milk", "Eggs"]) {
      await summary(row(page, title)).click();
      await row(page, title).locator("button.delete-item").click();
      await expect(row(page, title)).toHaveCount(0);
    }
    const titles = async () => (await apiItems(token)).map((i) => i.title).sort();
    await expect.poll(titles, { timeout: 5_000 }).toEqual(["Bread", "Eggs"]);
    await expect(page.locator(".undo-toast-btn")).toHaveCount(0, { timeout: 12_000 });
    await expect.poll(titles, { timeout: SYNC_TIMEOUT }).toEqual(["Bread"]);
  });

  test("reloading inside the undo window lets the deletion go through", async ({ page }) => {
    await summary(row(page, "Milk")).click();
    await row(page, "Milk").locator("button.delete-item").click();
    await expect(row(page, "Milk")).toHaveCount(0);
    await page.reload();
    await waitForApp(page);
    await expect(row(page, "Eggs")).toBeVisible();
    await expect(row(page, "Milk")).toHaveCount(0);
    await expect.poll(async () => (await apiItems(token)).length, { timeout: SYNC_TIMEOUT }).toBe(2);
  });

  test("a second window does not cut the undo short", async ({ page, context }) => {
    await summary(row(page, "Milk")).click();
    await row(page, "Milk").locator("button.delete-item").click();
    const other = await context.newPage();
    await other.goto(`/list/${listId}`);
    await expect(row(other, "Eggs")).toBeVisible();
    await page.locator(".undo-toast-btn").click();
    await expect(row(page, "Milk")).toBeVisible();
    await addItem(other, "Synced");
    await expect
      .poll(async () => (await apiItems(token)).map((i) => i.title).sort(), { timeout: SYNC_TIMEOUT })
      .toEqual(["Bread", "Eggs", "Milk", "Synced"]);
  });

  test("Undo is withdrawn when someone else deletes the item too", async ({ page }) => {
    const id = await row(page, "Milk").getAttribute("data-id");
    await summary(row(page, "Milk")).click();
    await row(page, "Milk").locator("button.delete-item").click();
    await expect(page.locator(".undo-toast-btn")).toBeVisible();
    const res = await fetch(backendUrl(`items/${id}`), {
      method: "DELETE",
      headers: { Authorization: `Bearer ${token}` },
    });
    expect(res.ok).toBe(true);
    await expect(page.locator(".undo-toast-btn")).toHaveCount(0, { timeout: 4_000 });
  });

  test("works offline: undo leaves nothing behind, no undo syncs later", async ({ page, context }) => {
    await context.setOffline(true);
    for (const title of ["Milk", "Eggs"]) {
      await summary(row(page, title)).click();
      await row(page, title).locator("button.delete-item").click();
      if (title === "Milk") await page.locator(".undo-toast-btn").click();
    }
    await expect(page.locator(".summary-text")).toHaveText(["Milk", "Bread"]);
    await expect(page.locator(".undo-toast-btn")).toHaveCount(0, { timeout: 12_000 });
    await context.setOffline(false);
    await expect
      .poll(async () => (await apiItems(token)).map((i) => i.title).sort(), { timeout: 30_000 })
      .toEqual(["Bread", "Milk"]);
    await expect(page.locator(".summary-text")).toHaveText(["Milk", "Bread"]);
  });
});

test.describe("Two devices", () => {
  let listId: string;
  let token: string;

  test.beforeEach(async ({ page }) => {
    listId = uuidv4();
    token = await apiCreateListWithToken(listId, "Shared");
    await openListWithToken(page, listId, "Shared", token);
    await addItem(page, "Milk");
    await page.locator("ul.filters a", { hasText: "All" }).click();
    await expect.poll(async () => (await apiItems(token)).length, { timeout: SYNC_TIMEOUT }).toBe(1);
  });

  test("notes appear on the other device, but never over what is being typed there", async ({ page, browser }) => {
    const other = await secondDevice(browser, listId, "Shared", token);
    const mine = row(page, "Milk");
    const theirs = row(other.page, "Milk");

    await summary(mine).click();
    await notesField(mine).fill("2 litres");
    await notesField(mine).blur();
    await expect(theirs.locator(".notes-marker")).toBeVisible({ timeout: SYNC_TIMEOUT });
    await summary(theirs).click();
    await expect(notesField(theirs)).toHaveValue("2 litres");

    await notesField(theirs).pressSequentially(", organic");
    await notesField(mine).fill("4 litres");
    await titleField(mine).fill("Oat milk");
    await titleField(mine).blur();
    const theirRow = other.page.locator("li.item");
    await expect(theirRow.locator(".summary-text")).toHaveText("Oat milk", { timeout: SYNC_TIMEOUT });
    await expect(notesField(theirRow)).toHaveValue("2 litres, organic");
    await expect(notesField(theirRow)).toBeFocused();

    await notesField(theirRow).blur();
    await expect(notesField(page.locator("li.item"))).toHaveValue("2 litres, organic", { timeout: SYNC_TIMEOUT });
    await other.context.close();
  });

  test("one ticks it while the other, offline, edits notes and summary: all three survive", async ({
    page,
    browser,
    context,
  }) => {
    const other = await secondDevice(browser, listId, "Shared", token);
    await expect(row(other.page, "Milk")).toBeVisible({ timeout: SYNC_TIMEOUT });

    await context.setOffline(true);
    const mine = page.locator("li.item");
    await summary(mine).click();
    await notesField(mine).fill("2 litres");
    await titleField(mine).fill("Oat milk");
    await titleField(mine).press("Enter");
    // The other device's edit is the later one; under whole-item last-write-wins it would erase the first two.
    await row(other.page, "Milk").locator("input.toggle").click();
    await expect.poll(async () => (await apiItems(token))[0].completed, { timeout: SYNC_TIMEOUT }).toBe(true);
    await context.setOffline(false);

    await expect
      .poll(async () => (await apiItems(token))[0], { timeout: 30_000 })
      .toMatchObject({ title: "Oat milk", notes: "2 litres", completed: true });
    await expect(mine).toHaveClass(/completed/, { timeout: SYNC_TIMEOUT });
    await expect(mine.locator(".summary-text")).toHaveText("Oat milk");
    await other.page.locator("ul.filters a", { hasText: "All" }).click();
    await expect(row(other.page, "Oat milk")).toHaveClass(/completed/, { timeout: SYNC_TIMEOUT });
    await expect(row(other.page, "Oat milk").locator(".notes-marker")).toBeVisible();
    await other.context.close();
  });
});
