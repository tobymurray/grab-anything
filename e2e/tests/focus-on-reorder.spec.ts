// Someone else changes the list while this person is typing in it, or has a control focused.
import {
  test, expect, waitForApp, seedListWithToken, apiCreateListWithToken, backendUrl,
} from "../fixtures/base";
import { chromium, type Locator, type Page } from "@playwright/test";
import { spawn } from "child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "fs";
import { tmpdir } from "os";
import { join } from "path";
import { v4 as uuidv4 } from "uuid";

type Row = { id: string; title: string; notes: string };
let listId: string, token: string;
let ids: Record<string, string>;

/** Apply mutations as another device. */
async function peer(...mutations: unknown[]) {
  const res = await fetch(backendUrl("sync"), {
    method: "POST",
    headers: { "Content-Type": "application/json", Authorization: `Bearer ${token}` },
    body: JSON.stringify({ mutations, since: 0, device_id: "peer", protocol: 2 }),
  });
  expect(res.status).toBe(200);
}

const move = (title: string, position: string) => ({
  ItemUpdatePosition: { id: ids[title], list_id: listId, position, updated_at: Date.now() },
});
const add = (title: string, position: string) => ({
  ItemAdd: { id: (ids[title] = uuidv4()), list_id: listId, title, completed: false, position, updated_at: Date.now() },
});
const tick = (title: string) => ({
  ItemSetComplete: { id: ids[title], list_id: listId, completed: true, updated_at: Date.now() },
});
const remove = (title: string) => ({ ItemDelete: { id: ids[title], list_id: listId } });

async function saved(title: string): Promise<Row | undefined> {
  const res = await fetch(backendUrl("items"), { headers: { Authorization: `Bearer ${token}` } });
  return ((await res.json()) as Row[]).find((i) => i.id === ids[title]);
}

const row = (page: Page, title: string) => page.locator(`li.item[data-id="${ids[title]}"]`);
const expectOrder = (page: Page, titles: string[]) =>
  expect(page.locator("li.item .summary-text")).toHaveText(titles, { timeout: 10_000 });

async function openNotes(page: Page, title: string): Promise<Locator> {
  await row(page, title).locator("button.summary").click();
  const notes = row(page, title).locator("textarea");
  await notes.focus();
  return notes;
}

/** Record every event that would mean the field was left, however briefly. */
async function watchFocus(field: Locator): Promise<() => Promise<string[]>> {
  await field.evaluate((el) => {
    const seen: string[] = ((window as any).__seen = []);
    for (const type of ["blur", "focus", "compositionstart", "compositionend"]) {
      el.addEventListener(type, () => seen.push(type));
    }
  });
  return () => field.page().evaluate(() => (window as any).__seen);
}

test.beforeEach(async ({ page }) => {
  listId = uuidv4();
  ids = {};
  const name = `Shop-${Date.now()}`;
  token = await apiCreateListWithToken(listId, name);
  await peer(add("Apples", "a0"), add("Bread", "a1"), add("Cheese", "a2"), add("Dill", "a3"));
  await page.goto("/");
  await waitForApp(page);
  await seedListWithToken(page, listId, name, token);
  await page.goto(`/list/${listId}`);
  await page.waitForSelector('.todoapp[data-ws-state="authenticated"]', { timeout: 15_000 });
  await expectOrder(page, ["Apples", "Bread", "Cheese", "Dill"]);
});

type Change = { what: string; mutations: () => unknown[]; order: string[] };
const changes: Change[] = [
  { what: "the edited row moves up", mutations: () => [move("Cheese", "Zz")], order: ["Cheese", "Apples", "Bread", "Dill"] },
  { what: "the edited row moves down", mutations: () => [move("Cheese", "a4")], order: ["Apples", "Bread", "Dill", "Cheese"] },
  { what: "a neighbour moves up past it", mutations: () => [move("Dill", "Zz")], order: ["Dill", "Apples", "Bread", "Cheese"] },
  { what: "a neighbour moves down past it", mutations: () => [move("Apples", "a4")], order: ["Bread", "Cheese", "Dill", "Apples"] },
  {
    what: "several rows move in a row",
    mutations: () => [move("Cheese", "Zz"), move("Dill", "Zy"), move("Cheese", "a4"), move("Apples", "a5"), move("Bread", "a6")],
    order: ["Dill", "Cheese", "Apples", "Bread"],
  },
  {
    what: "rows are added, deleted, ticked off and moved around it",
    mutations: () => [add("Eggs", "Zz"), remove("Apples"), tick("Bread"), add("Figs", "a21"), move("Dill", "Zy")],
    order: ["Dill", "Eggs", "Cheese", "Figs"],
  },
];

