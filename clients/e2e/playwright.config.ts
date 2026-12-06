// Desktop E2E (plan §5.1): Chromium on the built web/dist with a fake window.ut (harness/bridge.ts) against the real
// relay + hub of scripts/clients-e2e-hub.ts. Every test gets its own hub on a loopback port the OS picks and its own
// browser context; nothing reaches a running UnTread instance. Run from clients/: npm run e2e
import { defineConfig, devices } from '@playwright/test'

export default defineConfig({
  testDir: './tests',
  outputDir: './test-results',
  timeout: 60_000,
  expect: { timeout: 10_000 },
  fullyParallel: true,
  forbidOnly: !!process.env.CI,
  retries: 0,
  workers: process.env.CI ? 2 : undefined,
  reporter: process.env.CI ? [['list'], ['html', { open: 'never', outputFolder: './playwright-report' }]] : 'list',
  use: {
    // the desktop window's minimum is 820 px wide; this is a usual laptop window
    viewport: { width: 1280, height: 800 },
    locale: 'zh-CN',
    timezoneId: 'Asia/Shanghai',
    trace: 'retain-on-failure',
    screenshot: 'only-on-failure',
  },
  projects: [{ name: 'chromium', use: { ...devices['Desktop Chrome'], viewport: { width: 1280, height: 800 } } }],
})
