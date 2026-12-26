import { test, expect, type Page } from "@playwright/test";
import * as fs from "fs";
import * as http from "http";
import type { AddressInfo } from "net";
import * as path from "path";

const WORKER = fs.readFileSync(path.resolve(__dirname, "../../crates/frontend/public/service-worker.js"), "utf8");
const DAY = "max-age=86400";

/** A site that serves the real service worker and a stand-in for the app. */
class Site {
  release = "old";
  unreachable: (path: string) => boolean = () => false;
  private server = http.createServer((req, res) => {
    const url = req.url!;
    if (this.unreachable(url)) return void req.socket.destroy();
    const script = `/frontend-${this.release === "old" ? "aaa" : "bbb"}.js`;
    const send = (type: string, body: string, cacheControl: string) =>
      res.writeHead(200, { "Content-Type": type, "Cache-Control": cacheControl }).end(body);
    if (url === "/service-worker.js") {
      send("text/javascript", WORKER.replace(/^const VERSION = .*/m, `const VERSION = '${this.release}';`), "no-store");
    } else if (url === "/" || url === "/index.html") {
      send("text/html", `<!DOCTYPE html><h1></h1><script src="${script}"></script>`, DAY);
    } else if (url === script) {
      send("text/javascript", `document.querySelector("h1").textContent = "${this.release}"`, DAY);
    } else if (url.startsWith("/public/")) {
      send("text/plain", this.release, DAY);
    } else {
      res.writeHead(404).end();
    }
  });

  async start(): Promise<string> {
    await new Promise<void>((resolve) => this.server.listen(0, "127.0.0.1", resolve));
    return `http://127.0.0.1:${(this.server.address() as AddressInfo).port}/`;
  }

  stop() {
    this.server.closeAllConnections();
    this.server.close();
  }
}

async function installFirstRelease(page: Page, url: string) {
  await page.goto(url);
  await page.evaluate(async () => {
    await fetch("/public/style.css");
    const controlled = new Promise((resolve) =>
      navigator.serviceWorker.addEventListener("controllerchange", resolve, { once: true })
    );
    await navigator.serviceWorker.register("/service-worker.js", { updateViaCache: "none" });
    await controlled;
  });
}

/** Returns the state the new worker ends up in. */
function update(page: Page): Promise<string> {
  return page.evaluate(async () => {
    const registration = await navigator.serviceWorker.ready;
    const settled = new Promise<string>((resolve) =>
      registration.addEventListener("updatefound", () => {
        const worker = registration.installing!;
        worker.addEventListener("statechange", () => {
          if (worker.state === "activated" || worker.state === "redundant") resolve(worker.state);
        });
      })
    );
    await registration.update();
    return settled;
  });
}

test.describe("Service worker updates", () => {
  let site: Site;
  let url: string;

  test.beforeEach(async () => {
    site = new Site();
    url = await site.start();
  });
  test.afterEach(() => site.stop());

  test("an update replaces files the browser still has in its HTTP cache", async ({ page }) => {
    await installFirstRelease(page, url);
    site.release = "new";
    expect(await update(page)).toBe("activated");

    site.unreachable = () => true;
    await page.reload();
    await expect(page.locator("h1")).toHaveText("new");
    expect(await page.evaluate(async () => (await caches.match("/public/style.css"))?.text())).toBe("new");
    expect(await page.evaluate(() => caches.keys())).toEqual(["grab-anything-new"]);
  });

  test("an update that cannot read index.html leaves the installed release usable offline", async ({ page }) => {
    await installFirstRelease(page, url);
    site.release = "new";
    site.unreachable = (path) => path === "/index.html";
    expect(await update(page)).toBe("redundant");

    site.unreachable = () => true;
    await page.reload();
    await expect(page.locator("h1")).toHaveText("old");
  });
});
