import { v4 as uuidv4 } from "uuid";
import { test, expect, addItem, apiCreateListWithToken, backendUrl } from "../fixtures/base";

test("without token checks, changes made elsewhere arrive and every list can be edited", async ({ page, backendControl }) => {
  await backendControl.stop();
  process.env.BOOTSTRAP_AUTH = "off";
  try {
    await backendControl.start();

    const add = async (listId: string, token: string, title: string, position: string) => {
      const item = { id: uuidv4(), list_id: listId, title, completed: false, position, updated_at: 1000 };
      const response = await fetch(backendUrl("sync"), {
        method: "POST",
        headers: { "Content-Type": "application/json", Authorization: `Bearer ${token}` },
        body: JSON.stringify({ mutations: [{ ItemAdd: item }], since: null, protocol: 3 }),
      });
      expect(response.status).toBe(200);
    };
    // The cursor then differs from the shared list's own numbering.
    const other = uuidv4();
    const otherToken = await apiCreateListWithToken(other, "Other");
    for (let i = 0; i < 10; i++) await add(other, otherToken, `Filler ${i}`, "a0");

    const listId = uuidv4();
    const token = await apiCreateListWithToken(listId, "Shared");
    await add(listId, token, "Milk", "a0");
    await page.goto(`/join#${token}`);
    await page.locator("button.join-accept").click();
    const titles = page.locator("li.item .summary-text");
    await expect(titles).toHaveText(["Milk"], { timeout: 15_000 });
    // Until the first round is over, that brings the change too.
    await page.waitForTimeout(2_000);

    await add(listId, token, "Bread", "a1");
    await expect(titles).toHaveText(["Milk", "Bread"], { timeout: 3_000 });

    await backendControl.stop();
    await page.waitForTimeout(3_000);
    await backendControl.start();
    await add(listId, token, "Eggs", "a2");
    await expect(titles).toHaveText(["Milk", "Bread", "Eggs"], { timeout: 10_000 });

    // Long enough for the rounds in which the device registers the lists it was sent.
    await page.waitForTimeout(8_000);
    await page.goto(`/list/${other}`);
    await expect(titles).toHaveCount(10);
    await addItem(page, "Mine");
    await page.waitForTimeout(6_000);
    await page.reload();
    await expect(titles.filter({ hasText: "Mine" })).toBeVisible();
  } finally {
    delete process.env.BOOTSTRAP_AUTH;
    await backendControl.stop();
    await backendControl.start();
  }
});
