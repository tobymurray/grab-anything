import type { Browser, Locator, Page } from "@playwright/test";
import { v4 as uuidv4 } from "uuid";
import {
  test,
  expect,
  addItem,
  apiCreateListWithToken,
  backendUrl,
  getTokenForList,
  navigateToList,
  waitForApp,
} from "../fixtures/base";

type Permission = "read" | "write";

async function post(endpoint: string, token: string, body: unknown): Promise<Response> {
  return fetch(backendUrl(endpoint), {
    method: "POST",
    headers: { "Content-Type": "application/json", Authorization: `Bearer ${token}` },
    body: JSON.stringify(body),
  });
}

async function mint(
  listId: string,
  ownerToken: string,
  permission: Permission,
  expiresAt: number | null = null
): Promise<string> {
  const res = await post(`lists/${listId}/tokens/authorized`, ownerToken, { permission, expires_at: expiresAt });
  expect(res.status).toBe(200);
  return ((await res.json()) as { token: string }).token;
}

async function apiAddItem(ownerToken: string, title: string): Promise<string> {
  const res = await post("items", ownerToken, { title });
  expect(res.status).toBe(200);
  return ((await res.json()) as { id: string }).id;
}

async function serverTitles(token: string): Promise<string[]> {
  const res = await fetch(backendUrl("items"), { headers: { Authorization: `Bearer ${token}` } });
  expect(res.status).toBe(200);
  return ((await res.json()) as Array<{ title: string }>).map((i) => i.title);
}

async function revoke(listId: string, ownerToken: string, permission: Permission): Promise<void> {
  const headers = { Authorization: `Bearer ${ownerToken}` };
  const rows = (await (await fetch(backendUrl(`lists/${listId}/tokens`), { headers })).json()) as Array<{
    id: number;
    permission: string;
    is_current: boolean;
  }>;
  for (const row of rows.filter((r) => !r.is_current && r.permission === permission)) {
    const res = await fetch(backendUrl(`lists/${listId}/tokens/${row.id}`), { method: "DELETE", headers });
    expect(res.status).toBe(204);
  }
}

/** A server-side list with one item, "Milk". */
async function serverList(): Promise<{ listId: string; name: string; owner: string }> {
  const listId = uuidv4();
  const name = `ReadOnly-${listId.slice(0, 8)}`;
  const owner = await apiCreateListWithToken(listId, name);
  await apiAddItem(owner, "Milk");
  return { listId, name, owner };
}

async function acceptLink(page: Page, link: string): Promise<void> {
  // A goto that only changes the fragment would not reload the app.
  await page.goto("about:blank");
  await page.goto(link);
  await page.locator("button.join-accept").click({ timeout: 15_000 });
  await page.waitForSelector(".todoapp", { state: "visible", timeout: 10_000 });
}

function item(page: Page, title: string) {
  return page.locator("li.item .summary-text", { hasText: title });
}

async function newDevice(browser: Browser): Promise<Page> {
  return (await browser.newContext()).newPage();
}

async function pendingCount(page: Page): Promise<number> {
  return page.evaluate(() => JSON.parse(localStorage.getItem("pending_mutations_journal:v1") ?? "[]").length);
}

async function isStored(page: Page, listId: string): Promise<boolean> {
  return page.evaluate(
    (id) =>
      new Promise<boolean>((resolve, reject) => {
        const open = indexedDB.open("database");
        open.onerror = () => reject(open.error);
        open.onsuccess = () => {
          const get = open.result.transaction("lists").objectStore("lists").get(id);
          get.onsuccess = () => {
            open.result.close();
            resolve(get.result !== undefined);
          };
          get.onerror = () => reject(get.error);
        };
      }),
    listId
  );
}

const readOnlyBadge = ".header .read-only-badge";
const addInput = 'input[aria-label="New item"]';

async function expectWritable(page: Page): Promise<void> {
  await expect(page.locator(addInput)).toBeVisible();
  await expect(page.locator("button.access-toggle")).toBeVisible();
  await expect(page.locator(readOnlyBadge)).toHaveCount(0);
}

