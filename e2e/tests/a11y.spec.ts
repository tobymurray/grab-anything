import AxeBuilder from "@axe-core/playwright";
import type { Result } from "axe-core";
import { test, expect, waitForApp, navigateToList, addItem } from "../fixtures/base";
import type { Page } from "@playwright/test";

const WCAG_22_AA_TAGS = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"];

function formatViolations(violations: Result[]): string {
  if (violations.length === 0) return "no violations";
  return violations
    .map((v) => {
      const nodes = v.nodes
        .map((n) => {
          const target = n.target.map(String).join(" ");
          const why = (n.failureSummary ?? "").replace(/\n/g, "\n        ");
          return `      - ${target}\n        ${why}`;
        })
        .join("\n");
      return [
        `  [${v.impact ?? "unknown"}] ${v.id}: ${v.help}`,
        `    ${v.helpUrl}`,
        `    ${v.nodes.length} node(s):`,
        nodes,
      ].join("\n");
    })
    .join("\n\n");
}

async function runAxe(page: Page): Promise<Result[]> {
  const results = await new AxeBuilder({ page }).withTags(WCAG_22_AA_TAGS).analyze();
  return results.violations;
}

test.describe("Accessibility (axe-core, WCAG 2.2 AA)", () => {
  test("dashboard has no WCAG 2.2 AA violations", async ({ page }) => {
    await page.goto("/");
    await waitForApp(page);
    const input = page.locator('input[placeholder="New list name..."]');
    await input.fill(`A11y-Dashboard-${Date.now()}`);
    await input.press("Enter");
    await expect(page.locator(".list-card")).not.toHaveCount(0, { timeout: 5_000 });

    const violations = await runAxe(page);
    const card = page.locator(".list-card").last();
    await card.locator("button.share-button").click();
    await card.locator("select.access-permission").selectOption("write");
    await card.locator("button.access-create").click();
    await expect(card.locator(".access-link-text")).toBeVisible({ timeout: 15_000 });
    violations.push(...(await runAxe(page)));
    expect(
      violations.length,
      `axe found ${violations.length} WCAG 2.2 AA violation(s) on the dashboard:\n\n${formatViolations(
        violations
      )}`
    ).toBe(0);
  });

  test("list view with three items has no WCAG 2.2 AA violations", async ({ page }) => {
    await navigateToList(page, `A11y-List-${Date.now()}`);
    await addItem(page, "Milk");
    await addItem(page, "Eggs");
    await addItem(page, "Bread");
    await expect(page.locator("li.item")).toHaveCount(3);

    const violations = await runAxe(page);
    await page.locator(".rename-list").click();
    await expect(page.locator("input.rename-input")).toBeFocused();
    violations.push(...(await runAxe(page)));
    expect(
      violations.length,
      `axe found ${violations.length} WCAG 2.2 AA violation(s) on the list view:\n\n${formatViolations(
        violations
      )}`
    ).toBe(0);
  });

  test("an expanded item, a completed item and the undo toast have no WCAG 2.2 AA violations", async ({ page }) => {
    await navigateToList(page, `A11y-Expanded-${Date.now()}`);
    for (const title of ["Milk", "Eggs", "Bread"]) await addItem(page, title);
    await page.locator("ul.filters a", { hasText: "All" }).click();
    await page.locator("li.item", { hasText: "Eggs" }).locator("input.toggle").click();
    const bread = page.locator("li.item", { hasText: "Bread" });
    await bread.locator("button.summary").click();
    await bread.locator("button.delete-item").click();
    await expect(page.locator(".undo-toast-btn")).toBeVisible();

    const milk = page.locator("li.item", { hasText: "Milk" });
    await milk.locator("button.summary").click();
    await milk.locator("textarea.edit-notes").fill("2 litres");
    await milk.locator("input.edit-title").focus();
    await expect(milk.locator(".notes-marker")).toBeVisible();

    const violations = await runAxe(page);
    expect(violations.length, formatViolations(violations)).toBe(0);
  });
});
