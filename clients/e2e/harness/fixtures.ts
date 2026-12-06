// Playwright fixtures: import { test, expect } from '../harness/fixtures.ts' in a spec.
//   hub    a fresh relay + hub + fake node for this test (scripts/clients-e2e-hub.ts)
//   main   the fake desktop main process behind window.ut (bridge.ts), installed on this test's context
//   app    the page, web/dist loaded with the fake bridge, not paired
//   paired the same page after pairing with the hub through the welcome screen, connected (live)
import { test as base, expect, type Page } from '@playwright/test'
import { FakeMain } from './bridge.ts'
import { Hub } from './hub.ts'
import { serveDist } from './serve.ts'

/** Pair through the welcome screen with a fresh code from the hub, then wait until the connection is live. */
export async function pairThroughUi(page: Page, hub: Hub): Promise<void> {
  const input = page.getByTestId('pair-code-input')
  if (!(await input.isVisible())) await page.getByTestId('welcome-tab-pair').click()
  await input.fill(await hub.invite())
  await page.getByTestId('pair-submit').click()
  // main reloads the page after taking the code; boot() then pairs and connects
  await expect(page.getByTestId('conn-status-pill')).toHaveAttribute('data-conn', 'live', { timeout: 20_000 })
}

type TestFixtures = { hub: Hub; main: FakeMain; app: Page; paired: Page }
type WorkerFixtures = { webOrigin: string }

export const test = base.extend<TestFixtures, WorkerFixtures>({
  webOrigin: [async ({}, use) => {
    const s = await serveDist()
    await use(s.origin)
    await s.close()
  }, { scope: 'worker' }],

  hub: async ({}, use, testInfo) => {
    const hub = await Hub.start()
    await use(hub)
    if (testInfo.status !== testInfo.expectedStatus) await testInfo.attach('hub-harness.log', { body: hub.log(), contentType: 'text/plain' })
    await hub.stop()
  },

  main: async ({ context }, use) => {
    const main = await FakeMain.create()
    await main.install(context)
    await use(main)
    await main.dispose()
  },

  app: async ({ page, main, webOrigin }, use) => {
    void main // installs the bridge before the page loads
    await page.goto(webOrigin + '/')
    await use(page)
  },

  paired: async ({ app, hub }, use) => {
    await pairThroughUi(app, hub)
    await use(app)
  },
})

export { expect }
