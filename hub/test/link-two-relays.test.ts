// S7-M2 end to end: the hub registered with two real relays at once (relay/src/main.ts as child processes — hub/ may
// not import relay/), a "main" one standing in for the loopback relay the desktop uses and a "remote" one standing in
// for the VPS relay the phone uses. Each has its own token. Devices on one link must not notice the other: removal,
// the other link going away, and a phone getting a clear "hub not online" (4404) when the hub isn't on the remote one.
// Every key, name, token and IP here is made up (203.0.113.0/24 is a documentation range).
import { after, before, test } from "node:test";
import assert from "node:assert/strict";
import { spawn, type ChildProcess } from "node:child_process";
import { createHash } from "node:crypto";
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { tempHome } from "./helpers.ts";
import { DeviceKey, auth, pair, settle, type Channel } from "./fake-device.ts";
import { useCrypto } from "../../protocol/noise/crypto.ts";
import { nodeAead, nodeDh } from "../../protocol/noise/node-crypto.ts";
import { CLOSE_HUB_OFFLINE } from "../../protocol/envelope.ts";
import { decodePairCode, type PairCode } from "../../protocol/pair.ts";
import { InviteRes } from "../../protocol/api/devices.ts";
import { StatusRes } from "../../protocol/api/status.ts";
import { loadOrCreateHubKey, type HubKey } from "../src/link/keys.ts";
import { OWNER_DM_LANE } from "../src/channels/feishu/state.ts";
import { adminRequest } from "../src/admin-socket.ts";
import { setAdminSink } from "../src/notify.ts";
import { boot, type Hub } from "../src/main.ts";

useCrypto({ aead: nodeAead, dh: nodeDh });

const MAIN_TOKEN = "fake-main-relay-token-s7m2";
const REMOTE_TOKEN = "fake-remote-relay-token-s7m2";

let h: ReturnType<typeof tempHome>, hub: Hub, hubKey: HubKey;
const relays: { main?: Relay; remote?: Relay } = {};
type Relay = { child: ChildProcess; port: number };

const until = async (cond: () => boolean, ms = 5000, what = "condition") => {
  const end = Date.now() + ms;
  while (!cond()) { if (Date.now() > end) throw new Error(`timed out: ${what}`); await new Promise((r) => setTimeout(r, 10)); }
};

/** A relay child that admits only our hub key with `token`; resolves once it listens. */
async function startRelay(name: string, token: string): Promise<Relay> {
  const conf = join(h.root, `relay-${name}.yaml`);
  writeFileSync(conf, [
    "listen: { host: 127.0.0.1, port: 0 }",
    "hubs:",
    `  - { hub_pk: "${hubKey.publicB64u}", token_hash: "${createHash("sha256").update(token).digest("hex")}" }`,
    "limits: { conn_per_min: 100000, auth_fail_max: 100000, first_reply_ms: 5000 }",
    "",
  ].join("\n"));
  const child = spawn(process.execPath, [join(import.meta.dirname, "../../relay/src/main.ts")], { env: { ...process.env, RELAY_CONFIG: conf }, stdio: ["ignore", "pipe", "inherit"] });
  let port = 0, buf = "";
  child.stdout!.on("data", (d: Buffer) => {
    buf += d.toString();
    for (let i; (i = buf.indexOf("\n")) >= 0; buf = buf.slice(i + 1)) {
      try { const v = JSON.parse(buf.slice(0, i)); if (v.ev === "listening") port = v.port; } catch { /* not ours */ }
    }
  });
  await until(() => port > 0, 10_000, `${name} relay listening`);
  return { child, port };
}

const peer = (r: Relay) => `ws://127.0.0.1:${r.port}/v1/peer`;

before(async () => {
  h = tempHome("two-relays");
  process.env.SBOT_HOME = h.root;
  hubKey = loadOrCreateHubKey(h.keys);
  relays.main = await startRelay("main", MAIN_TOKEN);
  relays.remote = await startRelay("remote", REMOTE_TOKEN);
  writeFileSync(join(h.config, "console.yaml"), [
    "relay:",
    "  enabled: true",
    `  url: ws://127.0.0.1:${relays.main.port}/v1/hub`,
    "  remote:",
    "    enabled: true",
    `    url: ws://127.0.0.1:${relays.remote.port}/v1/hub`,
    "",
  ].join("\n"));
  writeFileSync(h.secrets, `RELAY_TOKEN=${MAIN_TOKEN}\nRELAY_REMOTE_TOKEN=${REMOTE_TOKEN}\n`, { mode: 0o600 });
  hub = await boot(h, { proxyPort: 0 });
  setAdminSink(() => {});
  await until(() => hub.link.relay?.connected === true && hub.link.remote?.connected === true, 5000, "hub registered with both relays");
});

after(async () => {
  await hub?.close();
  relays.main?.child.kill("SIGTERM");
  relays.remote?.child.kill("SIGTERM");
});

