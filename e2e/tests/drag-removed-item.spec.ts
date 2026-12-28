// Someone else deletes or ticks the item this person is dragging.
import {
  test, expect, waitForApp, seedListWithToken, apiCreateListWithToken, backendUrl, dragToTop,
} from "../fixtures/base";
import { type Page } from "@playwright/test";
import { v4 as uuidv4 } from "uuid";

let listId: string, token: string;
let ids: Record<string, string>;
let sent: string[], errors: string[];

/** Apply mutations as another device. */
async function peer(...mutations: unknown[]) {
  const res = await fetch(backendUrl("sync"), {
    method: "POST",
    headers: { "Content-Type": "application/json", Authorization: `Bearer ${token}` },
    body: JSON.stringify({ mutations, since: 0, device_id: "peer", protocol: 3 }),
  });
  expect(res.status).toBe(200);
}

const add = (title: string, position: string) => ({
  ItemAdd: { id: (ids[title] = uuidv4()), list_id: listId, title, completed: false, position, updated_at: Date.now() },
});
const complete = (title: string, completed: boolean) => ({
  ItemSet: { id: ids[title], list_id: listId, field: { Completed: completed }, updated_at: Date.now() },
});
const remove = (title: string) => ({ ItemDelete: { id: ids[title], list_id: listId } });

const row = (page: Page, title: string) => page.locator(`li.item[data-id="${ids[title]}"]`);
const expectOrder = (page: Page, titles: string[]) =>
  expect(page.locator("li.item .summary-text")).toHaveText(titles, { timeout: 10_000 });
const expectLeft = (page: Page, count: number) =>
  expect(page.locator(".item-count strong")).toHaveText(`${count}`, { timeout: 10_000 });

async function handle(page: Page, title: string) {
  const box = (await row(page, title).locator(".drag-handle").boundingBox())!;
  return { x: box.x + box.width / 2, y: box.y + box.height / 2 };
}

async function press(page: Page, title: string) {
  const from = await handle(page, title);
  await page.mouse.move(from.x, from.y);
  await page.mouse.down();
  await expect(row(page, title)).toHaveClass(/sortable-chosen/);
}

/** Hold the dragged item over a row until the list shows `order`. */
async function holdOver(page: Page, title: string, order: string[]) {
  // SortableJS ignores rows that are still animating, so keep the pointer moving.
  await expect(async () => {
    const to = await handle(page, title);
    await page.mouse.move(to.x, to.y + 4);
    await page.mouse.move(to.x, to.y);
    await expect(page.locator("li.item .summary-text")).toHaveText(order, { timeout: 100 });
  }).toPass({ timeout: 5_000 });
}

/** SortableJS starts no drag on a row that is still sliding to its place. */
const settled = (page: Page) =>
  expect
    .poll(() => page.locator("li.item").evaluateAll((rows) => rows.some((row) => (row as any).animated)))
    .toBe(false);

/** Pick up Dill and hold it over Bread, so that it shows second. */
async function dragDill(page: Page) {
  await press(page, "Dill");
  const from = await handle(page, "Dill");
  await page.mouse.move(from.x, from.y - 10, { steps: 5 });
  await expect(page.locator("li.item.sortable-ghost")).toHaveText(/Dill/);
  await holdOver(page, "Bread", ["Apples", "Dill", "Bread", "Cheese"]);
}

test.beforeEach(async ({ page }) => {
  listId = uuidv4();
  ids = {};
  sent = [];
  errors = [];
  page.on("pageerror", (e) => errors.push(e.message));
  page.on("websocket", (ws) => ws.on("framesent", ({ payload }) => sent.push(payload.toString())));
  page.on("request", (request) => sent.push(request.postData() ?? ""));
  token = await apiCreateListWithToken(listId, "Shop");
  await peer(add("Apples", "a0"), add("Bread", "a1"), add("Cheese", "a2"), add("Dill", "a3"));
  await page.goto("/");
  await waitForApp(page);
  await seedListWithToken(page, listId, "Shop", token);
  await page.goto(`/list/${listId}`);
  await page.waitForSelector('.todoapp[data-ws-state="authenticated"]', { timeout: 15_000 });
  await expectOrder(page, ["Apples", "Bread", "Cheese", "Dill"]);
});

