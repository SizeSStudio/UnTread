import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { checkFile, checkTree, specifiers } from "../import-check.ts";

const R = "/repo";
const probs = (file: string, src: string) => checkFile(R, join(R, file), src).map((p) => p.why);

test("specifiers: static, type-only, dynamic, re-export; comments ignored", () => {
  assert.deepEqual(specifiers(`import a from "./a.ts"; import type { B } from '../b.ts'; export * from "./c.ts";
    const d = await import("./d.ts"); // import x from "./nope.ts"
    /* import y from "./nope2.ts" */ import "./side.ts";`), ["./a.ts", "../b.ts", "./c.ts", "./d.ts", "./side.ts"]);
});

test("allowed directions", () => {
  assert.deepEqual(probs("hub/src/x.ts", `import { Frame } from "../../protocol/frames.ts"; import z from "zod"; import "node:fs";`), []);
  assert.deepEqual(probs("relay/src/x.ts", `import { DATA } from "../../protocol/envelope.ts";`), []);
  assert.deepEqual(probs("clients/app/x.tsx", `import { Frame } from "@ut/protocol/frames.ts"; import y from "./y";`), []);
  assert.deepEqual(probs("clients/app/x.tsx", `import { Frame } from "@sbot/protocol/frames.ts"; import y from "./y";`), []);
  assert.deepEqual(probs("kb/src/x.ts", `import type { KbScope } from "../../protocol/node/kb.ts";`), []);
  assert.deepEqual(probs("node/src/x.ts", `import { openKb } from "../../kb/src/index.ts";`), []);
  assert.deepEqual(probs("hub/src/kb/local-transport.ts", `import { dispatchKbTool, getKbStatus } from "../../../kb/src/dispatch.ts"; import { loadKbConfig } from "../../../kb/src/config.ts";`), []);
  assert.deepEqual(probs("hub/src/api/kb-docs.ts", `import { createReadOnlyBlobStore } from "../../../kb/src/vault/read.ts"; import type { BlobReadOpts } from "../../../kb/src/vault/types.ts";`), []);
  assert.deepEqual(probs("hub/src/runner/agy-acp.ts", `import { AcpRpcClient, buildAgyChildEnv } from "../../../executors/acp-wire.ts";`), []);
  assert.deepEqual(probs("node/src/adapters/acp.ts", `import { AcpRpcClient, isOwnAcpToolTitle } from "../../../executors/acp-wire.ts";`), []);
  assert.deepEqual(probs("scripts/x.ts", `import { buildAgyChildEnv } from "../executors/acp-wire.ts";`), []);
  assert.deepEqual(probs("executors/acp-wire.ts", `import type { ExternalMcpServer } from "../protocol/node/v1.ts"; import "node:child_process";`), []);
});

test("clients sub-workspace allowed directions", () => {
  assert.deepEqual(
    probs("clients/web/src/App.tsx", `import { createClientRuntime } from "../../shared/src/conn/runtime.ts"; import { x } from "@ut-clients/shared/conn/runtime.ts"; import { Frame } from "../../../protocol/frames.ts"; import React from "react";`),
    [],
  );
  assert.deepEqual(
    probs("clients/app/src/conn/client.ts", `import { createClientRuntime } from "../../../shared/src/conn/runtime.ts"; import { Store } from "@ut-clients/shared/store/store.ts"; import "react-native"; import "expo-linking";`),
    [],
  );
  assert.deepEqual(
    probs("clients/desktop/main.ts", `import { readPairCode } from "../shared/src/conn/pairCode.ts"; import { app } from "electron";`),
    [],
  );
  assert.deepEqual(
    probs("clients/desktop/test/packaging.test.ts", `import { stageDesktop } from "../../scripts/stage-desktop.ts";`),
    [],
  );
  assert.deepEqual(
    probs("clients/shared/src/store/store.ts", `import type { Frame } from "../../../../protocol/frames.ts"; import { z } from "zod"; import { sha256 } from "@noble/hashes/sha2.js"; import MarkdownIt from "markdown-it";`),
    [],
  );
  assert.deepEqual(
    probs("clients/e2e/harness/bridge.ts", `import type { PairCode } from "../../../protocol/pair.ts"; import { readBuildInfo } from "../../desktop/build-info.ts"; import { readPairCode } from "../../shared/src/conn/pairCode.ts"; import { Hub } from "./hub.ts";`),
    [],
  );
});

