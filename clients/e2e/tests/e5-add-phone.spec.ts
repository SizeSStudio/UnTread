// 加一台 › 手机 (plan §6 S5): 设置 › 主节点 offers 电脑 and 手机. 手机 stays greyed, saying it needs the remote relay,
// until the hub's status reports relay.remote (S7-M2, #211). This test hub does not know `device` yet, like a hub
// without #211: asked for a phone code it returns one with the loopback relay, which must not be shown.
import { test, expect } from '../harness/fixtures.ts'

test('加一台: 手机 greyed without the remote relay; a phone code carrying the loopback relay is never shown', async ({ paired, hub }) => {
  await paired.keyboard.press('ControlOrMeta+Comma')
  await paired.getByTestId('settings-pane-devices').click()

  const phone = paired.getByTestId('add-device-kind-phone')
  await expect(phone).toBeDisabled()
  await expect(paired.getByTestId('add-device-phone-reason')).toContainText('需开启远端中继')

  // 电脑 works as before
  await paired.getByTestId('add-device-create').click()
  await expect(paired.getByTestId('add-device-code')).toContainText('pair#v1.')

  // the hub now reports a remote relay: 手机 can be picked
  await hub.ctl('relay_remote', { on: true })
  await paired.getByTestId('settings-pane-status').click()
  await paired.getByTestId('settings-pane-devices').click()
  await expect(phone).toBeEnabled()
  await expect(paired.getByTestId('add-device-phone-reason')).toHaveCount(0)
  await phone.click()
  await expect(phone).toHaveAttribute('aria-checked', 'true')

  // …but this hub ignores `device` and hands back a loopback code: an error, and no code on screen
  await paired.getByTestId('add-device-create').click()
  await expect(paired.getByTestId('add-device-error')).toContainText('没有按手机出码')
  await expect(paired.getByTestId('add-device-code')).toHaveCount(0)
})
