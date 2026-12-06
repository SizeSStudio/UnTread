// S7-M2 「关着时零外连」: with relay.remote filled in (url and RELAY_REMOTE_TOKEN both there) but its switch off, the hub
// opens no connection of any kind to that address. Two raw TCP listeners count every connection: the main relay's
// address must see the hub (so the zero isn't the hub simply not running its link code), the remote one must see none.
// All addresses are loopback and every token is made up.
import { after, before, test } from "node:test";
import assert from "node:assert/strict";
import { createServer, type Server, type Socket } from "node:net";
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { tempHome } from "./helpers.ts";
import { useCrypto } from "../../protocol/noise/crypto.ts";
import { nodeAead, nodeDh } from "../../protocol/noise/node-crypto.ts";
import { decodePairCode } from "../../protocol/pair.ts";
import { InviteRes } from "../../protocol/api/devices.ts";
import { StatusRes } from "../../protocol/api/status.ts";
import { OWNER_DM_LANE } from "../src/channels/feishu/state.ts";
import { adminRequest } from "../src/admin-socket.ts";
import { setAdminSink } from "../src/notify.ts";
import { boot, type Hub } from "../src/main.ts";

useCrypto({ aead: nodeAead, dh: nodeDh });

type Counter = { server: Server; port: number; count: () => number; close: () => Promise<void> };

/** A TCP listener that accepts, counts and holds every connection (it never answers, so a WS client just waits). */
async function counter(): Promise<Counter> {
  let n = 0;
  const socks = new Set<Socket>();
  const server = createServer((s) => { n++; socks.add(s); s.on("error", () => {}); s.on("close", () => socks.delete(s)); });
  await new Promise<void>((r) => server.listen(0, "127.0.0.1", () => r()));
  const port = (server.address() as { port: number }).port;
  return {
    server, port, count: () => n,
    close: () => new Promise<void>((r) => { for (const s of socks) s.destroy(); server.close(() => r()); }),
  };
}

let h: ReturnType<typeof tempHome>, hub: Hub, main: Counter, remote: Counter;

before(async () => {
  h = tempHome("remote-off");
  process.env.SBOT_HOME = h.root;
  main = await counter();
  remote = await counter();
  writeFileSync(join(h.config, "console.yaml"), [
    "relay:",
    "  enabled: true",
    `  url: ws://127.0.0.1:${main.port}/v1/hub`,
    "  remote:",
    "    enabled: false",
    `    url: ws://127.0.0.1:${remote.port}/v1/hub`,
    "",
  ].join("\n"));
  writeFileSync(h.secrets, "RELAY_TOKEN=fake-main-token-off\nRELAY_REMOTE_TOKEN=fake-remote-token-off\n", { mode: 0o600 });
  hub = await boot(h, { proxyPort: 0 });
  setAdminSink(() => {});
});

after(async () => {
  await hub?.close();
  await main?.close();
  await remote?.close();
});

test("remote relay off (url and token set): not one connection to its address; the main link does connect", async () => {
  // past the first reconnect backoff (1 s), so a retry would have shown up too
  await new Promise((r) => setTimeout(r, 2500));
  assert.ok(main.count() >= 1, "the hub did run its relay link code (the main address saw it)");
  assert.equal(remote.count(), 0, "nothing reached the remote relay's address");
  assert.equal(hub.link.remote, undefined);
  const st = StatusRes.parse((await adminRequest(h.run, "GET", "/api/v1/status")).body);
  assert.deepEqual(st.relay?.remote, { enabled: false, connected: false });
});

test("a phone's code is still issued with the remote address, flagged as not connectable yet", async () => {
  const r = await adminRequest(h.run, "POST", "/api/v1/devices/invites", { role: "client", device: "phone" });
  assert.equal(r.status, 200);
  const inv = InviteRes.parse(r.body);
  assert.equal(inv.relay_kind, "remote");
  assert.equal(inv.relay_enabled, false);
  assert.equal(decodePairCode(inv.link).relay, `ws://127.0.0.1:${remote.port}/v1/peer`);
  assert.match(hub.link.command("pair", "phone", OWNER_DM_LANE)!, /relay\.remote\.enabled/);
  // issuing a code is not a connection either
  assert.equal(remote.count(), 0);
});