test("forbidden directions", () => {
  assert.match(probs("hub/src/x.ts", `import a from "../../node/src/a.ts";`)[0]!, /hub\/ must not import node\//);
  assert.match(probs("hub/src/x.ts", `import a from "../../kb/src/index.ts";`)[0]!, /only import read-only kb modules/);
  assert.match(probs("hub/src/x.ts", `import a from "../../kb/src/db.ts";`)[0]!, /only import read-only kb modules/);
  assert.match(probs("hub/src/x.ts", `import a from "../../kb/src/ingest.ts";`)[0]!, /only import read-only kb modules/);
  assert.match(probs("hub/src/x.ts", `import a from "../../kb/src/vault/store.ts";`)[0]!, /only import read-only kb modules.*vault\/read, vault\/types/);
  assert.match(probs("hub/src/x.ts", `import a from "../../kb/src/vault/ingest-hook.ts";`)[0]!, /only import read-only kb modules/);
  assert.match(probs("hub/src/x.ts", `import a from "../../kb/src/curation/override.ts";`)[0]!, /only import read-only kb modules/);
  assert.match(probs("hub/src/x.ts", `import a from "@ut/kb";`)[0]!, /only import read-only kb modules/);
  assert.match(probs("kb/src/x.ts", `import a from "../../hub/src/a.ts";`)[0]!, /kb\/ must not import hub\//);
  assert.match(probs("node/x.ts", `import a from "@ut/hub";`)[0]!, /must not import hub/);
  assert.match(probs("node/x.ts", `import a from "@sbot/hub";`)[0]!, /must not import hub/);
  assert.match(probs("relay/x.ts", `import a from "../protocol/frames.ts";`)[0]!, /only import protocol\/envelope/);
  assert.match(probs("protocol/x.ts", `import a from "../hub/a.ts";`)[0]!, /protocol\/ must not import hub/);
  assert.match(probs("hub/x.ts", `import a from "../core/src/db.ts";`)[0]!, /must not import core/);
  assert.match(probs("core/src/x.ts", `import a from "../../protocol/frames.ts";`)[0]!, /core\/ must not import protocol/);
  assert.match(probs("clients/x.ts", `import a from "../hub/a.ts";`)[0]!, /clients\/ must not import hub/);
  assert.match(probs("hub/src/x.ts", `import a from "@ut-clients/shared";`)[0]!, /hub\/ must not import clients\//);
  // executors/ boundary: only hub, node, scripts may import executors; executors may only import protocol
  assert.match(probs("clients/web/src/x.ts", `import a from "../../../executors/acp-wire.ts";`)[0]!, /clients\/ must not import executors\//);
  assert.match(probs("clients/shared/src/x.ts", `import a from "@ut/executors/acp-wire.ts";`)[0]!, /clients\/ must not import executors\//);
  assert.match(probs("relay/src/x.ts", `import a from "../../executors/acp-wire.ts";`)[0]!, /relay\/ must not import executors\//);
  assert.match(probs("protocol/x.ts", `import a from "../executors/acp-wire.ts";`)[0]!, /protocol\/ must not import executors\//);
  assert.match(probs("kb/src/x.ts", `import a from "../../executors/acp-wire.ts";`)[0]!, /kb\/ must not import executors\//);
  assert.match(probs("core/src/x.ts", `import a from "../../executors/acp-wire.ts";`)[0]!, /core\/ must not import executors\//);
  assert.match(probs("executors/x.ts", `import a from "../hub/src/log.ts";`)[0]!, /executors\/ must not import hub\//);
  assert.match(probs("executors/x.ts", `import a from "../node/src/adapters/rpc.ts";`)[0]!, /executors\/ must not import node\//);
  assert.match(probs("executors/x.ts", `import a from "./acp-wire";`)[0]!, /end in \.ts/);
});

test("clients sub-workspace forbidden directions and zero-framework shared guard", () => {
  assert.match(probs("clients/web/src/App.tsx", `import a from "../../app/src/conn/client.ts";`)[0]!, /clients\/web\/ must not import clients\/app\//);
  assert.match(probs("clients/web/src/App.tsx", `import a from "@ut-clients/app/src/conn/client.ts";`)[0]!, /clients\/web\/ must not import clients\/app\//);
  assert.match(probs("clients/web/test/x.test.ts", `import a from "../../app/src/w5/form.ts";`)[0]!, /clients\/web\/ must not import clients\/app\//);
  assert.match(probs("clients/desktop/main.ts", `import a from "../app/src/bridge.ts";`)[0]!, /clients\/desktop\/ must not import clients\/app\//);
  assert.match(probs("clients/desktop/main.ts", `import a from "../scripts/stage-desktop.ts";`)[0]!, /clients\/desktop\/ must not import clients\/scripts\//);
  assert.match(probs("clients/app/src/x.tsx", `import a from "../../web/src/App.tsx";`)[0]!, /clients\/app\/ must not import clients\/web\//);
  assert.match(probs("clients/shared/src/x.ts", `import a from "../../app/src/bridge.ts";`)[0]!, /clients\/shared\/ must not import clients\/app\//);
  assert.match(probs("clients/e2e/tests/x.spec.ts", `import a from "../../app/src/conn/client.ts";`)[0]!, /clients\/e2e\/ must not import clients\/app\//);
  assert.match(probs("clients/e2e/tests/x.spec.ts", `import a from "../../web/src/App.tsx";`)[0]!, /clients\/e2e\/ must not import clients\/web\//);
  assert.match(probs("clients/e2e/tests/x.spec.ts", `import a from "../../../hub/src/main.ts";`)[0]!, /clients\/ must not import hub\//);
  assert.match(probs("clients/web/src/App.tsx", `import a from "../../e2e/harness/hub.ts";`)[0]!, /clients\/web\/ must not import clients\/e2e\//);

  for (const pkg of [
    "react",
    "react-dom",
    "react-native",
    "react-native-quick-crypto",
    "expo",
    "expo-notifications",
    "@expo/metro-runtime",
    "electron",
    "uniwind",
  ]) {
    assert.match(
      probs("clients/shared/src/x.ts", `import x from "${pkg}";`)[0]!,
      /zero-framework/,
      `expected zero-framework violation for ${pkg}`,
    );
  }
});

test("server and clients/shared relative imports require explicit extensions", () => {
  assert.match(probs("hub/x.ts", `import a from "./a";`)[0]!, /end in \.ts/);
  assert.match(probs("kb/src/x.ts", `import a from "./a";`)[0]!, /end in \.ts/);
  assert.deepEqual(probs("hub/x.ts", `import a from "./a.json" with { type: "json" };`), []);
  assert.match(probs("clients/shared/src/x.ts", `import a from "./a";`)[0]!, /must end in \.ts, \.js, or \.json/);
  assert.deepEqual(
    probs("clients/shared/src/x.ts", `import a from "./a.ts"; import b from "./b.js"; import c from "./c.json";`),
    [],
  );
});

test("checkTree fails non-vacuously on unreadable or empty roots", () => {
  assert.throws(() => checkTree("/definitely/does/not/exist/untread-import-check"), /cannot read root/);
  const empty = mkdtempSync(join(tmpdir(), "ut-import-empty-"));
  try {
    assert.throws(() => checkTree(empty), /0 source files scanned/);
  } finally {
    rmSync(empty, { recursive: true, force: true });
  }
});
