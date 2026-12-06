// "主不在线" that does not flicker while the connection retries (src/conn/offline.ts), and a pairing link from the OS
// that every pair screen can read until it is used (src/pair/incoming.ts). Fictional data only.
import { test } from 'node:test'
import assert from 'node:assert/strict'
import { INITIAL_PRESENCE, lastLiveText, nextPresence, type HubPresence } from '../src/conn/offline.ts'
import { clearIncomingLink, onIncomingLink, peekIncomingLink, setIncomingLink } from '../src/pair/incoming.ts'

const walk = (states: Parameters<typeof nextPresence>[1][], from: HubPresence = INITIAL_PRESENCE) =>
  states.reduce((p, s, i) => nextPresence(p, s, 1000 + i), from)

test('away from the first 4404 until live again, through every retry in between; the last live time is kept', () => {
  const live = walk(['connecting', 'handshake', 'auth', 'sync', 'live'])
  assert.deepEqual(live, { offline: false, lastLive: 1004, live: true })
  const away = walk(['waiting_hub', 'connecting', 'handshake', 'waiting_hub', 'connecting'], live)
  assert.equal(away.offline, true)
  assert.equal(away.lastLive, 1000) // the moment it stopped being live
  assert.equal(away.live, false)
  assert.deepEqual(nextPresence(away, 'live', 5000), { offline: false, lastLive: 5000, live: true })
})

test('a plain network drop or a stop is not the hub being away', () => {
  for (const s of ['retry', 'idle', 'stopped', 'auth_failed', 'pair_failed', 'upgrade'] as const) {
    assert.equal(nextPresence({ offline: true, lastLive: 1, live: false }, s, 2).offline, false, s)
  }
  assert.equal(walk(['connecting', 'handshake']).offline, false)
})

test('last live reads as a time today, with the date on another day, and nothing before the first live', () => {
  const now = new Date(2026, 4, 6, 18, 0).getTime()
  assert.equal(lastLiveText(null, now), '')
  assert.equal(lastLiveText(new Date(2026, 4, 6, 9, 5).getTime(), now), '上次在线 09:05')
  assert.equal(lastLiveText(new Date(2026, 4, 5, 23, 59).getTime(), now), '上次在线 5-5 23:59')
})

test('a pairing link is read, not taken: a second pair screen still sees it, until pairing clears it', () => {
  const seen: string[] = []
  const off = onIncomingLink((l) => seen.push(l))
  setIncomingLink('untread://pair#v1.fake-code')
  assert.deepEqual(seen, ['untread://pair#v1.fake-code'])
  assert.equal(peekIncomingLink(), 'untread://pair#v1.fake-code')
  assert.equal(peekIncomingLink(), 'untread://pair#v1.fake-code')
  clearIncomingLink()
  assert.equal(peekIncomingLink(), null)
  off()
  setIncomingLink('sstudiobot://pair#v1.other-fake')
  assert.equal(seen.length, 1)
  clearIncomingLink()
})
