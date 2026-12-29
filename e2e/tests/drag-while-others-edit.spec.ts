// A drag ends as if what someone else did during it had come in just after it, but an item that is now hidden is not moved.
import {
  test, expect, waitForApp, seedListWithToken, apiCreateListWithToken, backendUrl, addItem,
} from "../fixtures/base";
import type { Page } from "@playwright/test";
import { v4 as uuidv4 } from "uuid";

let listId: string, token: string, ids: Record<string, string>, received: string[], errors: string[];

async function peer(...mutations: any[]) {
  const seen = received.length;
  const res = await fetch(backendUrl("sync"), {
    method: "POST",
    headers: { "Content-Type": "application/json", Authorization: `Bearer ${token}` },
    body: JSON.stringify({ mutations, since: 0, device_id: "peer", protocol: 3 }),
  });
  expect(res.status).toBe(200);
  return seen + mutations.length;
}
/** Also waits until the page has received them, though the list may not show them yet. */
async function peerArrived(page: Page, ...mutations: any[]) {
  const count = await peer(...mutations);
  await expect.poll(() => received.length, { timeout: 10_000 }).toBeGreaterThanOrEqual(count);
  await page.waitForTimeout(150);
}
const add = (title: string, position: string, completed = false) => ({
  ItemAdd: { id: (ids[title] = uuidv4()), list_id: listId, title, completed, position, updated_at: Date.now() },
});
const set = (title: string, field: unknown) => ({ ItemSet: { id: ids[title], list_id: listId, field, updated_at: Date.now() } });
const move = (title: string, position: string) => set(title, { Position: position });
const tick = (title: string) => set(title, { Completed: true });
const untick = (title: string) => set(title, { Completed: false });
const remove = (title: string) => ({ ItemDelete: { id: ids[title], list_id: listId } });
const rowsBToZ = () => [..."bcdefghijklmnopqrstuvwxyz"].map((c) => add(`Row ${c}`, `a1${c}`));

async function saved(): Promise<Record<string, string>> {
  const res = await fetch(backendUrl("items"), { headers: { Authorization: `Bearer ${token}` } });
  return Object.fromEntries(((await res.json()) as any[]).map((i) => [i.title, i.position]));
}
const titles = (page: Page) => page.locator("li.item:not(.sortable-fallback) .summary-text");
const expectOrder = (page: Page, order: string[]) => expect(titles(page)).toHaveText(order, { timeout: 10_000 });
const settled = (page: Page) =>
  page.waitForFunction(() => [...document.querySelectorAll("li.item")].every((li) => !(li as any).animated));
type At = { x: number; y: number };
async function handle(page: Page, title: string): Promise<At> {
  const box = (await page.locator(`li.item[data-id="${ids[title]}"] .drag-handle`).boundingBox())!;
  return { x: box.x + box.width / 2, y: box.y + box.height / 2 };
}
async function pickUp(page: Page, title: string) {
  await settled(page);
  await page.locator(`li.item[data-id="${ids[title]}"]`).scrollIntoViewIfNeeded();
  const at = await handle(page, title);
  await page.mouse.move(at.x, at.y);
  await page.mouse.down();
  await page.mouse.move(at.x, at.y - 8, { steps: 4 });
  await expect(page.locator("li.item.sortable-ghost")).toHaveText(new RegExp(title));
  await page.mouse.move(at.x, at.y);
  return at;
}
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
async function keepHolding(page: Page, at: At) {
  for (const offset of [1, 0, 1, 0]) await page.mouse.move(at.x, at.y + offset);
}
async function letGo(page: Page) {
  await page.mouse.up();
  await expect(page.locator("li.item.sortable-ghost")).toHaveCount(0);
}
async function expectNothingSaved(page: Page, before: Record<string, string>) {
  await addItem(page, "Later");
  await expect.poll(async () => Object.keys(await saved())).toContain("Later");
  const { Later: _, ...after } = await saved();
  expect(after).toEqual(before);
}
async function dragStillWorks(page: Page, title: string, over: string, order: string[]) {
  await pickUp(page, title);
  await holdOver(page, over, order);
  await letGo(page);
  await expectOrder(page, order);
}