for (const { what, mutations, order } of changes) {
  test(`typing goes on when ${what}`, async ({ page }) => {
    const notes = await openNotes(page, "Cheese");
    await page.keyboard.type("one three");
    for (let i = 0; i < " three".length; i++) await page.keyboard.press("ArrowLeft");
    const seen = await watchFocus(notes);

    await peer(...mutations());
    await expectOrder(page, order);
    await page.keyboard.type(" two");

    await expect(notes).toBeFocused();
    await expect(notes).toHaveValue("one two three");
    expect(await seen()).toEqual([]);
    expect((await saved("Cheese"))!.notes, "nothing is saved until the field is left").toBe("");
    await page.locator('input[placeholder="Grab anything?"]').focus();
    await expect.poll(async () => (await saved("Cheese"))!.notes).toBe("one two three");
  });
}

// A catch-up after a reconnect applies everything in one update, not one change at a time.
test("typing goes on when changes made while offline arrive together", async ({ page }) => {
  const notes = await openNotes(page, "Cheese");
  await page.keyboard.type("before");
  const seen = await watchFocus(notes);
  await page.context().setOffline(true);
  await expect(page.locator(".offline-banner")).toHaveClass(/visible/);
  await page.keyboard.type(" during");
  await peer(remove("Apples"), add("Eggs", "a3V"), move("Cheese", "Zz"));
  await page.context().setOffline(false);
  await expectOrder(page, ["Cheese", "Bread", "Dill", "Eggs"]);
  await page.keyboard.type(" after");
  await expect(notes).toHaveValue("before during after");
  expect(await seen()).toEqual([]);
});

test("a selection in the summary field survives a move and typing replaces it", async ({ page }) => {
  await row(page, "Cheese").locator("button.summary").click();
  const field = row(page, "Cheese").locator("input.edit-title");
  await field.focus();
  await field.press("End");
  await page.keyboard.type(", hard");
  await field.evaluate((el: HTMLInputElement) => el.setSelectionRange(1, 4, "backward"));
  const before = await field.evaluate((el: HTMLInputElement) => [el.value, el.selectionStart, el.selectionEnd, el.selectionDirection]);

  await peer(move("Cheese", "Zz"));
  await expectOrder(page, ["Cheese", "Apples", "Bread", "Dill"]);

  await expect(field).toBeFocused();
  expect(
    await field.evaluate((el: HTMLInputElement) => [el.value, el.selectionStart, el.selectionEnd, el.selectionDirection])
  ).toEqual(before);
  await page.keyboard.type("Z");
  await expect(field).toHaveValue(before[0]!.toString().replace(/^(.).../, "$1Z"));
  expect((await saved("Cheese"))!.title).toBe("Cheese");
});

test("the field still has the focus after a move while the tab was in the background", async ({ browserName, baseURL }) => {
  test.skip(browserName !== "chromium", "Firefox and WebKit have no devtools port to drive them by");
  // Playwright makes every page act as if it had the focus, so this browser is started without it.
  const profile = mkdtempSync(join(tmpdir(), "background-tab-"));
  const browser = spawn(chromium.executablePath(), [
    "--headless=new", "--no-sandbox", "--remote-debugging-port=0", `--user-data-dir=${profile}`,
  ], { stdio: "ignore" });
  try {
    const portFile = join(profile, "DevToolsActivePort");
    await expect.poll(() => existsSync(portFile) && readFileSync(portFile, "utf8"), { timeout: 20_000 }).toMatch(/\n/);
    const devtools = `http://127.0.0.1:${readFileSync(portFile, "utf8").split("\n")[0]}/json`;
    const openTab = async (url: string) =>
      (await (await fetch(`${devtools}/new?${url}`, { method: "PUT" })).json()) as { id: string; webSocketDebuggerUrl: string };
    const show = (tab: { id: string }) => fetch(`${devtools}/activate/${tab.id}`);

    const tab = await openTab(`${baseURL}/`);
    await show(tab);
    const socket = new WebSocket(tab.webSocketDebuggerUrl);
    await new Promise((opened) => (socket.onopen = opened));
    let calls = 0;
    const run = <A, R>(fn: (arg: A) => R, arg: A) =>
      new Promise<Awaited<R>>((resolve) => {
        const id = ++calls;
        socket.addEventListener("message", ({ data }) => {
          const reply = JSON.parse(data);
          if (reply.id === id) resolve(reply.result?.result?.value);
        });
        const expression = `(${fn})(${JSON.stringify(arg)})`;
        socket.send(JSON.stringify({ id, method: "Runtime.evaluate", params: { expression, returnByValue: true, awaitPromise: true } }));
      });
    const count = (selector: string) => run((s) => document.querySelectorAll(s).length, selector);
    const focused = () => run(() => document.activeElement!.id, null);

    await expect.poll(() => count(".dashboard"), { timeout: 20_000 }).toBe(1);
    await seedListWithToken({ evaluate: run } as unknown as Page, listId, "Shop", token);
    await run((url) => { location.href = url; }, `${baseURL}/list/${listId}`);
    await expect.poll(() => count('.todoapp[data-ws-state="authenticated"] li.item'), { timeout: 20_000 }).toBe(4);
    await run((id) => document.getElementById(id)!.click(), `summary-${ids["Cheese"]}`);
    await expect.poll(() => count("textarea")).toBe(1);
    await run(() => document.querySelector("textarea")!.focus(), null);

    await show(await openTab("about:blank"));
    await expect.poll(() => run(() => document.hasFocus(), null)).toBe(false);
    await peer(move("Cheese", "Zz"));
    await expect
      .poll(() => run(() => document.querySelector<HTMLElement>("li.item")!.dataset.id, null), { timeout: 10_000 })
      .toBe(ids["Cheese"]);
    await show(tab);
    await expect.poll(() => run(() => document.hasFocus(), null)).toBe(true);
    expect(await focused()).toBe(`notes-${ids["Cheese"]}`);
  } finally {
    browser.kill();
    if (browser.exitCode === null) await new Promise((gone) => browser.once("exit", gone));
    rmSync(profile, { recursive: true, force: true, maxRetries: 5 });
  }
});

