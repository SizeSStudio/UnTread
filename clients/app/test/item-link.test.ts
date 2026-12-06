// S7-M3: untread://item/<ref> from the 「在 App 里打开」 button on a Feishu card — only a well-formed ref is taken, an
// unpaired device goes to the pair screen (after boot has read the stored pairing), and pairing comes back to the card.
// Fictional data only.
import { test } from "node:test";
import assert from "node:assert/strict";
import { afterPair, itemGate, linkRef } from "../src/push/itemLink.ts";

test("linkRef: the ref as expo-router hands it over, decoded or not; anything else is refused", () => {
  assert.equal(linkRef("approval:12"), "approval:12");
  assert.equal(linkRef("approval%3A12"), "approval:12");
  assert.equal(linkRef("thread:th_abc"), "thread:th_abc");
  assert.equal(linkRef("approval:12 你好"), null, "no text rides along");
  assert.equal(linkRef("Approval:12"), null);
  assert.equal(linkRef("%E0%A4%A"), null, "a broken escape");
  assert.equal(linkRef(undefined), null);
  assert.equal(linkRef(["approval:1"]), null);
});

test("itemGate: wait for boot, then unpaired → pair, paired → open", () => {
  assert.equal(itemGate(false, false), "wait", "a cold start: the stored pairing isn't read yet");
  assert.equal(itemGate(true, false), "pair");
  assert.equal(itemGate(false, true), "open");
  assert.equal(itemGate(true, true), "open");
});

test("afterPair: back to the card the link was for, else the main chat", () => {
  assert.equal(afterPair("approval:12"), "/item/approval%3A12");
  assert.equal(afterPair(undefined), "/");
  assert.equal(afterPair("/thread/x"), "/", "only refs");
  assert.equal(afterPair("approval:1 你好"), "/");
  // whatever ref-shaped text comes in stays one segment under /item/ (an in-app page that says it can't open it)
  assert.equal(afterPair("https://example.invalid/x"), "/item/https%3A%2F%2Fexample.invalid%2Fx");
});
