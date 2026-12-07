// A pi extension the node loads with `-e` (05, 08 P7): pi has no `--mcp-config`, so this registers the untread MCP
// from UT_NODE_PI_MCP (legacy fallback: SBOT_NODE_PI_MCP). `exposure: "direct"` is what makes pi declare the tools to the model. pi loads this file
// itself; nothing in node/ imports it. No tool_call hook: pi's `block` is a refusal, not a question, and is not used
// as a permission system (05).
export default function utNodeExtension(pi: { registerMcpServer(name: string, o: Record<string, unknown>): void }) {
  const raw = process.env.UT_NODE_PI_MCP ?? process.env.SBOT_NODE_PI_MCP;
  if (raw) {
    try { pi.registerMcpServer("untread", { ...JSON.parse(raw), exposure: "direct" }); } catch { /* a bad value: no untread tools, pi still runs */ }
  }
  const extraRaw = process.env.UT_NODE_PI_EXTRA_MCP;
  if (extraRaw === undefined) return;
  try {
    if (!extraRaw) return;
    const list = JSON.parse(extraRaw);
    if (!Array.isArray(list)) return;
    const reserved = new Set(["sbot", "ut", "untread", "untread-kb", "ut-kb", "sbot-kb"]);
    for (const entry of list) {
      if (!entry || typeof entry !== "object") continue;
      const name = typeof entry.name === "string" ? entry.name.trim() : "";
      const command = typeof entry.command === "string" ? entry.command.trim() : "";
      if (!name || !command || !/^[a-z0-9][a-z0-9_-]{0,47}$/i.test(name) || reserved.has(name.toLowerCase())) continue;
      const args = Array.isArray(entry.args) ? entry.args.filter((x: unknown): x is string => typeof x === "string") : [];
      const env = entry.env && typeof entry.env === "object" && !Array.isArray(entry.env) ? entry.env : {};
      pi.registerMcpServer(name, { command, args, env, exposure: "direct" });
    }
  } catch { /* ignore malformed extra MCP JSON */ } finally {
    delete process.env.UT_NODE_PI_EXTRA_MCP;
  }
}
