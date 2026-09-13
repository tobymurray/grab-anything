import AxeBuilder from "@axe-core/playwright";
import type { Result } from "axe-core";
import { test, expect, waitForApp, navigateToList, addItem } from "../fixtures/base";
import type { Page } from "@playwright/test";

// WCAG 2.2 AA. axe tags are cumulative by level, not by version, so all of
// these are needed: 2.0 A/AA, 2.1 A/AA, and the 2.2 AA additions.
// (There is no `wcag22a` tag in axe-core — 2.2 added no new level-A criteria.)
const WCAG_22_AA_TAGS = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"];

/**
 * Render axe violations so a failing run says exactly what to fix, where.
 * One block per rule: id, impact, help URL, then every offending node's
 * CSS target and axe's own explanation of what failed.
 */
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
  // No rule exclusions. `color-contrast` was pre-approved for exclusion IF it
  // fired on the purple gradient header. Observed on WebKit 2026-09-12: the
  // header passes; the rule fires instead on `.create-list-form > button`
  // (#667eea on #ffffff = 3.66:1, needs 4.5:1). That is a real defect in the
  // button colour, not a gradient false-positive, so it stays enabled and
  // must be fixed in the frontend rather than disabled here.
  const results = await new AxeBuilder({ page }).withTags(WCAG_22_AA_TAGS).analyze();
  return results.violations;
}

test.describe("Accessibility (axe-core, WCAG 2.2 AA)", () => {
  test("dashboard has no WCAG 2.2 AA violations", async ({ page }) => {
    await page.goto("/");
    await waitForApp(page);
    // Make sure there is at least one list card on the page so the card
    // markup (heading, delete button) is exercised by the scan.
    const input = page.locator('input[placeholder="New list name..."]');
    await input.fill(`A11y-Dashboard-${Date.now()}`);
    await input.press("Enter");
    await expect(page.locator(".list-card")).not.toHaveCount(0, { timeout: 5_000 });

    const violations = await runAxe(page);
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
    expect(
      violations.length,
      `axe found ${violations.length} WCAG 2.2 AA violation(s) on the list view:\n\n${formatViolations(
        violations
      )}`
    ).toBe(0);
  });
});