test("an unfinished IME composition survives a move", async ({ page, browserName }) => {
  test.skip(browserName !== "chromium", "only Chromium's devtools protocol can drive an IME");
  const notes = await openNotes(page, "Cheese");
  await page.keyboard.type("x");
  const seen = await watchFocus(notes);
  const ime = await page.context().newCDPSession(page);
  await ime.send("Input.imeSetComposition", { text: "に", selectionStart: 1, selectionEnd: 1 });

  await peer(move("Cheese", "Zz"));
  await expectOrder(page, ["Cheese", "Apples", "Bread", "Dill"]);

  await ime.send("Input.imeSetComposition", { text: "にほ", selectionStart: 2, selectionEnd: 2 });
  await ime.send("Input.insertText", { text: "日本" });
  await expect(notes).toHaveValue("x日本");
  expect(await seen()).toEqual(["compositionstart", "compositionend"]);
});

for (const control of ["button.summary", "input.toggle"]) {
  test(`focus stays on ${control} when its row moves`, async ({ page }) => {
    const target = row(page, "Cheese").locator(control);
    await target.focus();
    await peer(move("Cheese", "Zz"));
    await expectOrder(page, ["Cheese", "Apples", "Bread", "Dill"]);
    await expect(target).toBeFocused();
    await peer(move("Dill", "Zy"));
    await expectOrder(page, ["Dill", "Cheese", "Apples", "Bread"]);
    await expect(target).toBeFocused();
    // The document order is the order on screen.
    await page.keyboard.press("Shift+Tab");
    await expect(row(page, control === "input.toggle" ? "Dill" : "Cheese").locator(
      control === "input.toggle" ? "button.summary" : "input.toggle"
    )).toBeFocused();
  });
}

test("focus stays on a move button when someone else moves its row", async ({ page }) => {
  await page.locator("button.reorder-toggle").click();
  const down = row(page, "Bread").locator("button.move-down");
  await down.focus();
  await peer(move("Dill", "Zz"));
  await expectOrder(page, ["Dill", "Apples", "Bread", "Cheese"]);
  await peer(move("Bread", "Zy"));
  await expectOrder(page, ["Bread", "Dill", "Apples", "Cheese"]);
  await expect(down).toBeFocused();
  await page.keyboard.press("Enter");
  await expectOrder(page, ["Dill", "Bread", "Apples", "Cheese"]);
  await expect(down).toBeFocused();
});

test("the edited row being deleted elsewhere removes it and leaves the rest usable", async ({ page }) => {
  const errors: string[] = [];
  page.on("pageerror", (e) => errors.push(e.message));
  await openNotes(page, "Cheese");
  await page.keyboard.type("too late");
  await peer(remove("Cheese"), move("Dill", "Zz"));
  await expectOrder(page, ["Dill", "Apples", "Bread"]);
  await openNotes(page, "Bread");
  await page.keyboard.type("fine");
  await expect(row(page, "Bread").locator("textarea")).toHaveValue("fine");
  expect(await saved("Cheese")).toBeUndefined();
  expect(errors).toEqual([]);
});

