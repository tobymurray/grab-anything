// Someone else changes the list while this person is holding an item.
import {
  test, expect, waitForApp, seedListWithToken, apiCreateListWithToken, backendUrl, addItem,
} from "../fixtures/base";
import type { Page } from "@playwright/test";
import { v4 as uuidv4 } from "uuid";

let listId: string, token: string;
let ids: Record<string, string>;

/** Apply mutations as another device. */
async function peer(...mutations: unknown[]) {
  const res = await fetch(backendUrl("sync"), {
    method: "POST",
    headers: { "Content-Type": "application/json", Authorization: `Bearer ${token}` },
    body: JSON.stringify({ mutations, since: 0, device_id: "peer", protocol: 3 }),
  });
  expect(res.status).toBe(200);
}

const add = (title: string, position: string, completed = false) => ({
  ItemAdd: { id: (ids[title] = uuidv4()), list_id: listId, title, completed, position, updated_at: Date.now() },
});
const set = (title: string, field: unknown) => ({
  ItemSet: { id: ids[title], list_id: listId, field, updated_at: Date.now() },
});
const move = (title: string, position: string) => set(title, { Position: position });
const tick = (title: string) => set(title, { Completed: true });
const untick = (title: string) => set(title, { Completed: false });
const remove = (title: string) => ({ ItemDelete: { id: ids[title], list_id: listId } });

async function savedPositions(): Promise<Record<string, string>> {
  const res = await fetch(backendUrl("items"), { headers: { Authorization: `Bearer ${token}` } });
  const items = (await res.json()) as { title: string; position: string }[];
  return Object.fromEntries(items.map((i) => [i.title, i.position]));
}

const titles = (page: Page) => page.locator("li.item .summary-text");
const expectOrder = (page: Page, order: string[]) => expect(titles(page)).toHaveText(order, { timeout: 10_000 });
/** The change has reached the page, wherever it shows the held item. */
const expectOthers = (page: Page, order: string[], held = "Bread") =>
  expect(page.locator("li.item:not(.sortable-ghost) .summary-text")).toHaveText(order.filter((t) => t !== held), { timeout: 10_000 });

/** SortableJS ignores rows that it is still animating. */
const settled = (page: Page) =>
  page.waitForFunction(() => [...document.querySelectorAll("li.item")].every((li) => !(li as any).animated));

async function handle(page: Page, title: string) {
  const box = (await page.locator(`li.item[data-id="${ids[title]}"] .drag-handle`).boundingBox())!;
  return { x: box.x + box.width / 2, y: box.y + box.height / 2 };
}

async function pickUp(page: Page, title: string) {
  const at = await handle(page, title);
  await page.mouse.move(at.x, at.y);
  await page.mouse.down();
  await page.mouse.move(at.x, at.y - 8, { steps: 4 });
  await expect(page.locator("li.item.sortable-ghost")).toHaveText(new RegExp(title));
  await page.mouse.move(at.x, at.y);
  return at;
}

/** Hold the picked up item where `title` is now, until the page shows `order`. */
async function holdOver(page: Page, title: string, order: string[]) {
  await settled(page);
  const to = await handle(page, title);
  await expect(async () => {
    await page.mouse.move(to.x, to.y + 4);
    await page.mouse.move(to.x, to.y);
    await expect(titles(page)).toHaveText(order, { timeout: 100 });
  }).toPass({ timeout: 5_000 });
  await settled(page);
  return to;
}

/** A browser repeats `dragover` while the pointer is held still, Playwright only when it moves. */
async function keepHolding(page: Page, at: { x: number; y: number }) {
  for (const offset of [1, 0, 1, 0]) await page.mouse.move(at.x, at.y + offset);
}

async function letGo(page: Page) {
  await page.mouse.up();
  await expect(page.locator("li.item.sortable-ghost")).toHaveCount(0);
}

/** Edits are sent in order, so once a later one is saved a move would be too. */
async function expectNothingSaved(page: Page, before: Record<string, string>) {
  await addItem(page, "Later");
  await expect.poll(async () => Object.keys(await savedPositions())).toContain("Later");
  const { Later: _, ...after } = await savedPositions();
  expect(after).toEqual(before);
}

test.beforeEach(async ({ page }) => {
  listId = uuidv4();
  ids = {};
  const name = `Shop-${Date.now()}`;
  token = await apiCreateListWithToken(listId, name);
  await peer(add("Apples", "a0"), add("Eggs", "a0V", true), add("Bread", "a1"), add("Cheese", "a2"), add("Dill", "a3"));
  await page.goto("/");
  await waitForApp(page);
  await seedListWithToken(page, listId, name, token);
  await page.goto(`/list/${listId}`);
  await page.waitForSelector('.todoapp[data-ws-state="authenticated"]', { timeout: 15_000 });
  await expectOrder(page, ["Apples", "Bread", "Cheese", "Dill"]);
});

type Change = { what: string; mutation: () => unknown; order: string[] };