const changes = [
  { what: "deleted", mutation: () => remove("Dill") },
  { what: "ticked", mutation: () => complete("Dill", true) },
];
const drops = [
  {
    where: "over another row",
    move: async (page: Page) => {
      await holdOver(page, "Cheese", ["Apples", "Bread", "Cheese", "Dill"]);
      await holdOver(page, "Apples", ["Dill", "Apples", "Bread", "Cheese"]);
    },
  },
  { where: "without moving on", move: async () => {} },
  { where: "outside the list", move: (page: Page) => page.mouse.move(5, 5, { steps: 5 }) },
];

async function expectGoneAndDragStillWorks(page: Page) {
  await expectOrder(page, ["Apples", "Bread", "Cheese"]);
  await settled(page);
  await dragToTop(page, "Cheese");
  await expectOrder(page, ["Cheese", "Apples", "Bread"]);
  await page.reload();
  await expectOrder(page, ["Cheese", "Apples", "Bread"]);
  const sentAbout = (title: string) => sent.filter((text) => text.includes(ids[title]));
  expect(sentAbout("Cheese"), "a move is sent").not.toEqual([]);
  expect(sentAbout("Dill"), "but nothing about the item that is gone").toEqual([]);
  expect(errors).toEqual([]);
}

for (const { what, mutation } of changes) {
  for (const { where, move } of drops) {
    test(`an item ${what} elsewhere during a drag is gone when dropped ${where}`, async ({ page }) => {
      await dragDill(page);
      await peer(mutation());
      await expectLeft(page, 3);
      await move(page);
      await page.mouse.up();
      await expectGoneAndDragStillWorks(page);
    });
  }

  test(`an item ${what} elsewhere while its handle is pressed is gone when released`, async ({ page }) => {
    await press(page, "Dill");
    await peer(mutation());
    await expectLeft(page, 3);
    await page.mouse.up();
    await expectGoneAndDragStillWorks(page);
  });
}

test("an item ticked and unticked elsewhere during a drag lands where it is dropped", async ({ page }) => {
  await dragDill(page);
  await peer(complete("Dill", true));
  await expectLeft(page, 3);
  await peer(complete("Dill", false));
  await expectLeft(page, 4);
  await holdOver(page, "Apples", ["Dill", "Apples", "Bread", "Cheese"]);
  await page.mouse.up();
  await expect(page.locator("li.item.sortable-ghost")).toHaveCount(0);
  await expectOrder(page, ["Dill", "Apples", "Bread", "Cheese"]);
  await page.reload();
  await expectOrder(page, ["Dill", "Apples", "Bread", "Cheese"]);
  expect(errors).toEqual([]);
});

test("an item ticked elsewhere during a drag lands where it is dropped if the filter shows it", async ({ page }) => {
  const showAll = () => page.locator(".filters a", { hasText: "All" }).click();
  await showAll();
  await dragDill(page);
  await peer(complete("Dill", true));
  await expect(row(page, "Dill")).toHaveClass(/completed/);
  await holdOver(page, "Apples", ["Dill", "Apples", "Bread", "Cheese"]);
  await page.mouse.up();
  await expect(page.locator("li.item.sortable-ghost")).toHaveCount(0);
  await expectOrder(page, ["Dill", "Apples", "Bread", "Cheese"]);
  await page.reload();
  await showAll();
  await expectOrder(page, ["Dill", "Apples", "Bread", "Cheese"]);
  await expect(row(page, "Dill")).toHaveClass(/completed/);
});
