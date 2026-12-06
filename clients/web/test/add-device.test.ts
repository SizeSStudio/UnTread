// 加一台 › 手机 (plan §6 S5): when a phone code may be made, what is sent, and which answers are shown.
import assert from 'node:assert/strict'
import { describe, it } from 'node:test'
import { inviteBody, inviteOutcome, phoneReadiness } from '../src/lib/add-device.ts'

describe('phoneReadiness', () => {
  it('off when the hub does not report relay.remote (no status, older hub, remote unset)', () => {
    for (const status of [null, undefined, {}, { relay: { enabled: true, connected: true } }]) {
      const r = phoneReadiness(status)
      assert.equal(r.ok, false)
      assert.equal(r.ok === false && r.reason, '需开启远端中继')
    }
  })

  it('off when the remote relay is reported but switched off', () => {
    assert.equal(phoneReadiness({ relay: { enabled: true, connected: true, remote: { enabled: false, connected: false } } }).ok, false)
  })

  it('on when it is switched on, saying whether it is connected', () => {
    assert.deepEqual(phoneReadiness({ relay: { enabled: true, connected: true, remote: { enabled: true, connected: true } } }), { ok: true, connected: true })
    assert.deepEqual(phoneReadiness({ relay: { enabled: true, connected: true, remote: { enabled: true, connected: false } } }), { ok: true, connected: false })
  })
})

describe('inviteBody', () => {
  it('a desktop asks exactly as before; a phone adds device: phone', () => {
    assert.deepEqual(inviteBody('desktop'), { role: 'client' })
    assert.deepEqual(inviteBody('phone'), { role: 'client', device: 'phone' })
  })
})

describe('inviteOutcome', () => {
  const code = { link: 'sstudiobot://pair#v1.fic', code: 'v1.fic', expires: 1, relay_enabled: true }

  it('a desktop code is shown, link first', () => {
    assert.deepEqual(inviteOutcome('desktop', code), { code: 'sstudiobot://pair#v1.fic' })
  })

  it('a phone code is shown only when the hub says which relay it carries', () => {
    assert.deepEqual(inviteOutcome('phone', { ...code, relay_kind: 'remote' }), { code: 'sstudiobot://pair#v1.fic' })
    // #211 gives a phone the main relay only when it is not loopback (else 409), so `main` is reachable too
    assert.deepEqual(inviteOutcome('phone', { ...code, relay_kind: 'main' }), { code: 'sstudiobot://pair#v1.fic' })
    // an older hub drops `device` and answers without relay_kind: never shown for a phone
    for (const body of [code, { ...code, relay_kind: 'other' }]) {
      const out = inviteOutcome('phone', body)
      assert.ok('error' in out && out.error.includes('没有按手机出码'))
    }
  })

  it('no code in the answer is an error, not an empty box', () => {
    assert.ok('error' in inviteOutcome('desktop', {}))
    assert.ok('error' in inviteOutcome('desktop', null))
  })
})
