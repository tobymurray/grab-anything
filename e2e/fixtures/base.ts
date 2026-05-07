import { test as base, Page } from "@playwright/test";
import * as path from "path";
import * as fs from "fs";

export type ConsoleMessage = { type: string; text: string };

export const test = base.extend<{
  consoleMessages: ConsoleMessage[];
  snap: (name: string) => Promise<void>;
}>({
  consoleMessages: [
    async ({ page }, use) => {
      const messages: ConsoleMessage[] = [];
      page.on("console", (msg) => {
        messages.push({ type: msg.type(), text: msg.text() });
        if (msg.type() === "error") {
          console.error(`[browser error] ${msg.text()}`);
        } else if (msg.type() === "warning") {
          console.warn(`[browser warn] ${msg.text()}`);
        }
      });
      page.on("pageerror", (err) => {
        console.error(`[page error] ${err.message}`);
        messages.push({ type: "pageerror", text: err.message });
      });
      await use(messages);
    },
    { scope: "test" },
  ],

  snap: [
    async ({ page }, use) => {
      const screenshotDir = path.resolve(__dirname, "../../screenshots");
      if (!fs.existsSync(screenshotDir)) fs.mkdirSync(screenshotDir, { recursive: true });
      const fn = async (name: string) => {
        const file = path.join(screenshotDir, `${name}.png`);
        await page.screenshot({ path: file, fullPage: true });
        console.log(`[screenshot] ${file}`);
      };
      await use(fn);
    },
    { scope: "test" },
  ],
});

/** Wait for the Leptos WASM app to mount and become interactive. */
export async function waitForApp(page: Page) {
  await page.waitForSelector(".dashboard, .item-list-view", {
    state: "visible",
    timeout: 15_000,
  });
}

export { expect } from "@playwright/test";
