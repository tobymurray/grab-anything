// Two devices that add an item at the same moment give both the same position.
import {
  test, expect, waitForApp, seedListWithToken, apiCreateListWithToken, backendUrl,
} from "../fixtures/base";
import type { Page } from "@playwright/test";
import { v4 as uuidv4 } from "uuid";

type Row = { id: string; title: string; position: string };
let listId: string, token: string, name: string;

async function addAsPeer(...items: [title: string, position: string][]) {
  // Items at the same position are shown in the order of their ids.
  const ids = items.map(() => uuidv4()).sort();
  const mutations = items.map(([title, position], i) => ({
    ItemAdd: { id: ids[i], list_id: listId, title, completed: false, position, updated_at: Date.now() },
  }));
  const res = await fetch(backendUrl("sync"), {
    method: "POST",
    headers: { "Content-Type": "application/json", Authorization: `Bearer ${token}` },
    body: JSON.stringify({ mutations, since: 0, device_id: "peer", protocol: 3 }),
  });
  expect(res.status).toBe(200);
}

async function orderOnServer(): Promise<string[]> {
  const res = await fetch(backendUrl("items"), { headers: { Authorization: `Bearer ${token}` } });
  const key = (i: Row) => `${i.position} ${i.id}`;
  const rows = ((await res.json()) as Row[]).sort((a, b) => (key(a) < key(b) ? -1 : 1));
  return rows.map((i) => i.title);
}

async function openList(page: Page) {
  await page.goto("/");
  await waitForApp(page);
  await seedListWithToken(page, listId, name, token);
  await page.goto(`/list/${listId}`);
  await page.waitForSelector('.todoapp[data-ws-state="authenticated"]', { timeout: 15_000 });
}

const row = (page: Page, title: string) => page.locator("li.item", { hasText: title });
const expectOrder = (page: Page, titles: string[]) =>
  expect(page.locator("li.item .summary-text")).toHaveText(titles, { timeout: 10_000 });

/** Drag an item onto the row next to it, so that the two change places. */
async function dragOver(page: Page, title: string, neighbour: string, result: string[]) {
  const middle = async (title: string) => {
    const box = (await row(page, title).locator("span.drag-handle").boundingBox())!;
    return { x: box.x + box.width / 2, y: box.y + box.height / 2 };
  };
  const [from, to] = [await middle(title), await middle(neighbour)];
  const step = Math.sign(to.y - from.y);
  await page.mouse.move(from.x, from.y);
  await page.mouse.down();
  await page.mouse.move(from.x, from.y + 10 * step, { steps: 5 });
  await expect(page.locator("li.item.sortable-ghost")).toHaveText(new RegExp(title));
  // SortableJS ignores rows that are still animating, so keep the pointer moving.
  await expect(async () => {
    await page.mouse.move(to.x, to.y - 4 * step);
    await page.mouse.move(to.x, to.y);
    await expect(page.locator("li.item .summary-text")).toHaveText(result, { timeout: 100 });
  }).toPass({ timeout: 5_000 });
  await page.mouse.up();
  await expect(page.locator("li.item.sortable-ghost")).toHaveCount(0);
}

test.beforeEach(async ({ page }) => {
  listId = uuidv4();
  name = `Tied-${Date.now()}`;
  token = await apiCreateListWithToken(listId, name);
  await addAsPeer(["Apples", "a0"], ["Bread", "a1"], ["Cheese", "a1"], ["Dill", "a2"]);
  await openList(page);
  await expectOrder(page, ["Apples", "Bread", "Cheese", "Dill"]);
});

test("an item dropped between two at the same position stays there", async ({ page, browser }) => {
  const dropped = ["Apples", "Bread", "Dill", "Cheese"];
  await dragOver(page, "Dill", "Cheese", dropped);
  await expectOrder(page, dropped);
  await expect.poll(orderOnServer).toEqual(dropped);
  await page.reload();
  await expectOrder(page, dropped);

  const other = await browser.newContext();
  const otherPage = await other.newPage();
  await openList(otherPage);
  await expectOrder(otherPage, dropped);
  await other.close();
});

test("Move down takes an item past two at the same position, one at a time", async ({ page }) => {
  await page.locator("button.reorder-toggle").click();
  const moveDown = row(page, "Apples").locator("button.move-down");
  await moveDown.focus();
  await page.keyboard.press("Enter");
  await expectOrder(page, ["Bread", "Apples", "Cheese", "Dill"]);
  await expect(page.locator(".reorder-live")).toHaveText("Apples moved to position 2 of 4");
  await expect(moveDown).toBeFocused();
  await page.keyboard.press("Enter");
  const moved = ["Bread", "Cheese", "Apples", "Dill"];
  await expectOrder(page, moved);
  await expect.poll(orderOnServer).toEqual(moved);
  await page.reload();
  await expectOrder(page, moved);
});
