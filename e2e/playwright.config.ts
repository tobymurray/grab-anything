import { defineConfig, devices } from "@playwright/test";

// Ports are shared with global-setup.ts via the same env vars so that a second
// runner (or a developer with something else on 17380) can pick different ones:
//   E2E_BACKEND_PORT=18301 E2E_FRONTEND_PORT=18380 npx playwright test
const FRONTEND_PORT = Number(process.env.E2E_FRONTEND_PORT ?? 17380);

export default defineConfig({
  testDir: "./tests",
  // The whole suite shares one backend + one trunk dev server started in
  // global-setup, and several specs assert on server-side state, so tests must
  // run serially.
  fullyParallel: false,
  forbidOnly: !!process.env.CI,
  retries: 0,
  workers: 1,
  timeout: 60_000,
  reporter: process.env.CI
    ? [["list"], ["html", { open: "never", outputFolder: "playwright-report" }]]
    : "list",
  globalSetup: "./global-setup.ts",
  globalTeardown: "./global-teardown.ts",

  use: {
    baseURL: `http://localhost:${FRONTEND_PORT}`,
    trace: "retain-on-failure",
    screenshot: "only-on-failure",
    // Capture console messages — tests read from page.on('console', ...)
  },

  projects: [
    {
      name: "firefox",
      use: { ...devices["Desktop Firefox"] },
    },
    {
      name: "webkit",
      use: { ...devices["Desktop Safari"] },
    },
    {
      name: "chromium",
      use: { ...devices["Desktop Chrome"] },
    },
  ],
});