async function invite(body: Record<string, unknown>): Promise<{ res: InviteRes; code: PairCode }> {
  const r = await adminRequest(h.run, "POST", "/api/v1/devices/invites", body);
  assert.equal(r.status, 200, JSON.stringify(r.body));
  const res = InviteRes.parse(r.body);
  return { res, code: decodePairCode(res.link) };
}

async function paired(body: Record<string, unknown>, name: string): Promise<{ key: DeviceKey; ch: Channel; code: PairCode }> {
  const key = new DeviceKey();
  const { code } = await invite(body);
  const ch = await pair(code, key, name, { "x-real-ip": "203.0.113.60" });
  assert.equal(await settle(ch), "open");
  return { key, ch, code };
}

let desk: { key: DeviceKey; ch: Channel }, phone: { key: DeviceKey; ch: Channel };

test("the pairing code carries the relay for the device: desktop → main, phone → remote", async () => {
  const plain = await invite({ role: "client" });
  assert.equal(plain.code.relay, peer(relays.main!), "no device given: the main relay, as before");
  assert.equal(plain.res.relay_kind, "main");
  const d = await invite({ role: "client", device: "desktop" });
  assert.equal(d.code.relay, peer(relays.main!));
  const p = await invite({ role: "client", device: "phone" });
  assert.equal(p.code.relay, peer(relays.remote!));
  assert.equal(p.res.relay_kind, "remote");
  assert.equal(p.res.relay_enabled, true);
  // same hub key either way: the relay is only a route, the key in the code is the trust anchor
  assert.equal(p.code.hub_pk, d.code.hub_pk);
  // Feishu /pair phone in my own DM gives the remote one too
  const text = hub.link.command("pair", "phone", OWNER_DM_LANE)!;
  assert.match(text, /手机/);
  assert.equal(decodePairCode(/untread:\/\/pair#\S+/.exec(text)![0]).relay, peer(relays.remote!));
  assert.match(hub.link.command("pair", "tablet", OWNER_DM_LANE)!, /用法/);
});

test("a desktop on the main relay and a phone on the remote one, both up at once, each on its own link", async () => {
  desk = await paired({ role: "client", device: "desktop" }, "测试桌面-乙");
  phone = await paired({ role: "client", device: "phone" }, "测试手机-乙");
  assert.equal(hub.link.online(desk.key.id), true);
  assert.equal(hub.link.online(phone.key.id), true);
  // each link holds only its own device's session (both relays number their sids from the same start)
  assert.equal(hub.link.relay!.online(desk.key.id), true);
  assert.equal(hub.link.relay!.online(phone.key.id), false);
  assert.equal(hub.link.remote!.online(phone.key.id), true);
  assert.equal(hub.link.remote!.online(desk.key.id), false);
  const both = await Promise.all([desk.ch.req("GET", "/api/v1/devices"), phone.ch.req("GET", "/api/v1/devices")]);
  for (const r of both) assert.equal(r.status, 200);
  const st = StatusRes.parse((await adminRequest(h.run, "GET", "/api/v1/status")).body);
  assert.deepEqual(st.relay, { enabled: true, connected: true, remote: { enabled: true, connected: true } });
});

test("removing a device closes only its channels; the device on the other link carries on", async () => {
  const extra = await paired({ role: "client", device: "phone" }, "测试手机-要删");
  const r = await adminRequest(h.run, "DELETE", `/api/v1/devices/${extra.key.id}`, undefined);
  assert.equal(r.status, 200, JSON.stringify(r.body));
  assert.equal((await extra.ch.closed).code, 4410);
  assert.equal(await settle(desk.ch), "open");
  assert.equal(await settle(phone.ch), "open");
  // a desktop removed on the main relay: the phone on the remote one doesn't notice
  const extraDesk = await paired({ role: "client" }, "测试桌面-要删");
  assert.equal((await adminRequest(h.run, "DELETE", `/api/v1/devices/${extraDesk.key.id}`, undefined)).status, 200);
  assert.equal((await extraDesk.ch.closed).code, 4410);
  assert.equal(await settle(phone.ch), "open");
});

test("the main relay going away doesn't take the remote link or the phone on it down", async () => {
  relays.main!.child.kill("SIGKILL");
  await until(() => hub.link.relay?.connected === false, 5000, "main link noticed its relay is gone");
  await desk.ch.closed;
  assert.equal(hub.link.online(desk.key.id), false);
  assert.equal(hub.link.remote!.connected, true);
  assert.equal(await settle(phone.ch), "open");
  assert.equal(hub.link.online(phone.key.id), true);
});

test("the hub off the remote relay: the phone gets 4404 (hub not online), not a hang or a bare network error", async () => {
  await hub.link.remote!.close();
  // the relay tells the phone's open channel the hub is gone…
  assert.equal((await phone.ch.closed).code, CLOSE_HUB_OFFLINE);
  // …and a new attempt says the same
  await assert.rejects(auth(peer(relays.remote!), hubKey.publicB64u, phone.key), (e: { code?: number }) => e.code === CLOSE_HUB_OFFLINE);
  assert.equal(hub.link.online(phone.key.id), false);
});