test.describe("Sharing from the dashboard", () => {
  // The service worker fetches API calls itself, out of reach of page.route.
  test.use({ serviceWorkers: "block" });

  /** Creates a list with one item, "Milk", and returns its card on the dashboard. */
  async function ownCard(page: Page, name: string): Promise<{ card: Locator; listId: string }> {
    const listId = await navigateToList(page, name);
    await addItem(page, "Milk");
    await page.locator("button", { hasText: "Back" }).click();
    await waitForApp(page);
    return { card: page.locator(".list-card", { hasText: name }), listId };
  }

  async function createdLink(card: Locator): Promise<string> {
    const link = card.locator(".access-link-text");
    await expect(link).toHaveValue(/\/join#/, { timeout: 15_000 });
    return link.inputValue();
  }

  /** Replaces the clipboard, which tests cannot read in every browser. Returns what was copied. */
  async function fakeClipboard(page: Page, works = true): Promise<() => Promise<string[]>> {
    await page.addInitScript((works) => {
      const copied: string[] = [];
      Object.assign(window, { copied });
      navigator.clipboard.writeText = async (text) => {
        if (!works) throw new DOMException("refused", "NotAllowedError");
        copied.push(text);
      };
    }, works);
    return () => page.evaluate(() => (window as unknown as { copied: string[] }).copied);
  }

  /** Holds back requests for a link until the returned function is called. */
  async function holdLinks(page: Page): Promise<() => void> {
    let release!: () => void;
    const released = new Promise<void>((resolve) => (release = resolve));
    await page.route("**/tokens/authorized", async (route) => {
      await released;
      await route.continue();
    });
    return release;
  }

  async function permissionOf(link: string): Promise<string> {
    const headers = { Authorization: `Bearer ${link.split("/join#")[1]}` };
    return ((await (await fetch(backendUrl("tokens/info"), { headers })).json()) as { permission: string }).permission;
  }

  test("the default link opens the list read-only", async ({ page, browser }) => {
    const copied = await fakeClipboard(page);
    const { card, listId } = await ownCard(page, `Default-${Date.now()}`);
    await card.locator("button.share-button").click();
    await expect(card.locator(".access-share-help")).toHaveText(
      "Whoever has the link can see the list, but not change it."
    );
    await card.locator("button.access-create").click();
    const link = await createdLink(card);
    await expect(card.getByRole("status")).toHaveText("Read-only link copied to the clipboard.");
    expect(await copied()).toEqual([link]);
    expect(page.url()).not.toContain("/list/");

    const sharee = await newDevice(browser);
    await sharee.goto(link);
    await expect(sharee.locator(".join-prompt")).toContainText("with read-only access", { timeout: 15_000 });
    await acceptLink(sharee, link);
    await expect(item(sharee, "Milk")).toBeVisible({ timeout: 15_000 });
    await expect(sharee.locator(readOnlyBadge)).toHaveText("Read only");
    await expect(sharee.locator(addInput)).toBeHidden();
    await expect(sharee.locator("input.toggle")).toBeDisabled();
    await sharee.locator(addInput).evaluate((i: HTMLInputElement) => {
      i.value = "Smuggled";
      i.form!.requestSubmit();
    });
    await expect(item(sharee, "Smuggled")).toHaveCount(0);
    await sharee.context().close();

    const token = link.split("/join#")[1];
    expect((await post("items", token, { title: "Smuggled" })).status).toBe(403);
    expect((await post("sync", token, { mutations: [{ ListDelete: listId }], since: 0 })).status).toBe(403);
    expect(await serverTitles(token)).toEqual(["Milk"]);
  });

  test("full control has to be chosen, says what it allows, and can edit", async ({ page, browser }) => {
    const name = `Full-${Date.now()}`;
    const { card } = await ownCard(page, name);
    await card.locator("button.share-button").click();
    await card.locator("button.access-create").click();
    expect(await permissionOf(await createdLink(card))).toBe("read");

    await card.locator("select.access-permission").selectOption("write");
    await expect(card.locator(".access-link-text")).toHaveCount(0);
    await expect(card.locator(".access-share-help")).toHaveText(
      "Whoever has the link can edit the list, delete it for everyone, create more links, and revoke anyone's access, including yours."
    );
    await card.locator("button.access-create").click();
    const link = await createdLink(card);
    await expect(card.getByRole("status")).toContainText("Full-control link");

    const sharee = await newDevice(browser);
    await sharee.goto(link);
    await expect(sharee.locator(".join-prompt")).toContainText("with full control", { timeout: 15_000 });
    await acceptLink(sharee, link);
    await expect(item(sharee, "Milk")).toBeVisible({ timeout: 15_000 });
    await expectWritable(sharee);
    await addItem(sharee, "Bread");
    await card.locator("h3 a").click();
    await expect(item(page, "Bread")).toBeVisible({ timeout: 15_000 });
    await sharee.context().close();
  });

  test("works by keyboard, and Escape closes it and returns the focus", async ({ page }) => {
    const { card } = await ownCard(page, `Keys-${Date.now()}`);
    const share = card.locator("button.share-button");
    await share.focus();
    await page.keyboard.press("Enter");
    await expect(share).toHaveAttribute("aria-expanded", "true");
    await card.locator("select.access-permission").focus();
    await expect(card.locator("select.access-permission")).toHaveAccessibleDescription(/not change it/);
    await card.locator("button.access-create").focus();
    await page.keyboard.press("Enter");
    expect(await permissionOf(await createdLink(card))).toBe("read");
    await expect(card.locator("button.access-create")).toBeFocused();

    await page.keyboard.press("Escape");
    await expect(share).toBeFocused();
    await expect(share).toHaveAttribute("aria-expanded", "false");
    await expect(card.locator(".access-share-form")).toHaveCount(0);
    expect(page.url()).not.toContain("/list/");
  });

  test("the choices cannot change while a link is being created, and changing one drops the link", async ({ page }) => {
    const { card } = await ownCard(page, `Choices-${Date.now()}`);
    const release = await holdLinks(page);
    await card.locator("button.share-button").click();
    await card.locator("select.access-permission").selectOption("write");
    await card.locator("button.access-create").click();
    await expect(card.locator("select.access-permission")).toBeDisabled();
    await expect(card.locator("select.access-lifetime")).toBeDisabled();
    release();
    expect(await permissionOf(await createdLink(card))).toBe("write");

    await card.locator("select.access-lifetime").selectOption("3600000");
    await expect(card.locator(".access-link-text")).toHaveCount(0);
  });

  test("closing the form while a link is being created leaves the clipboard alone", async ({ page }) => {
    const copied = await fakeClipboard(page);
    const { card } = await ownCard(page, `Closed-${Date.now()}`);
    const release = await holdLinks(page);
    const share = card.locator("button.share-button");
    await share.click();
    await card.locator("select.access-permission").selectOption("write");
    await card.locator("button.access-create").click();
    await page.keyboard.press("Escape");
    await share.click();
    const answered = page.waitForResponse("**/tokens/authorized");
    release();
    await (await answered).finished();

    await card.locator("button.access-create").click();
    const link = await createdLink(card);
    expect(await permissionOf(link)).toBe("read");
    expect(await copied()).toEqual([link]);
  });

  test("a link the browser did not copy can be selected by keyboard and by click", async ({ page }) => {
    await fakeClipboard(page, false);
    const { card } = await ownCard(page, `Refused-${Date.now()}`);
    await card.locator("button.share-button").click();
    const status = card.getByRole("status");
    await expect(status).toHaveCount(1);
    await expect(status).toBeEmpty();
    await card.locator("button.access-create").click();
    const link = await createdLink(card);
    await expect(status).toHaveText("Read-only link created. Copy it from here:");

    const field = card.getByRole("textbox", { name: "Share link" });
    const selected = () =>
      field.evaluate((e: HTMLInputElement) => e.value.slice(e.selectionStart!, e.selectionEnd!));
    await card.locator("button.access-create").focus();
    await page.keyboard.press("Tab");
    await expect(field).toBeFocused();
    expect(await selected()).toBe(link);
    await field.evaluate((e: HTMLInputElement) => e.setSelectionRange(0, 0));
    await field.click();
    expect(await selected()).toBe(link);
  });

  test("a drag that starts in the form and ends on the card does not open the list", async ({ page }) => {
    const { card } = await ownCard(page, `Drag-${Date.now()}`);
    await card.locator("button.share-button").click();
    const from = (await card.locator(".access-share-help").boundingBox())!;
    const to = (await card.locator(".item-count").boundingBox())!;
    await page.mouse.move(from.x + 40, from.y + from.height / 2);
    await page.mouse.down();
    await page.mouse.move(to.x + 5, to.y + 5, { steps: 5 });
    await page.mouse.up();
    await card.locator("button.access-create").click({ timeout: 5_000 });
    await createdLink(card);
    expect(page.url()).not.toContain("/list/");
  });

  test("a list made offline says why it cannot be shared, and can be once online", async ({ page }) => {
    await page.goto("/");
    await waitForApp(page);
    // Firefox's offline mode still lets requests to localhost through.
    await page.route("**/api/**", (route) => route.abort());
    await page.context().setOffline(true);
    await page.waitForFunction(() => !navigator.onLine);
    const name = `Offline-${Date.now()}`;
    await page.locator('input[aria-label="New list name"]').fill(name);
    await page.locator('input[aria-label="New list name"]').press("Enter");
    const card = page.locator(".list-card", { hasText: name });
    await card.locator("button.share-button").click();
    await card.locator("button.access-create").click();
    await expect(card.getByRole("status")).toHaveText("You are offline. Creating a link needs a connection.");
    await expect(card.locator(".access-link-text")).toHaveCount(0);

    await page.unroute("**/api/**");
    await page.context().setOffline(false);
    await card.locator("button.access-create").click();
    expect(await permissionOf(await createdLink(card))).toBe("read");
  });
});

test.describe("Read-only share links", () => {
  test("a fresh device loads the list from the owner's link and keeps it across a reload", async ({
    page,
    browser,
  }) => {
    const name = `Owner-${Date.now()}`;
    await navigateToList(page, name);
    await addItem(page, "Milk");
    await page.locator("button.access-toggle").click();
    await page.locator("select.access-permission").selectOption("read");
    await page.locator("button.access-create").click();
    const link = page.locator(".access-link-text");
    await expect(link).toHaveValue(/\/join#/, { timeout: 15_000 });

    const sharee = await newDevice(browser);
    await acceptLink(sharee, await link.inputValue());
    await expect(item(sharee, "Milk")).toBeVisible({ timeout: 15_000 });
    await expect(sharee.locator(".header h1")).toHaveText(name);

    await sharee.reload();
    await expect(item(sharee, "Milk")).toBeVisible({ timeout: 15_000 });
    await expect(sharee.locator(readOnlyBadge)).toHaveText("Read only");
    await sharee.context().close();
  });

  test("changes arrive live and are caught up after being away", async ({ page }) => {
    const { listId, owner } = await serverList();
    await acceptLink(page, `/join#${await mint(listId, owner, "read")}`);
    await expect(page.locator('[data-ws-state="authenticated"]')).toBeVisible({ timeout: 15_000 });

    await apiAddItem(owner, "Live");
    await expect(item(page, "Live")).toBeVisible({ timeout: 10_000 });

    // Leaving the page closes the WebSocket; Firefox's offline mode would leave it open.
    await page.goto("about:blank");
    await apiAddItem(owner, "While away");
    const caughtUp = page.waitForRequest((r) => r.url().endsWith("/api/sync"));
    await page.goto(`/list/${listId}`);
    await expect(item(page, "While away")).toBeVisible({ timeout: 20_000 });
    await expect(item(page, "Milk")).toBeVisible();
    expect(((await caughtUp).postDataJSON() as { since: number | null }).since).toBeGreaterThan(0);
  });

  test("the list view offers no edits and queues nothing", async ({ page }) => {
    const { listId, owner } = await serverList();
    const [milk] = (await (
      await fetch(backendUrl("items"), { headers: { Authorization: `Bearer ${owner}` } })
    ).json()) as Array<{ id: string }>;
    const note = { id: milk.id, list_id: listId, field: { Notes: "Oat, two of them" }, updated_at: Date.now() + 1000 };
    expect((await post("sync", owner, { mutations: [{ ItemSet: note }], since: 0 })).status).toBe(200);
    await acceptLink(page, `/join#${await mint(listId, owner, "read")}`);
    await expect(item(page, "Milk")).toBeVisible({ timeout: 15_000 });

    await expect(page.locator(readOnlyBadge)).toHaveText("Read only");
    await expect(page.locator(addInput)).toBeHidden();
    await expect(page.locator("button.access-toggle")).toHaveCount(0);
    await expect(page.locator("button.reorder-toggle")).toHaveCount(0);
    await expect(page.locator("input.toggle")).toBeDisabled();
    await page.locator("li.item").hover();
    await expect(page.locator("button.rename-list")).toHaveCount(0);
    await expect(page.locator(".drag-handle")).toBeHidden();

    // Notes can be read, not changed.
    await item(page, "Milk").click();
    const [title, notes] = [page.locator("input.edit-title"), page.locator("textarea.edit-notes")];
    await expect(notes).toHaveValue("Oat, two of them");
    await expect(title).not.toBeEditable();
    await expect(notes).not.toBeEditable();
    await expect(page.locator("button.delete-item")).toHaveCount(0);

    // Reach past the hidden and disabled controls: the store has to refuse on its own.
    for (const field of [title, notes]) {
      await field.evaluate((f: HTMLInputElement | HTMLTextAreaElement) => (f.readOnly = false));
      await field.fill("Smuggled");
      await field.blur();
    }
    await page.locator("input.toggle").evaluate((i: HTMLInputElement) => {
      i.disabled = false;
      i.click();
    });
    await page.locator(addInput).evaluate((i: HTMLInputElement) => {
      i.value = "Smuggled";
      i.form!.requestSubmit();
    });
    await expect(item(page, "Milk")).toBeVisible();
    await expect(item(page, "Smuggled")).toHaveCount(0);
    expect(await pendingCount(page)).toBe(0);
    expect(await serverTitles(owner)).toEqual(["Milk"]);
  });

  test("removing it from the dashboard only affects this device", async ({ page }) => {
    const { listId, name, owner } = await serverList();
    await acceptLink(page, `/join#${await mint(listId, owner, "read")}`);
    await expect(item(page, "Milk")).toBeVisible({ timeout: 15_000 });
    await page.locator("button", { hasText: "Back" }).click();
    await waitForApp(page);

    const card = page.locator(".list-card", { hasText: name });
    await expect(card.locator(".read-only-badge")).toHaveText("Read only");
    await expect(card.locator("button.share-button")).toHaveCount(0);
    await card.locator("button.delete-button").click();
    await expect(card.locator(".confirm-delete")).toContainText("from this device");
    await card.locator("button.confirm-yes").click();
    await expect(card).toHaveCount(0);
    // The removal reaches storage after the card is gone.
    await expect.poll(() => getTokenForList(page, listId)).toBeNull();

    await page.reload();
    await waitForApp(page);
    await expect(page.locator(".dashboard")).toBeVisible();
    await expect(card).toHaveCount(0);
    expect(await serverTitles(owner)).toEqual(["Milk"]);
  });

  test("a device with write access keeps it when it opens a read link", async ({ page }) => {
    const { listId, owner } = await serverList();
    const write = await mint(listId, owner, "write");
    await acceptLink(page, `/join#${write}`);
    await expect(item(page, "Milk")).toBeVisible({ timeout: 15_000 });

    await acceptLink(page, `/join#${await mint(listId, owner, "read")}`);
    await expectWritable(page);
    await addItem(page, "Still allowed");
    await expect.poll(() => serverTitles(owner), { timeout: 15_000 }).toContain("Still allowed");
    expect(await getTokenForList(page, listId)).toBe(write);
  });

  test("a device keeps its permanent write token when it opens an expiring write link", async ({ page }) => {
    const { listId, owner } = await serverList();
    const permanent = await mint(listId, owner, "write");
    await acceptLink(page, `/join#${permanent}`);
    await expect(item(page, "Milk")).toBeVisible({ timeout: 15_000 });

    await acceptLink(page, `/join#${await mint(listId, owner, "write", Date.now() + 3_600_000)}`);
    await addItem(page, "Bread");
    await expect.poll(() => serverTitles(owner), { timeout: 15_000 }).toContain("Bread");
    expect(await getTokenForList(page, listId)).toBe(permanent);
  });

  test("a read-only device is upgraded by a write link", async ({ page }) => {
    const { listId, owner } = await serverList();
    await acceptLink(page, `/join#${await mint(listId, owner, "read")}`);
    await expect(page.locator(readOnlyBadge)).toBeVisible({ timeout: 15_000 });

    const write = await mint(listId, owner, "write");
    await acceptLink(page, `/join#${write}`);
    await expect(page.locator(readOnlyBadge)).toHaveCount(0, { timeout: 15_000 });
    await expectWritable(page);
    await addItem(page, "Now allowed");
    await expect.poll(() => serverTitles(owner), { timeout: 15_000 }).toContain("Now allowed");
    expect(await getTokenForList(page, listId)).toBe(write);
  });

  test("a revoked link keeps the copy but stops updates, and a new link restores them", async ({ page }) => {
    const { listId, owner } = await serverList();
    await acceptLink(page, `/join#${await mint(listId, owner, "read")}`);
    await expect(page.locator('[data-ws-state="authenticated"]')).toBeVisible({ timeout: 15_000 });
    await expect(item(page, "Milk")).toBeVisible({ timeout: 15_000 });

    await revoke(listId, owner, "read");
    const refused = page.waitForResponse((r) => r.url().endsWith("/api/sync") && r.status() === 403, {
      timeout: 20_000,
    });
    await apiAddItem(owner, "Private");
    expect(((await (await refused).json()) as { errcode: string }).errcode).toBe("TOKEN_REVOKED");
    await expect(item(page, "Milk")).toBeVisible();
    await expect(item(page, "Private")).toHaveCount(0);

    await acceptLink(page, `/join#${await mint(listId, owner, "read")}`);
    await expect(item(page, "Private")).toBeVisible({ timeout: 15_000 });
  });

  test("a device whose write access was revoked can still accept a read link", async ({ page }) => {
    const { listId, owner } = await serverList();
    await acceptLink(page, `/join#${await mint(listId, owner, "write")}`);
    await expect(item(page, "Milk")).toBeVisible({ timeout: 15_000 });
    await revoke(listId, owner, "write");
    // Edited locally after losing access, so it can never reach the server.
    await addItem(page, "Unsaved");

    await acceptLink(page, `/join#${await mint(listId, owner, "read")}`);
    await expect(page.locator(readOnlyBadge)).toBeVisible({ timeout: 15_000 });
    await expect(item(page, "Milk")).toBeVisible();
    await expect(item(page, "Unsaved")).toHaveCount(0, { timeout: 15_000 });
    expect(await serverTitles(owner)).toEqual(["Milk"]);
  });

  test("a read link accepted in one tab keeps the write access another tab just got", async ({ context }) => {
    const { listId, owner } = await serverList();
    const [first, second] = [await context.newPage(), await context.newPage()];
    // Both tabs load before either has a token.
    for (const [tab, permission] of [[first, "write"], [second, "read"]] as const) {
      await tab.goto(`/join#${await mint(listId, owner, permission)}`);
      await tab.locator("button.join-accept").waitFor({ timeout: 15_000 });
    }
    for (const tab of [first, second]) {
      await tab.locator("button.join-accept").click();
      await expect(item(tab, "Milk")).toBeVisible({ timeout: 15_000 });
    }
    for (const tab of [first, second]) {
      await tab.reload();
      await expect(item(tab, "Milk")).toBeVisible({ timeout: 15_000 });
      await expectWritable(tab);
    }
  });

  test("a list removed in one tab never comes back editable", async ({ context }) => {
    const { listId, name, owner } = await serverList();
    const open = await context.newPage();
    await acceptLink(open, `/join#${await mint(listId, owner, "read")}`);
    await expect(open.locator('[data-ws-state="authenticated"]')).toBeVisible({ timeout: 15_000 });

    const other = await context.newPage();
    await other.goto("/");
    const card = other.locator(".list-card", { hasText: name });
    await card.locator("button.delete-button").click();
    await card.locator("button.confirm-yes").click();
    await expect(card).toHaveCount(0);
    // The card goes first. A later delete would remove what the other tab saves below.
    await expect.poll(() => isStored(other, listId)).toBe(false);

    // The tab that still shows the list saves it again.
    const rename = { ListSet: { id: listId, field: { Name: "Renamed" }, updated_at: Date.now() + 1000 } };
    expect((await post("sync", owner, { mutations: [rename], since: 0 })).status).toBe(200);
    await expect(open.locator(".header h1")).toHaveText("Renamed", { timeout: 10_000 });
    await expect.poll(() => isStored(open, listId)).toBe(true);
    await open.close();

    await other.goto(`/list/${listId}`);
    await expect(other.locator(readOnlyBadge)).toBeVisible({ timeout: 15_000 });
    await expect(other.locator(addInput)).toBeHidden();
  });
});

test.describe("Several links for one list", () => {
  /** Stops only the write token presented. */
  async function revokeWriteToken(token: string): Promise<void> {
    const res = await fetch(backendUrl("tokens/revoke"), {
      method: "DELETE",
      headers: { Authorization: `Bearer ${token}` },
    });
    expect(res.ok).toBe(true);
  }

  async function acceptAll(page: Page, tokens: string[]): Promise<void> {
    for (const token of tokens) {
      await acceptLink(page, `/join#${token}`);
      await expect(item(page, "Milk")).toBeVisible({ timeout: 15_000 });
    }
    await expect(page.locator('[data-ws-state="authenticated"]')).toBeVisible({ timeout: 15_000 });
  }

  test("a read link takes over when the write link accepted after it expires", async ({ page }) => {
    const { listId, owner } = await serverList();
    const expiresAt = Date.now() + 15_000;
    await acceptAll(page, [await mint(listId, owner, "read"), await mint(listId, owner, "write", expiresAt)]);
    await expectWritable(page);
    await addItem(page, "While allowed");
    await expect.poll(() => serverTitles(owner)).toContain("While allowed");

    let sockets = 0;
    page.on("websocket", () => sockets++);
    await expect(page.locator(readOnlyBadge)).toBeVisible({ timeout: 25_000 });
    expect(Date.now()).toBeGreaterThanOrEqual(expiresAt);
    await expect(page.locator(addInput)).toBeHidden();
    await expect(page.locator(".access-lost")).toBeHidden();

    await apiAddItem(owner, "After expiry");
    await expect(item(page, "After expiry")).toBeVisible({ timeout: 10_000 });
    await page.waitForTimeout(6_000);
    expect(sockets).toBeLessThanOrEqual(1);

    await page.reload();
    await expect(page.locator(readOnlyBadge)).toBeVisible({ timeout: 15_000 });
    await expect(item(page, "After expiry")).toBeVisible();
  });

  test("edits still queued when the write link expires are reported and undone", async ({ page, backendControl }) => {
    const { listId, owner } = await serverList();
    const expiresAt = Date.now() + 12_000;
    await acceptAll(page, [await mint(listId, owner, "read"), await mint(listId, owner, "write", expiresAt)]);
    await backendControl.stop();
    await addItem(page, "Unsaved");
    await page.waitForTimeout(Math.max(0, expiresAt - Date.now()));
    await backendControl.start();

    await expect(page.locator(readOnlyBadge)).toBeVisible({ timeout: 30_000 });
    await expect(page.locator(".error-banner")).toContainText("read only");
    await expect(item(page, "Unsaved")).toHaveCount(0, { timeout: 15_000 });
    await expect(item(page, "Milk")).toBeVisible();
    expect(await pendingCount(page)).toBe(0);
    expect(await serverTitles(owner)).toEqual(["Milk"]);
  });

  test("a read link takes over when the write link is revoked", async ({ page }) => {
    const { listId, owner } = await serverList();
    const write = await mint(listId, owner, "write");
    await acceptAll(page, [await mint(listId, owner, "read"), write]);
    await expectWritable(page);

    await revokeWriteToken(write);
    await addItem(page, "Refused");
    await expect(page.locator(readOnlyBadge)).toBeVisible({ timeout: 15_000 });
    await expect(item(page, "Refused")).toHaveCount(0, { timeout: 15_000 });
    await apiAddItem(owner, "After revocation");
    await expect(item(page, "After revocation")).toBeVisible({ timeout: 10_000 });
  });

  test("the second of two write links takes over for edits when the first is revoked", async ({ page }) => {
    const { listId, owner } = await serverList();
    const first = await mint(listId, owner, "write");
    await acceptAll(page, [first, await mint(listId, owner, "write", Date.now() + 3_600_000)]);

    await revokeWriteToken(first);
    await addItem(page, "Bread");
    await expect.poll(() => serverTitles(owner), { timeout: 15_000 }).toContain("Bread");
    await expectWritable(page);
    await expect(page.locator(".error-banner")).toBeHidden();
  });

  test("the second of two write links takes over for sharing when the first is revoked", async ({ page }) => {
    const { listId, owner } = await serverList();
    const first = await mint(listId, owner, "write");
    await acceptAll(page, [first, await mint(listId, owner, "write", Date.now() + 3_600_000)]);

    await revokeWriteToken(first);
    await page.locator("button.access-toggle").click();
    await expect(page.locator(".access-row", { hasText: "this device" })).toBeVisible({ timeout: 10_000 });
    await page.locator("button.access-create").click();
    await expect(page.locator(".access-link-text")).toHaveValue(/\/join#/, { timeout: 10_000 });
  });

  test("a list whose links have all stopped working stays as a copy until a new link arrives", async ({ page }) => {
    const { listId, owner } = await serverList();
    const expiresAt = Date.now() + 12_000;
    await acceptAll(page, [await mint(listId, owner, "read"), await mint(listId, owner, "write", expiresAt)]);
    await expectWritable(page);
    await revoke(listId, owner, "read");

    const explanation = page.locator(".access-lost");
    await expect(page.locator(addInput)).toBeHidden({ timeout: 25_000 });
    await expect(explanation).toContainText("Ask for a new share link");
    await expect(item(page, "Milk")).toBeVisible();

    let syncs = 0;
    page.on("request", (r) => {
      if (r.url().endsWith("/api/sync")) syncs++;
    });
    await apiAddItem(owner, "Private");
    await page.waitForTimeout(8_000);
    expect(syncs).toBe(0);
    await expect(item(page, "Private")).toHaveCount(0);

    await page.reload();
    await expect(item(page, "Milk")).toBeVisible({ timeout: 15_000 });
    await expect(explanation).toBeVisible();
    await expect(page.locator(addInput)).toBeHidden();
    expect(syncs).toBe(0);

    await acceptLink(page, `/join#${await mint(listId, owner, "write")}`);
    await expect(item(page, "Private")).toBeVisible({ timeout: 4_000 });
    await expectWritable(page);
    await expect(explanation).toBeHidden();
  });

  test("a text still being typed when the write link expires is reported, not dropped silently", async ({ page }) => {
    const { listId, owner } = await serverList();
    const expiresAt = Date.now() + 12_000;
    await acceptAll(page, [await mint(listId, owner, "read"), await mint(listId, owner, "write", expiresAt)]);
    await item(page, "Milk").click();
    const notes = page.locator("textarea.edit-notes");
    await notes.fill("Oat, two of them");
    await expect(page.locator(readOnlyBadge)).toBeVisible({ timeout: 25_000 });
    await expect(page.locator(".error-banner")).not.toHaveClass(/visible/);

    await notes.blur();
    await expect(page.locator(".error-banner")).toContainText("read only");
    await expect(notes).toHaveValue("");
  });

  test("a token the server has lost gives way to one it knows", async ({ page }) => {
    const { listId, owner } = await serverList();
    await acceptAll(page, [await mint(listId, owner, "read")]);
    await page.evaluate(
      (id) =>
        new Promise<void>((resolve, reject) => {
          const open = indexedDB.open("database");
          open.onerror = () => reject(open.error);
          open.onsuccess = () => {
            const tx = open.result.transaction("tokens", "readwrite");
            const get = tx.objectStore("tokens").get(id);
            get.onsuccess = () => {
              get.result.tokens.push({ token: "0".repeat(32), permission: "Write", expires_at: null, rejected: false });
              tx.objectStore("tokens").put(get.result);
            };
            tx.oncomplete = () => (open.result.close(), resolve());
            tx.onerror = () => reject(tx.error);
          };
        }),
      listId
    );
    await page.reload();
    await expect(page.locator(readOnlyBadge)).toBeVisible({ timeout: 15_000 });
    await apiAddItem(owner, "Live");
    await expect(item(page, "Live")).toBeVisible({ timeout: 15_000 });
    await expect(page.locator(".access-lost")).toBeHidden();
  });

  test("links accepted in two tabs are both kept", async ({ context }) => {
    const { listId, owner } = await serverList();
    const [first, second] = [await context.newPage(), await context.newPage()];
    const expiresAt = Date.now() + 20_000;
    // Both tabs load before either has a token.
    for (const [tab, token] of [
      [first, await mint(listId, owner, "write", expiresAt)],
      [second, await mint(listId, owner, "read")],
    ] as const) {
      await tab.goto(`/join#${token}`);
      await tab.locator("button.join-accept").waitFor({ timeout: 15_000 });
    }
    for (const tab of [first, second]) {
      await tab.locator("button.join-accept").click();
      await expect(item(tab, "Milk")).toBeVisible({ timeout: 15_000 });
      await expectWritable(tab);
    }

    // The first tab never saw the read link.
    for (const tab of [first, second]) {
      await expect(tab.locator(readOnlyBadge)).toBeVisible({ timeout: 30_000 });
      await expect(tab.locator(".access-lost")).toBeHidden();
    }
    await apiAddItem(owner, "After expiry");
    for (const tab of [first, second]) await expect(item(tab, "After expiry")).toBeVisible({ timeout: 15_000 });
  });
});

test("a server briefly running with the wrong database costs no access and no edits", async ({
  page,
  backendControl,
}, testInfo) => {
  const listId = await navigateToList(page, `Mine-${Date.now()}`);
  await addItem(page, "Milk");
  await expect.poll(() => pendingCount(page), { timeout: 15_000 }).toBe(0);
  const token = (await getTokenForList(page, listId))!;

  const unknown = page.waitForResponse((r) => r.url().endsWith("/api/sync") && r.status() === 403, {
    timeout: 45_000,
  });
  await backendControl.stop();
  await backendControl.start(testInfo.outputPath("other.db"));
  expect(((await (await unknown).json()) as { errcode: string }).errcode).toBe("TOKEN_UNKNOWN");

  // An access the server may never recognise again must not be asked about all the time.
  await expect(page.locator('[data-ws-state="connected"], [data-ws-state="authenticated"]')).toBeVisible();
  await page.waitForTimeout(2_000);
  let syncs = 0;
  page.on("request", (r) => {
    if (r.url().endsWith("/api/sync")) syncs++;
  });
  await page.waitForTimeout(11_000);
  expect(syncs).toBe(0);

  await expectWritable(page);
  await expect(page.locator(".access-lost")).toBeHidden();
  await addItem(page, "Bread");
  await expect.poll(() => syncs, { timeout: 15_000 }).toBeGreaterThan(0);

  await backendControl.stop();
  await backendControl.start();
  await expect.poll(() => serverTitles(token).catch(() => []), { timeout: 45_000 }).toContain("Bread");
  await expect(page.locator(".error-banner")).not.toHaveClass(/visible/);
  await expectWritable(page);
});
