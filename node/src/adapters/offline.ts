// Offline sessions (DESIGN §参3 lens): the ONE place that says what an offline session may use. A lens run may hold
// birth data, so it gets no way out: no built-in tools at all (no shell, no file read/write, no web), nothing loaded
// from this machine's settings, CLAUDE.md, hooks, plugins or other MCP servers — only the tools the hub sent for this
// session (SessionOpen.tools: lens_read, submit_reading), which run on the hub. Anything else it asks for is denied
// here without a card. This only ever takes away; it never adds a permission to a normal session.
//
// Supported offline agents:
//   - claude: SDK tools=[], disallowedTools=[...], settingSources=[], strictMcpConfig=true, canUseTool denies all else.
//   - agy:    `agy acp --stdio --include-default-customizations=false` (no machine plugins/MCP/rules), and
//             `session/request_permission` only allows the session's declared hub MCP tools (`lens_read`, `submit_reading`),
//             hard-rejecting every native tool / shell / file / web / other MCP request immediately without a card.
//
// An agent missing from OFFLINE can't promise that (pi still loads user-level MCP servers and extensions; Codex and
// arbitrary ACP servers have no verified built-in tool / customization block), so the node refuses the session (422)
// instead of running it with more ※.

/** Claude Code (claude-agent-sdk options). Merged last in claude.ts open(), so nothing earlier can loosen them. */
export const CLAUDE_OFFLINE = {
  /** `[]` = every built-in tool off (sdk.d.ts `tools`) */
  tools: [] as string[],
  /** belt and braces: named again, in case a later CLI brings one back under the preset */
  disallowedTools: ["Bash", "BashOutput", "KillShell", "Read", "Write", "Edit", "MultiEdit", "NotebookEdit", "Glob", "Grep", "LS",
    "WebFetch", "WebSearch", "Task", "Agent", "Skill", "SlashCommand", "TodoWrite", "ExitPlanMode", "AskUserQuestion"],
  /** no user / project / local settings: no CLAUDE.md, no permission rules, no hooks, no plugins from this machine */
  settingSources: [] as string[],
  /** only the mcpServers we pass (the untread stdio program with this session's tools) */
  strictMcpConfig: true,
  /** "default", never auto / bypass: whatever slips past allowedTools reaches canUseTool, which denies it */
  permissionMode: "default",
} as const;

/** Extra flags appended to `agy acp --stdio` in offline (lens) mode so machine customizations / MCP / rules stay off. */
export const AGY_OFFLINE_ARGS: readonly string[] = ["--include-default-customizations=false"];

/** Every tool request an offline session makes outside allowedTools (= its own mcp__untread__* tools) is denied. */
export const OFFLINE_DENY = { behavior: "deny", message: "这是断网的镜头 session：只能用 lens_read 和 submit_reading。" } as const;

/** agent kinds that can run offline; any other kind is refused for an offline session */
export const OFFLINE: ReadonlySet<string> = new Set(["claude", "agy"]);