// Safari has long had no scroll anchoring, so the app may not lean on the browser's.
for (const anchoring of ["auto", "none"]) {
  test(`the field stays put on screen (overflow-anchor: ${anchoring})`, async ({ page }) => {
    await page.addStyleTag({ content: `* { overflow-anchor: ${anchoring} !important; }` });
    const filler = [..."bcdefghijklmnopqrstuvwxyz"].map((c) => add(`Row ${c}`, `a0${c}`));
    await peer(...filler, ...[..."bcdefghijklmnopqrstuvwxyz"].map((c) => add(`Low ${c}`, `a2${c}`)));
    await expect(page.locator("li.item")).toHaveCount(54, { timeout: 10_000 });
    const notes = await openNotes(page, "Cheese");
    await page.keyboard.type("one");
    const top = () => notes.evaluate((el) => Math.round(el.getBoundingClientRect().top));
    const settled = async () => {
      await page.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))));
      return top();
    };
    const start = await settled();

    const steps: [unknown, () => Promise<void>][] = [
      [add("Above", "Zz"), () => expect(page.locator("li.item").first()).toContainText("Above")],
      [move("Dill", "Zy"), () => expect(page.locator("li.item").first()).toContainText("Dill")],
      [remove("Apples"), () => expect(row(page, "Apples")).toHaveCount(0)],
      [move("Cheese", "a0m5"), () => expect(page.locator(`li[data-id="${ids["Row m"]}"] + li`)).toContainText("Cheese")],
    ];
    for (const [mutation, shown] of steps) {
      await peer(mutation);
      await shown();
      expect(Math.abs((await settled()) - start), JSON.stringify(mutation)).toBeLessThanOrEqual(1);
    }
    await page.keyboard.type(" two");
    await expect(notes).toHaveValue("one two");
  });
}

test("the page stays put when the edited row moves after being scrolled away from", async ({ page }) => {
  await peer(...[..."bcdefghijklmnopqrstuvwxyz"].map((c) => add(`Row ${c}`, `a2${c}`)));
  await expect(page.locator("li.item")).toHaveCount(29, { timeout: 10_000 });
  const notes = await openNotes(page, "Apples");
  // Firefox scrolls to the caret a frame after focus(), which would undo a scroll made before that.
  await page.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))));
  await row(page, "Row p").evaluate((el) => el.scrollIntoView({ block: "end" }));
  await expect(notes).not.toBeInViewport();

  await peer(move("Apples", "a4"));
  await expect(page.locator("li.item").last()).toContainText("Apples");
  await page.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))));

  await expect(row(page, "Row p")).toBeInViewport();
  await expect(notes).toBeFocused();
});

/** Pick up Dill and hold it over Bread, so that it shows second. */
async function holdDillOverBread(page: Page) {
  const at = async (title: string) => {
    const box = (await row(page, title).locator(".drag-handle").boundingBox())!;
    return { x: box.x + box.width / 2, y: box.y + box.height / 2 };
  };
  const from = await at("Dill");
  await page.mouse.move(from.x, from.y);
  await page.mouse.down();
  await page.mouse.move(from.x, from.y - 10, { steps: 5 });
  await expect(page.locator("li.item.sortable-ghost")).toHaveText(/Dill/);
  // SortableJS ignores rows that are still animating, so keep the pointer moving.
  let to = from;
  await expect(async () => {
    to = await at("Bread");
    await page.mouse.move(to.x, to.y + 4);
    await page.mouse.move(to.x, to.y);
    await expect(page.locator("li.item .summary-text")).toHaveText(["Apples", "Dill", "Bread", "Cheese"], { timeout: 100 });
  }).toPass({ timeout: 5_000 });
  return to;
}

const duringDrag = [
  { what: "moves a row", mutation: () => move("Cheese", "a0V"), shown: ["Apples", "Cheese", "Bread"] },
  { what: "adds a row above", mutation: () => add("Eggs", "Zz"), shown: ["Eggs", "Apples", "Bread", "Cheese"] },
  { what: "deletes a row above", mutation: () => remove("Apples"), shown: ["Bread", "Cheese"] },
];
for (const { what, mutation, shown } of duringDrag) {
  test(`a drag lands where it is shown when someone else ${what} during it`, async ({ page }) => {
    const pointer = await holdDillOverBread(page);
    await peer(mutation());
    await expect(page.locator("li.item:not(.sortable-ghost) .summary-text")).toHaveText(shown, { timeout: 10_000 });
    // Other rows are under the pointer now. Let SortableJS respond to that before looking.
    for (const nudge of [1, 0]) {
      await page.waitForTimeout(300);
      await page.mouse.move(pointer.x, pointer.y + nudge);
    }
    await page.waitForTimeout(300);
    const order = await page.locator("li.item .summary-text").allTextContents();
    expect(order.at(-1), "still held away from where it was picked up").not.toBe("Dill");
    await page.mouse.up();
    await expect(page.locator("li.item.sortable-ghost")).toHaveCount(0);
    await expectOrder(page, order);
    await page.reload();
    await expectOrder(page, order);
  });
}

