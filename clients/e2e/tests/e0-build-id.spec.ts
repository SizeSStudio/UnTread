// E0-2 构建标识 (plan §6 S0): 设置 › 运行状态 shows both the client's commit and the hub's; the client's equals
// `git rev-parse --short HEAD` of the tree under test. The packaged app's stamp is checked by install-local.ts.
import { execFileSync } from 'node:child_process'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
import { test, expect } from '../harness/fixtures.ts'

const repo = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../../..')
const head = execFileSync('git', ['rev-parse', '--short', 'HEAD'], { cwd: repo, encoding: 'utf8' }).trim()

test('E0-2 设置 › 运行状态 shows the client sha (= HEAD) and the hub sha', async ({ paired }) => {
  await paired.keyboard.press('ControlOrMeta+Comma')
  await paired.getByTestId('settings-pane-status').click()
  await expect(paired.getByTestId('status-client-sha')).toHaveAttribute('data-sha', head)
  await expect(paired.getByTestId('status-client-sha')).toBeVisible()
  // the harness's hub reports its sha as e2esha (scripts/clients-e2e-hub.ts)
  await expect(paired.getByTestId('status-hub-sha')).toHaveAttribute('data-sha', 'e2esha')
  await expect(paired.getByTestId('status-hub-sha')).toBeVisible()
})