test.beforeEach(async ({ page }) => {
  [listId, ids, received, errors] = [uuidv4(), {}, [], []];
  page.on("websocket", (ws) => ws.on("framereceived", (f) => { if (String(f.payload).includes('"Mutated"')) received.push(String(f.payload)); }));
  page.on("pageerror", (e) => errors.push(String(e)));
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
test.afterEach(() => expect(errors).toEqual([]));

const changes: { what: string; mutations: () => any[]; unmoved: string[]; moved: string[] }[] = [
  { what: "unticks an item right above", mutations: () => [untick("Eggs")], unmoved: ["Apples", "Eggs", "Bread", "Cheese", "Dill"], moved: ["Apples", "Eggs", "Cheese", "Bread", "Dill"] },
  { what: "moves an item to right above", mutations: () => [move("Dill", "a0V")], unmoved: ["Apples", "Dill", "Bread", "Cheese"], moved: ["Apples", "Dill", "Cheese", "Bread"] },
  { what: "adds at the top", mutations: () => [add("Figs", "Zz")], unmoved: ["Figs", "Apples", "Bread", "Cheese", "Dill"], moved: ["Figs", "Apples", "Cheese", "Bread", "Dill"] },
  { what: "adds at the end", mutations: () => [add("Figs", "a4")], unmoved: ["Apples", "Bread", "Cheese", "Dill", "Figs"], moved: ["Apples", "Cheese", "Bread", "Dill", "Figs"] },
  { what: "adds right below", mutations: () => [add("Figs", "a1V")], unmoved: ["Apples", "Bread", "Figs", "Cheese", "Dill"], moved: ["Apples", "Figs", "Cheese", "Bread", "Dill"] },
  { what: "ticks the item above", mutations: () => [tick("Apples")], unmoved: ["Bread", "Cheese", "Dill"], moved: ["Cheese", "Bread", "Dill"] },
  { what: "deletes the item above", mutations: () => [remove("Apples")], unmoved: ["Bread", "Cheese", "Dill"], moved: ["Cheese", "Bread", "Dill"] },
  { what: "deletes the item below", mutations: () => [remove("Cheese")], unmoved: ["Apples", "Bread", "Dill"], moved: ["Apples", "Bread", "Dill"] },
  { what: "moves the first item to the end", mutations: () => [move("Apples", "a4")], unmoved: ["Bread", "Cheese", "Dill", "Apples"], moved: ["Cheese", "Bread", "Dill", "Apples"] },
  { what: "moves the same item to the end", mutations: () => [move("Bread", "a4")], unmoved: ["Apples", "Cheese", "Dill", "Bread"], moved: ["Apples", "Cheese", "Bread", "Dill"] },
  { what: "ticks above and adds at the end", mutations: () => [tick("Apples"), add("Figs", "a4")], unmoved: ["Bread", "Cheese", "Dill", "Figs"], moved: ["Cheese", "Bread", "Dill", "Figs"] },
];
for (const { what, mutations, unmoved, moved } of changes) {
  test(`unmoved: someone else ${what}`, async ({ page }) => {
    const at = await pickUp(page, "Bread");
    await peerArrived(page, ...mutations());
    const before = await saved();
    await keepHolding(page, at);
    await letGo(page);
    await expectNothingSaved(page, before);
    await expectOrder(page, [...unmoved, "Later"]);
  });
  test(`moved: someone else ${what}`, async ({ page }) => {
    await pickUp(page, "Bread");
    const at = await holdOver(page, "Cheese", ["Apples", "Cheese", "Bread", "Dill"]);
    await peerArrived(page, ...mutations());
    await keepHolding(page, at);
    await letGo(page);
    await expect.poll(async () => (await saved())["Bread"]).not.toBe("a1");
    await expectOrder(page, moved);
    await page.reload();
    await expectOrder(page, moved);
  });
}

for (const { what, mutation } of [
  { what: "deletes", mutation: () => remove("Bread") },
  { what: "ticks", mutation: () => tick("Bread") },
]) {
  for (const how of ["unmoved", "moved", "moved after", "dropped outside the list", "pressed"]) {
    test(`${how}: someone else ${what} the held item`, async ({ page }) => {
      const at = how === "pressed" ? await handle(page, "Bread") : await pickUp(page, "Bread");
      if (how === "pressed") {
        await page.mouse.move(at.x, at.y);
        await page.mouse.down();
      }
      if (how === "moved") await holdOver(page, "Cheese", ["Apples", "Cheese", "Bread", "Dill"]);
      await peerArrived(page, mutation());
      if (how === "moved after") await holdOver(page, "Cheese", ["Apples", "Cheese", "Bread", "Dill"]);
      if (how === "dropped outside the list") await page.mouse.move(at.x, 5, { steps: 5 });
      const before = await saved();
      await letGo(page);
      await expectOrder(page, ["Apples", "Cheese", "Dill"]);
      await expectNothingSaved(page, before);
      await dragStillWorks(page, "Apples", "Cheese", ["Cheese", "Apples", "Dill", "Later"]);
    });
  }
}

test("ticked and unticked during a drag", async ({ page }) => {
  await pickUp(page, "Bread");
  await holdOver(page, "Cheese", ["Apples", "Cheese", "Bread", "Dill"]);
  await peerArrived(page, tick("Bread"));
  await peerArrived(page, untick("Bread"));
  await letGo(page);
  await expectOrder(page, ["Apples", "Cheese", "Bread", "Dill"]);
  await expect.poll(async () => (await saved())["Bread"]).toBe("a2V");
});

test("ticked during a drag while the filter shows ticked items", async ({ page }) => {
  await page.locator(".filters a", { hasText: "All" }).click();
  await expectOrder(page, ["Apples", "Eggs", "Bread", "Cheese", "Dill"]);
  await pickUp(page, "Bread");
  await holdOver(page, "Cheese", ["Apples", "Eggs", "Cheese", "Bread", "Dill"]);
  await peerArrived(page, tick("Bread"));
  await letGo(page);
  await expect.poll(async () => (await saved())["Bread"]).toBe("a2V");
  await expectOrder(page, ["Apples", "Eggs", "Cheese", "Bread", "Dill"]);
});

test("nothing moves on screen until the held item is let go", async ({ page }) => {
  await pickUp(page, "Bread");
  await peerArrived(page, tick("Apples"), add("Figs", "Zz"), remove("Dill"));
  await expectOrder(page, ["Apples", "Bread", "Cheese", "Dill"]);
  await letGo(page);
  await expectOrder(page, ["Figs", "Bread", "Cheese"]);
});

test("the list changes twice, and the item can still be moved", async ({ page }) => {
  await pickUp(page, "Bread");
  await peerArrived(page, tick("Apples"), add("Figs", "Zz"));
  await peerArrived(page, untick("Eggs"));
  await holdOver(page, "Dill", ["Apples", "Cheese", "Dill", "Bread"]);
  await letGo(page);
  await expect.poll(async () => (await saved())["Bread"]).toBe("a4");
  await expectOrder(page, ["Figs", "Eggs", "Cheese", "Dill", "Bread"]);
});

for (const scrolled of ["in the middle", "to its end"]) {
  test(`a long list scrolled ${scrolled}`, async ({ page }) => {
    await peer(...rowsBToZ());
    await expect(page.locator("li.item")).toHaveCount(29, { timeout: 10_000 });
    await page.evaluate((end) => window.scrollTo(0, end ? document.documentElement.scrollHeight : 700), scrolled === "to its end");
    const at = await pickUp(page, scrolled === "to its end" ? "Cheese" : "Row n");
    await peerArrived(page, tick("Row b"), move("Row l", "Zz"), tick("Dill"));
    let before = await saved();
    await keepHolding(page, at);
    await letGo(page);
    await expect(page.locator("li.item")).toHaveCount(27, { timeout: 10_000 });
    await expectNothingSaved(page, before);
    await pickUp(page, "Row n");
    await peerArrived(page, tick("Row c"));
    const to = await handle(page, "Row o");
    await page.mouse.move(to.x, to.y, { steps: 12 });
    for (let i = 0; i < 8; i++) { await page.waitForTimeout(50); await page.mouse.move(to.x, to.y + (i % 2)); }
    await letGo(page);
    await expect.poll(async () => (await saved())["Row n"]).toBe("a1oV");
  });
}

test("unmoved: someone else gives the item above a long name", async ({ page }) => {
  test.fail(true, "Issue #60: the rows shift although the list does not change");
  const at = await pickUp(page, "Bread");
  await peerArrived(page, set("Apples", { Title: "the small red ones ".repeat(12).trim() }));
  const before = await saved();
  await keepHolding(page, at);
  await letGo(page);
  await expectNothingSaved(page, before);
});

test("unmoved: the connection drops", async ({ page, context }) => {
  test.fail(true, "Issue #60");
  const at = await pickUp(page, "Bread");
  const before = await saved();
  await context.setOffline(true);
  await expect(page.locator(".offline-banner")).toBeVisible();
  await keepHolding(page, at);
  await letGo(page);
  await context.setOffline(false);
  await expectNothingSaved(page, before);
});

test("leaving the list in the middle of a drag, and dragging again after coming back", async ({ page }) => {
  await page.goto("/");
  await waitForApp(page);
  await page.getByText(/^Shop-/).first().click();
  await expectOrder(page, ["Apples", "Bread", "Cheese", "Dill"]);
  await pickUp(page, "Bread");
  await page.evaluate(() => history.back());
  await expect(page.locator("ul.todo-list")).toHaveCount(0);
  await page.mouse.up();
  await page.getByText(/^Shop-/).first().click();
  await expectOrder(page, ["Apples", "Bread", "Cheese", "Dill"]);
  await dragStillWorks(page, "Bread", "Cheese", ["Apples", "Cheese", "Bread", "Dill"]);
});

test("the list changes again after a release that the page never hears of", async ({ page }) => {
  await page.evaluate(() => {
    for (const up of ["pointerup", "mouseup"]) window.addEventListener(up, (e) => e.stopImmediatePropagation(), { capture: true, once: true });
  });
  const at = await handle(page, "Bread");
  await page.mouse.move(at.x, at.y);
  await page.mouse.down();
  await page.mouse.up();
  await peerArrived(page, tick("Apples"));
  await expectOrder(page, ["Apples", "Bread", "Cheese", "Dill"]);
  await page.mouse.move(at.x, at.y + 5);
  await expectOrder(page, ["Bread", "Cheese", "Dill"]);
});

async function finger(page: Page, type: string, { x, y }: At) {
  await page.evaluate(({ type, x, y }) => {
    const target = document.elementFromPoint(x, y) ?? document.body;
    target.dispatchEvent(new PointerEvent(type, { bubbles: true, cancelable: true, pointerType: "touch", isPrimary: true, clientX: x, clientY: y }));
  }, { type, x, y });
}
for (const end of ["pointerup", "pointercancel"]) {
  test(`with a finger, ending in ${end}`, async ({ page, browserName }) => {
    test.skip(browserName === "webkit", "SortableJS does not use pointer events in desktop Safari.");
    const [at, to] = [await handle(page, "Bread"), await handle(page, "Cheese")];
    await finger(page, "pointerdown", at);
    await expect(page.locator("li.item.sortable-chosen")).toHaveText(/Bread/);
    await peerArrived(page, tick("Apples"));
    if (end === "pointerup") {
      await finger(page, "pointermove", { x: at.x, y: at.y + 5 });
      await finger(page, "pointermove", to);
      await expectOrder(page, ["Apples", "Cheese", "Bread", "Dill"]);
    }
    await finger(page, end, to);
    await expectOrder(page, end === "pointerup" ? ["Cheese", "Bread", "Dill"] : ["Bread", "Cheese", "Dill"]);
    await peerArrived(page, remove("Dill"));
    await expect(titles(page)).toHaveCount(2, { timeout: 10_000 });
  });
}

test("leaving the list right after touching a handle", async ({ page, browserName }) => {
  test.skip(browserName === "webkit", "SortableJS does not use pointer events in desktop Safari.");
  await page.evaluate((id) => {
    document.querySelector(`li.item[data-id="${id}"] .drag-handle`)!
      .dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, cancelable: true, pointerType: "touch", isPrimary: true }));
    document.querySelector<HTMLElement>('button[aria-label="Back to lists"]')!.click();
  }, ids["Bread"]);
  await expect(page.locator("ul.todo-list")).toHaveCount(0);
  // SortableJS counts a touch as a hold after 150 ms.
  await page.waitForTimeout(300);
});