test("walking a row down a long list in reorder mode keeps its button on screen", async ({ page }) => {
  await peer(...[..."bcdefghijklmnopqrst"].map((c) => add(`Row ${c}`, `a0${c}`)));
  await expect(page.locator("li.item")).toHaveCount(23, { timeout: 10_000 });
  await page.locator("button.reorder-toggle").click();
  const down = row(page, "Apples").locator("button.move-down");
  await down.focus();
  for (let position = 2; position <= 18; position++) {
    await page.keyboard.press("Enter");
    await expect(page.locator(".reorder-live")).toContainText(`position ${position} of 23`);
    await expect(down).toBeFocused();
    await expect(down).toBeInViewport({ ratio: 1 });
  }
});

test("rows still come, go and filter correctly after being arranged around an editor", async ({ page }) => {
  await openNotes(page, "Cheese");
  await peer(move("Dill", "Zz"), move("Cheese", "Zy"), move("Apples", "a4"));
  await expectOrder(page, ["Cheese", "Dill", "Bread", "Apples"]);
  await peer(tick("Dill"), tick("Bread"), add("Eggs", "Zx"), add("Figs", "a5"));
  await expectOrder(page, ["Eggs", "Cheese", "Apples", "Figs"]);
  const filter = (name: string) => page.locator(".filters a", { hasText: name }).click();
  await filter("Completed");
  await expectOrder(page, ["Dill", "Bread"]);
  await filter("All");
  await expectOrder(page, ["Eggs", "Cheese", "Dill", "Bread", "Apples", "Figs"]);
  await peer(...["Eggs", "Cheese", "Dill", "Bread", "Apples", "Figs"].map(remove));
  await expect(page.locator("li.item")).toHaveCount(0, { timeout: 10_000 });
  await peer(add("Grapes", "a1"), add("Ham", "a0"));
  await expectOrder(page, ["Ham", "Grapes"]);
});

test("leaving the list while changes pour in saves the text and raises no error", async ({ page }) => {
  const errors: string[] = [];
  page.on("pageerror", (e) => errors.push(e.message));
  await openNotes(page, "Cheese");
  await page.keyboard.type("kept");
  const flood = (async () => {
    for (const p of ["Zz", "a4", "Zy", "a5", "Zx", "a6", "Zw", "a7"]) await peer(move("Dill", p), move("Bread", p + "V"));
  })();
  await page.getByRole("button", { name: "Back to lists" }).click();
  await page.locator(".list-card", { hasText: "Shop-" }).click();
  await flood;
  await expectOrder(page, ["Apples", "Cheese", "Dill", "Bread"]);
  await expect.poll(async () => (await saved("Cheese"))!.notes).toBe("kept");
  expect(errors).toEqual([]);
});

test("going straight from one list to another shows the other's rows in order", async ({ page }) => {
  await openNotes(page, "Cheese");
  await page.keyboard.type("kept");
  const first = { listId, token };
  listId = uuidv4();
  token = await apiCreateListWithToken(listId, "Other");
  await peer(add("Zinc", "a0"), add("Yarn", "a1"));
  await seedListWithToken(page, listId, "Other", token);
  await page.reload();
  await page.waitForSelector('.todoapp[data-ws-state="authenticated"]', { timeout: 15_000 });
  await openNotes(page, "Cheese");
  await page.keyboard.type(" too");
  await page.evaluate((href) => {
    const link = Object.assign(document.createElement("a"), { href, id: "other", textContent: "Other" });
    document.querySelector(".header")!.append(link);
  }, `/list/${listId}`);
  await Promise.all([page.locator("#other").click(), peer(move("Zinc", "a2"), add("Xylophone", "Zz"))]);
  await expectOrder(page, ["Xylophone", "Yarn", "Zinc"]);
  ({ listId, token } = first);
  await expect.poll(async () => (await saved("Cheese"))!.notes).toBe("kept too");
});