const whileHeld: Change[] = [
  { what: "unticks an item right above it", mutation: () => untick("Eggs"), order: ["Apples", "Eggs", "Bread", "Cheese", "Dill"] },
  { what: "moves an item from below to right above it", mutation: () => move("Dill", "a0V"), order: ["Apples", "Dill", "Bread", "Cheese"] },
  { what: "adds an item at the top", mutation: () => add("Figs", "Zz"), order: ["Figs", "Apples", "Bread", "Cheese", "Dill"] },
  { what: "ticks the item above it", mutation: () => tick("Apples"), order: ["Bread", "Cheese", "Dill"] },
  { what: "deletes the item above it", mutation: () => remove("Apples"), order: ["Bread", "Cheese", "Dill"] },
  { what: "moves the item above it to the end", mutation: () => move("Apples", "a4"), order: ["Bread", "Cheese", "Dill", "Apples"] },
  { what: "moves the same item to the end", mutation: () => move("Bread", "a4"), order: ["Apples", "Cheese", "Dill", "Bread"] },
  { what: "adds an item right below it", mutation: () => add("Figs", "a1V"), order: ["Apples", "Bread", "Figs", "Cheese", "Dill"] },
  { what: "deletes the item below it", mutation: () => remove("Cheese"), order: ["Apples", "Bread", "Dill"] },
];
for (const { what, mutation, order } of whileHeld) {
  test(`letting go of an unmoved item saves nothing when someone else ${what}`, async ({ page }) => {
    const at = await pickUp(page, "Bread");
    await peer(mutation());
    await expectOthers(page, order);
    const before = await savedPositions();
    await keepHolding(page, at);
    await letGo(page);
    await expectNothingSaved(page, before);
    await expectOrder(page, [...order, "Later"]);
  });
}

test("an item dragged away and back counts as unmoved", async ({ page }) => {
  const at = await pickUp(page, "Bread");
  await holdOver(page, "Cheese", ["Apples", "Cheese", "Bread", "Dill"]);
  await holdOver(page, "Cheese", ["Apples", "Bread", "Cheese", "Dill"]);
  await page.mouse.move(at.x, at.y);
  await peer(untick("Eggs"));
  await expectOthers(page, ["Apples", "Eggs", "Cheese", "Dill"]);
  const before = await savedPositions();
  await letGo(page);
  await expectNothingSaved(page, before);
  await expectOrder(page, ["Apples", "Eggs", "Bread", "Cheese", "Dill", "Later"]);
});

const whileMoved: Change[] = [
  { what: "ticks an item above", mutation: () => tick("Apples"), order: ["Cheese", "Bread", "Dill"] },
  { what: "adds an item at the top", mutation: () => add("Figs", "Zz"), order: ["Figs", "Apples", "Cheese", "Bread", "Dill"] },
  { what: "unticks an item above its old place", mutation: () => untick("Eggs"), order: ["Apples", "Eggs", "Cheese", "Bread", "Dill"] },
  { what: "adds an item at the end", mutation: () => add("Figs", "a4"), order: ["Apples", "Cheese", "Bread", "Dill", "Figs"] },
];
for (const { what, mutation, order } of whileMoved) {
  test(`a moved item lands between the neighbours it was put between when someone else ${what}`, async ({ page }) => {
    await pickUp(page, "Bread");
    const at = await holdOver(page, "Cheese", ["Apples", "Cheese", "Bread", "Dill"]);
    await peer(mutation());
    await expectOthers(page, order);
    await keepHolding(page, at);
    await letGo(page);
    await expect.poll(async () => (await savedPositions())["Bread"]).toBe("a2V");
    await expectOrder(page, order);
  });
}

test("a held item can still be moved after someone else changed the list", async ({ page }) => {
  const at = await pickUp(page, "Bread");
  await peer(tick("Apples"), add("Figs", "Zz"), untick("Eggs"));
  await expectOthers(page, ["Figs", "Eggs", "Cheese", "Dill"]);
  await keepHolding(page, at);
  await holdOver(page, "Dill", ["Figs", "Eggs", "Cheese", "Dill", "Bread"]);
  await letGo(page);
  await expect.poll(async () => (await savedPositions())["Bread"]).toBe("a4");
  await expectOrder(page, ["Figs", "Eggs", "Cheese", "Dill", "Bread"]);
});

test("a held item can still be moved when it was sliding to its place as the list changed", async ({ page }) => {
  await pickUp(page, "Dill");
  await holdOver(page, "Bread", ["Apples", "Dill", "Bread", "Cheese"]);
  // SortableJS slides a row like this, but for too short a time to change the list in.
  const held = page.locator("li.item.sortable-ghost");
  await held.evaluate((row: HTMLElement) => (row.style.transform = `translateY(${row.offsetHeight}px)`));
  await peer(tick("Apples"));
  await expectOthers(page, ["Bread", "Cheese"], "Dill");
  await held.evaluate((row: HTMLElement) => (row.style.transform = ""));
  await holdOver(page, "Cheese", ["Bread", "Cheese", "Dill"]);
  await letGo(page);
  await expectOrder(page, ["Bread", "Cheese", "Dill"]);
});

test("scrolling still moves a held item after someone else changed the list", async ({ page }) => {
  await peer(...[..."bcdefghijklmnopqrstuvwxyz"].map((c) => add(`Row ${c}`, `a1${c}`)));
  await expect(page.locator("li.item")).toHaveCount(29, { timeout: 10_000 });
  const at = await pickUp(page, "Bread");
  await peer(tick("Apples"));
  await expect(page.locator("li.item")).toHaveCount(28, { timeout: 10_000 });
  await page.evaluate(() => window.scrollBy(0, 300));
  await expect(async () => {
    await keepHolding(page, at);
    expect(await titles(page).first().textContent()).not.toBe("Bread");
  }).toPass({ timeout: 5_000 });
  await letGo(page);
  const order = await titles(page).allTextContents();
  await expect.poll(async () => (await savedPositions())["Bread"]).not.toBe("a1");
  await page.reload();
  await expectOrder(page, order);
});
