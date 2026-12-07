// Mechanically verified real architecture model for UnTread.
// Describes the actual system topology, per-subsystem internal layers/capabilities,
// and end-to-end dataflows. Every path anchor is verified against the live codebase
// on every scan (arch-scan.ts), and file/LOC/route/table counts are computed dynamically.

import { existsSync } from "node:fs";
import { join } from "node:path";
import type { ApiRoute, HotspotFile, SqlTable, UnitName } from "../arch-scan.ts";

export type ActiveSubsystemId = "hub" | "clients" | "node" | "kb" | "executors" | "protocol" | "relay";

export type SubModuleSpec = {
  id: string;
  name: string;
  layer: number; // 0..3 visual column/layer index inside subsystem diagram
  role: string;
  capabilities: string[];
  dataIn: string;
  dataOut: string;
  stores?: string[]; // tables, files, or sockets touched
  gate?: string; // security/trust gate enforced here, if any
  anchors: string[]; // real relative dirs or files, mechanically checked
};

export type InternalEdgeSpec = {
  from: string;
  to: string;
  label: string;
  kind?: "data" | "control" | "gate";
};

export type SubsystemArchSpec = {
  id: ActiveSubsystemId;
  title: string;
  subtitle: string;
  zone: "edge" | "boundary" | "control" | "execution" | "contract";
  trustBoundary: string;
  summary: string;
  keyCapabilities: string[];
  protocolsIn: string[];
  protocolsOut: string[];
  layerNames: string[];
  modules: SubModuleSpec[];
  internalEdges: InternalEdgeSpec[];
};

export type DataFlowStepSpec = {
  id: string;
  zone: "客户端" | "外部渠道" | "密文中继" | "Hub 控制面" | "执行节点" | "联邦 KB" | "上游模型";
  unit: ActiveSubsystemId | "external";
  title: string;
  actor: string;
  action: string;
  payload: string; // concrete data format / frame / schema / table row
  stores?: string[];
  gate?: string;
  anchors: string[];
};

export type DataFlowSpec = {
  id: string;
  title: string;
  subtitle: string;
  trigger: string;
  outcome: string;
  trustHighlight: string;
  steps: DataFlowStepSpec[];
};

export type VerifiedSubModule = SubModuleSpec & {
  srcFiles: number;
  srcLines: number;
  missingAnchors: string[];
};

export type VerifiedSubsystemArch = Omit<SubsystemArchSpec, "modules"> & {
  srcFiles: number;
  srcLines: number;
  testFiles: number;
  apiRoutes: number;
  sqlTables: number;
  modules: VerifiedSubModule[];
  missingAnchors: string[];
};

export type VerifiedDataFlowStep = DataFlowStepSpec & {
  missingAnchors: string[];
};

export type VerifiedDataFlow = Omit<DataFlowSpec, "steps"> & {
  steps: VerifiedDataFlowStep[];
  missingAnchors: string[];
};

export type VerifiedArchModel = {
  subsystems: VerifiedSubsystemArch[];
  dataFlows: VerifiedDataFlow[];
  verification: {
    totalAnchors: number;
    verifiedAnchors: number;
    missingAnchors: { scope: string; path: string }[];
  };
};

export const SUBSYSTEM_SPECS: readonly SubsystemArchSpec[] = [
  {
    id: "hub",
    title: "Hub 控制面",
    subtitle: "hub/ · 单用户大脑、账本、代理与安全闸门",
    zone: "control",
    trustBoundary: "本机或私人 VPS 受信任域；唯一持有 secrets.env、SQLite 账本与设备公钥白名单的进程",
    summary: "所有端与渠道的唯一控制中枢：收口消息到 inbox，按 lane 串行驱动对话与工具，经 LLM 代理唯一注入 API Key，以审批闸门拦住外发与高风险动作，并持久化五环账本与记忆。",
    keyCapabilities: [
      "180+ 条 /api/v1 与 /node/v1 接口（protocol/snapshot.json 基线守门 + 内存路由命中观测）",
      "Inbox → Lane 串行 → Pi / Agy-ACP（共享 executors/acp-wire.ts）与 AR-07 三层权限切分",
      "mcp.yaml 单一真相跨 Agy/Claude/Codex/Pi 协议下发（mcp-inject.ts + own-secrets.ts）",
      "AR-02 物理双库只读直连 kb.sqlite（local-transport.ts）+ 远端 /node/v1/kb/query 回落",
      "/api/v1/system/storage 分项存储观测与 5 类 Hub 侧白名单缓存清理（storage.ts）",
      "L2 三段式审批卡乐观锁、Outbox 幂等外发、五环账本与解耦断网 Lens 镜头",
    ],
    protocolsIn: ["Noise NK 加密 /api/v1（经 Relay）", "hub.sock /node/v1", "飞书长连接/回调", "hub-admin.sock"],
    protocolsOut: ["上游 LLM HTTPS（仅 proxy.ts）", "白名单 HTTPS（仅 egress.ts）", "飞书/FCM 推送", "Node /node/v1 指令"],
    layerNames: ["1 · 入口、链路与分诊", "2 · 调度、引擎与工具", "3 · 安全闸门与外发", "4 · 账本、记忆与演化"],
    modules: [
      {
        id: "hub-link",
        name: "设备链路与配对",
        layer: 0,
        role: "管理设备配对码签发、Noise NK 通道终结、Relay 单连接多路复用与角色鉴权",
        capabilities: [
          "签发一次性 untread://pair#v1 配对邀请",
          "验证设备 Ed25519 签名，仅存公钥不存私钥",
          "单条 /v1/hub WS 按 sid 复用多台端设备与远程 Node",
        ],
        dataIn: "Relay 密文帧 / 本地 hub.sock 长度帧",
        dataOut: "已鉴权请求上下文（device_id + role）",
        stores: ["devices", "device_invites", "device_audit"],
        gate: "Noise NK（Noise_NK_25519_ChaChaPoly_SHA256）+ 设备 Ed25519 签名认证 + 吊销 4410",
        anchors: ["hub/src/link/service.ts", "hub/src/link/pairing.ts", "hub/src/link/relay-link.ts", "hub/src/link/devices.ts"],
      },
      {
        id: "hub-api",
        name: "API 路由与实时推流",
        layer: 0,
        role: "承载客户端 /api/v1 全部读写、实时事件增量流、行为轨迹查询与冷路径命中观测",
        capabilities: [
          "入口统一拦截：Node 禁访 /api/v1，客户端禁访 /node/v1",
          "支持首屏 bootstrap 快照、delta 实时吐字、单事时间线与 /api/v1/traces 行为轨迹下钻",
          "内存计数归一化路由模板命中（禁记 query/参数），低频防抛错汇总落 kv",
        ],
        dataIn: "协议层 Req 帧（/api/v1/*）",
        dataOut: "协议层 Res 帧 / Stream delta 事件",
        stores: ["threads", "change_log", "client_ops", "reads", "action_traces", "kv"],
        gate: "authz.ts 入口隔离 + 隐私面分级（§读5.1）",
        anchors: ["hub/src/api/index.ts", "hub/src/api/authz.ts", "hub/src/api/ledger-routes.ts", "hub/src/api/matter-timeline.ts", "hub/src/api/pump.ts", "hub/src/audit/traces.ts"],
      },
      {
        id: "hub-channels",
        name: "外部渠道与飞书宿主",
        layer: 0,
        role: "对接飞书 IM（支持 shadow/live 热切），保真入站语境并把表态与回调转成统一事件",
        capabilities: [
          "支持 bot / user 身份区分、保留非机器人 @mentions 并补全话题根上下文（PR #130）",
          "用户飞书确认表态（reaction）自动收口待回事件（PR #121）；消息撤回实时停 run",
          "只认用户 ID 点击审批卡；他人消息进入分拣队列不直达私域",
        ],
        dataIn: "飞书长连接消息、表态事件、卡片点击回调",
        dataOut: "inbox 队列行 / messages 原文表 / 渠道卡片",
        stores: ["messages", "messages_fts", "chats", "chat_cursors"],
        gate: "仅用户操作者 ID 可触发审批拍板与确认表态收口",
        anchors: ["hub/src/channels/host.ts", "hub/src/channels/registry.ts", "hub/src/channels/feishu/plugin.ts", "hub/src/channels/feishu/sdk.ts", "hub/src/channels/feishu/observer.ts"],
      },
      {
        id: "hub-inbox-triage",
        name: "Inbox 收口与群消息分拣",
        layer: 0,
        role: "快写慢办：入口只做事务落盘，异步分拣群消息并经受控 draft:* 通道生成 L2 回复草案",
        capabilities: [
          "按 (source, source_msg_id) 幂等去重，防渠道重投",
          "triage 定时扫描未读群聊，归类到具体「事（Matter）」与事件",
          "AR-07 triage-draft（draft:* 仅产 L2 审批草稿）允许受控 work_only 只读 KB，真实外部 other@ 会话严禁",
        ],
        dataIn: "客户端输入、飞书消息、定时/系统事件",
        dataOut: "inbox 待跑任务、events/matters、审批草案",
        stores: ["inbox", "messages", "events", "matters"],
        gate: "draft:* 锁定 work_only 只读 KB；非 typed 强制关闭默认定制防裸工具污染",
        anchors: ["hub/src/inbox.ts", "hub/src/triage/triage.ts", "hub/src/triage/prompts.ts", "hub/src/runner/agy-triage.ts"],
      },
      {
        id: "hub-dispatch-runner",
        name: "Lane 调度器与对话引擎",
        layer: 1,
        role: "按 lane 串行起 run（跨 lane 并发），经共享 executors/acp-wire.ts 驱动 Pi 或 Agy-ACP",
        capabilities: [
          "单 lane 串行防竞态；运行中支持用户实时插话 steer 或 /stop 中断",
          "双引擎后端：内置 Pi 循环 + Agy-ACP（复用 executors/acp-wire.ts 线协议与 buildAgyChildEnv）",
          "非 typed 轮次强制 --include-default-customizations=false 杜绝本机 ~/.gemini 裸工具污染",
        ],
        dataIn: "inbox 行 + TurnContext + 历史会话 + 编译后 MCP 清单",
        dataOut: "run_items 流式轨迹、工具调用、最终回复/审批单",
        stores: ["runs", "sessions", "run_items"],
        gate: "turn.ts 计算 AR-07 三层权限列（typed / system / others）",
        anchors: ["hub/src/dispatch.ts", "hub/src/turn.ts", "hub/src/runner/pi.ts", "hub/src/runner/agy-acp.ts", "hub/src/runner/prompt.ts"],
      },
      {
        id: "hub-proxy",
        name: "LLM 密钥代理与自有密钥隔离",
        layer: 1,
        role: "全系统唯一注入上游 API Key 的边界，配 own-secrets.ts 阻断系统密钥外泄给插件与外部 MCP",
        capabilities: [
          "每个 run 签发独立 run_token（库里仅存 sha256），结束即吊销",
          "模型别名 sbot-<tier> 每次请求重读 models.yaml，支持热切且跨族清洗 thinking/tool_call_id",
          "own-secrets.ts 统一识别通信/模型/FCM 自有密钥，阻断任何插件与外部 MCP 引用",
        ],
        dataIn: "Runner 内部 HTTP 请求（带 run_token）",
        dataOut: "上游 Anthropic/OpenAI/兼容接口请求 + usage 记录",
        stores: ["run_tokens", "usage"],
        gate: "密钥只在此注入；越权 tier 返回 403；远端 Node 永不获发 token",
        anchors: ["hub/src/proxy.ts", "hub/src/secrets.ts", "hub/src/config/own-secrets.ts", "hub/src/models-probe.ts"],
      },
      {
        id: "hub-tools",
        name: "工具注册、AR-07 三层守卫与脱敏",
        layer: 1,
        role: "执行 AR-07 三层权限切分（typed / system 只读 / others 隔离 + draft:* work_only KB）与脱敏",
        capabilities: [
          "AR-07 三层切分：typed 放手干活；system（jobs.yaml）放行只读原生工具 + isReadOnlyCommand() 只读命令 + allow_in_jobs 只读 MCP，写入动作 fail-fast 要求改出草稿或审批卡",
          "others 真实外部会话严禁原生与外部 MCP；draft:* 仅产 L2 审批草稿并锁定 work_only 只读 KB",
          "agy-permission.ts 复用 isOwnAcpToolTitle 防冒充；redact.ts 在日志、审批卡与外发前抹除密钥",
        ],
        dataIn: "模型 tool_use 调用请求与 ACP 权限询问",
        dataOut: "受控工具结果或 fail-fast 拒绝回执",
        gate: "AR-07 三层硬隔离 + 非用户私聊/控制台禁止整份读写 self/ 与 VOICE.md",
        anchors: ["hub/src/tools/registry.ts", "hub/src/tools/guard.ts", "hub/src/tools/kb.ts", "hub/src/tools/redact.ts", "hub/src/runner/agy-permission.ts"],
      },
      {
        id: "hub-tasks",
        name: "编码任务与节点编排引擎",
        layer: 1,
        role: "承接「轻派活」：解耦执行器路由、按事项绑定派单、汇总进度摘要与人工插手决策",
        capabilities: [
          "管理 tasks / task_sessions / worktrees / task_prs 状态机，支持按事项绑定派发（PR #133）",
          "解耦 worker 执行器路由，支持一等 agy 适配器与节点全量探针能力上报（PR #122）",
          "节点遇决策落审批卡并将用户回答持久投递回 task:<id> lane，全程留痕 action_traces",
        ],
        dataIn: "主对话/事项派单工具、节点进度事件、客户端审批回执",
        dataOut: "Node /node/v1 任务指令、办事页任务卡片与摘要",
        stores: ["tasks", "task_sessions", "worktrees", "task_prs", "nodes", "action_traces"],
        anchors: ["hub/src/tasks/engine.ts", "hub/src/tasks/node-api.ts", "hub/src/tasks/nodes.ts", "hub/src/tasks/tools.ts"],
      },
      {
        id: "hub-approvals",
        name: "L2 审批闸门与乐观锁",
        layer: 2,
        role: "所有以用户名义对外发声、计划确认、任务看一眼与 RSI 提案的统一拍板口",
        capabilities: [
          "支持 send / plan / glance / ask / proposal / rollback 六类审批卡，外发卡三段式呈现（PR #132）",
          "带 draft_version 乐观锁：单事务校验状态、落决定、触发后续动作，保留投递态并主动回执失败",
          "支持承诺检查命中提示、过期失效、action_traces 全过程留痕与多端同步（PR #129）",
        ],
        dataIn: "工具/分拣/任务引擎提交的审批草案 + 用户点击决定",
        dataOut: "outbox 外发行 / approval 续跑事件 / 任务恢复指令",
        stores: ["approvals", "action_traces"],
        gate: "仅用户可决；首次决定胜出；未经批准绝不以用户名义外发",
        anchors: ["hub/src/approvals.ts", "hub/src/audit/traces.ts"],
      },
      {
        id: "hub-mcp-inject",
        name: "MCP 单一真相编译与下发",
        layer: 2,
        role: "以 mcp.yaml 为单一真相跨 Agy/Claude/Codex/Pi 协议下发外部 MCP，严守密钥与三层隔离",
        capabilities: [
          "mcp-inject.ts 统一编译外部 MCP 清单并去重（支持 untread / native 冲突策略与软工具提醒线）",
          "own-secrets.ts 拦截 Hub 自有密钥；本机 Agy 内存注非自有密钥，跨网 /node/v1/sessions 绝不传 secrets.env 明文（仅下发 host_env_refs 键名）",
          "执行 AR-07 隔离：typed 全量、system 仅 allow_in_jobs && !write_capable 只读项、others 与 offline 恒为 0",
        ],
        dataIn: "mcp.yaml 配置 + TurnCol + 引擎类型",
        dataOut: "各引擎原生 MCP 参数包与 action_traces 注入审计",
        stores: ["action_traces"],
        gate: "own-secrets.ts 拦截自有密钥 + 跨网零明文密钥 + AR-07 三层隔离",
        anchors: ["hub/src/runner/mcp-inject.ts", "hub/src/runner/mcp-shim.ts", "hub/src/config/own-secrets.ts"],
      },
      {
        id: "hub-egress",
        name: "沙箱出口白名单代理",
        layer: 2,
        role: "为受限命令和插件提供受控 HTTPS CONNECT 代理，阻断内网探测与非白名单出站",
        capabilities: [
          "监听 127.0.0.1:7820-7828，仅放行白名单域名的 :443 CONNECT",
          "DNS 解析后主动校验并拒绝所有回环/私网/链路本地 IP",
          "记录允许与拒绝审计轨迹",
        ],
        dataIn: "沙箱进程 HTTPS CONNECT 请求",
        dataOut: "白名单公网 TLS 隧道或 403 拦截",
        gate: "仅 HTTPS 白名单 + 强制禁连内网 IP",
        anchors: ["hub/src/egress.ts"],
      },
      {
        id: "hub-outbox-push",
        name: "Outbox 幂等外发与在线推送",
        layer: 2,
        role: "可靠投递回复到客户端与外部渠道，并在离线时经推送队列触达移动端",
        capabilities: [
          "通过 idem_key 保证同一审批/回复至多外发一次，支持退避重试",
          "感知端设备 presence 在线态，离线或后台时入 push_queue 发通知",
          "同步回写客户端对话线程，保持多端时间线一致",
        ],
        dataIn: "已批准外发请求、run 回复、审批提醒",
        dataOut: "客户端消息流、飞书发送、移动端推送",
        stores: ["outbox", "push_queue"],
        anchors: ["hub/src/outbox.ts", "hub/src/push/queue.ts", "hub/src/push/presence.ts", "hub/src/push/fcm.ts"],
      },
      {
        id: "hub-ledgers",
        name: "五环账本与多视角互参",
        layer: 3,
        role: "沉淀「事、事件、人脉、身体、自我」结构化账本，做事实与镜头对照并高亮分歧",
        capabilities: [
          "维护 matters / events / persons / relations / body / self / VOICE.md 版本历史",
          "crosscheck.ts 交叉比对事实痕迹、原话与镜头输出，生成三类「对不上」分歧",
          "两段式惯性观察（看见 → 用户认可才解锁轻提醒）、晨间克制留意与月复盘",
        ],
        dataIn: "分拣事件、对话工具记录、健康同步、Lens 读数",
        dataOut: "回看页分歧列表、自己页档案/口吻、晨间摘要",
        stores: ["matters", "events", "persons", "relations", "graph_nodes", "graph_edges"],
        gate: "self.ts 白名单仅放行 self/ 与 VOICE.md，拒绝穿越与符号链接",
        anchors: ["hub/src/ledgers/matters.ts", "hub/src/ledgers/events.ts", "hub/src/ledgers/crosscheck.ts", "hub/src/ledgers/self.ts", "hub/src/ledgers/reflect.ts"],
      },
      {
        id: "hub-memory-lens-rsi",
        name: "记忆整理、断网镜头与自演化",
        layer: 3,
        role: "夜间 Dream 梳理记忆、解耦断网镜头执行器、安静时段延后调度与可审批 RSI 提案",
        capabilities: [
          "memory/dream.ts 夜间整理长期记忆与摘要，严格受 self-guard 隔离不得直改私域",
          "lens/runner.ts 解耦镜头执行器，断网本地运行八字/紫微/六爻计算（PR #122）",
          "timers/schedule.ts 在安静时段自动延后非紧急定时对话（PR #120）；improve/ 产出可回滚 RSI 提案",
        ],
        dataIn: "日间轨迹、配置与定时触发、外部邮件/Git 源",
        dataOut: "记忆页面与 git 提交、Lens 读数、RSI 审批提案",
        stores: ["pages", "pages_fts", "raw_sources", "timers", "config_changes"],
        gate: "self-guard.ts 禁止定时/Dream/他人会话读写 self/ 与 VOICE.md",
        anchors: ["hub/src/memory/dream.ts", "hub/src/memory/self-guard.ts", "hub/src/lens/lens.ts", "hub/src/lens/runner.ts", "hub/src/improve/run.ts", "hub/src/sources/index.ts", "hub/src/timers/schedule.ts"],
      },
      {
        id: "hub-kb-storage",
        name: "双库 KB 直连与存储观测清理",
        layer: 3,
        role: "同进程只读直连 kb.sqlite（远端回落 /node/v1/kb/query）与本机存储分项观测及白名单清理",
        capabilities: [
          "kb/local-transport.ts：AR-02 物理双库严格分离，短生命周期 SQLITE_OPEN_READONLY + PRAGMA query_only=ON 直查 kb.sqlite（停 node/ 不失忆），本机无库时自动回落 /node/v1/kb/query",
          "storage.ts：/api/v1/system/storage 分项观测主权库、kb.sqlite（只读）、缓存与加密备份，防符号链接死循环",
          "白名单清理仅限 5 类 Hub 侧可重建缓存（orphan_blobs / stale_staging / old_logs / lane_attachments / expired_history），双重红线严禁碰 ut.db / self/ / keys/ / secrets.env / kb.sqlite",
        ],
        dataIn: "KB 检索请求、/api/v1/system/storage 观测与清理触发",
        dataOut: "作用域受控 KB 片段、分项体积快照与清理审计轨迹",
        stores: ["kb.sqlite (只读直连)", "action_traces"],
        gate: "assertPrunableTarget 双重红线 + kb.sqlite 全程只读不写",
        anchors: ["hub/src/kb/local-transport.ts", "hub/src/storage.ts", "hub/src/api/itself-status.ts"],
      },
      {
        id: "hub-db",
        name: "SQLite 持久化底座与配置",
        layer: 3,
        role: "基于 Node 原生 node:sqlite 承载 59 张业务表 + 2 张 FTS5、事务锁、配置热载与快照备份",
        capabilities: [
          "版本化迁移（v1.sql 57 表 + v2.sql matter_kb + v3.sql action_traces），零外部数据库依赖",
          "config/ 支持表单校验、权限放宽二次确认（widening.ts）与审计留痕",
          "up.ts 支持单命令零 VPS 本机启动（拉起 loopback Relay + Hub + 配对码）",
        ],
        dataIn: "全 Hub 模块事务读写与配置变更",
        dataOut: "本地 SQLite WAL 库、agent-home git 仓与加密备份",
        stores: ["hub/src/db/v1.sql (57 tables + 2 FTS5)", "hub/src/db/v2.sql (matter_kb)", "hub/src/db/v3.sql (action_traces)"],
        anchors: ["hub/src/db/v1.sql", "hub/src/db/v2.sql", "hub/src/db/v3.sql", "hub/src/db/db.ts", "hub/src/config/load.ts", "hub/src/up.ts"],
      },
    ],
    internalEdges: [
      { from: "hub-link", to: "hub-api", label: "鉴权帧" },
      { from: "hub-api", to: "hub-inbox-triage", label: "写入输入" },
      { from: "hub-channels", to: "hub-inbox-triage", label: "消息/回调" },
      { from: "hub-inbox-triage", to: "hub-dispatch-runner", label: "kick lane" },
      { from: "hub-dispatch-runner", to: "hub-proxy", label: "run_token", kind: "gate" },
      { from: "hub-dispatch-runner", to: "hub-tools", label: "权限列调用", kind: "gate" },
      { from: "hub-dispatch-runner", to: "hub-mcp-inject", label: "mcp.yaml 下发", kind: "gate" },
      { from: "hub-tools", to: "hub-tasks", label: "派编码任务" },
      { from: "hub-tools", to: "hub-approvals", label: "高敏/外发草案", kind: "gate" },
      { from: "hub-tools", to: "hub-ledgers", label: "读写账本" },
      { from: "hub-tools", to: "hub-kb-storage", label: "只读直连/联邦 KB" },
      { from: "hub-api", to: "hub-kb-storage", label: "存储观测/清理" },
      { from: "hub-approvals", to: "hub-outbox-push", label: "批后入队", kind: "gate" },
      { from: "hub-outbox-push", to: "hub-channels", label: "外发渠道" },
      { from: "hub-outbox-push", to: "hub-api", label: "推回端流" },
      { from: "hub-ledgers", to: "hub-memory-lens-rsi", label: "互参/Dream" },
      { from: "hub-ledgers", to: "hub-db", label: "SQLite 事务" },
      { from: "hub-kb-storage", to: "hub-db", label: "过期记录清理" },
      { from: "hub-memory-lens-rsi", to: "hub-approvals", label: "RSI 提案", kind: "gate" },
    ],
  },
  {
    id: "clients",
    title: "Clients 双端工作台",
    subtitle: "clients/ · Electron 桌面端 + Web 四分区 + Expo 移动端 + clients/shared/",
    zone: "edge",
    trustBoundary: "用户终端域；持有设备私钥（系统钥匙串）与不可信内容沙箱，绝不渲染原始 HTML 或加载远程资源",
    summary: "面向人的前台体验层：以「对话 · 办事 · 回看 · 自己」四大白话分区承接交互，web / app / desktop 统一单向依赖零框架跨端共享层 clients/shared/ → protocol/，桌面端额外提供零终端本机 Hub/SSH 托管。",
    keyCapabilities: [
      "四分区极简导航：对话 · 办事 · 回看 · 自己",
      "零框架跨端共享层 clients/shared/：web / app / desktop 单向依赖 clients/shared → protocol（彻底消除 web → app 反转，AR-06）",
      "共享 Noise NK（Noise_NK_25519_ChaChaPoly_SHA256）加密通道、断线续传与乐观写入队列",
      "安全渲染：严禁原始 HTML 与远程图片/脚本，CI --selftest 守门",
      "Electron 本地托管 Hub/Relay、SSH 隧道与钥匙串私钥；Expo 移动端做极薄伴侣（扫码与健康同步）",
    ],
    protocolsIn: ["用户输入、配对码、健康/附件", "Hub 密文 Stream Delta / Res 帧"],
    protocolsOut: ["Noise NK 加密 /api/v1 请求（经 Relay 或本机 loopback）"],
    layerNames: ["1 · 四分区前台视图 (web/views)", "2 · 零框架共享层与移动适配 (shared + app)", "3 · Electron 安全宿主与托管 (desktop)"],
    modules: [
      {
        id: "cli-chat-work",
        name: "对话与办事视图",
        layer: 0,
        role: "主交互台：处理多轮对话、宽画布单事详情、按事派单、三段式审批卡与胶水行为轨迹",
        capabilities: [
          "ChatView + ApprovalCard：实时流式输出、三段式外发审批卡、投递态保留与失败回执（PR #132）",
          "WorkView + MatterDetailView + CompactDispatchBar：侧栏事项分组、宽画布单事全貌与按事派单（PR #133）",
          "ActionTracePanel：可视化追踪胶水层分拣、审批、推送、任务与守卫全过程（PR #129）",
        ],
        dataIn: "store 线程/事项/任务/审批/轨迹实时流",
        dataOut: "用户输入、审批决策、按事轻派活指令",
        anchors: ["clients/web/src/views/ChatView.tsx", "clients/web/src/views/WorkView.tsx", "clients/web/src/components/ApprovalCard.tsx", "clients/web/src/components/MatterDetailView.tsx", "clients/web/src/components/CompactDispatchBar.tsx", "clients/web/src/components/ActionTracePanel.tsx"],
      },
      {
        id: "cli-reflect-self",
        name: "回看、自己与设置视图",
        layer: 0,
        role: "承接每日展望实况对照、五环回看分歧、VOICE 口吻闭环、惯性开关与后台配置面板",
        capabilities: [
          "ReflectView + DailyCompareCard + DisagreementsSection：每日展望 vs 现实对照（PR #131）与三类分歧",
          "SelfView + VoiceCard + VoiceSetup：口吻引导确认、哈希锁编辑、历史对比与一键回滚",
          "SettingsView：拆分系统/模型/连接器/记忆/档案面板，含 KB 工作台与行为轨迹查验",
        ],
        dataIn: "/api/v1/disagreements、/api/v1/outlooks、/api/v1/self/*、配置表单 Schema",
        dataOut: "分歧处理、VOICE 版本写入/回滚、配置与密钥只写保存",
        anchors: ["clients/web/src/views/ReflectView.tsx", "clients/web/src/components/DailyCompareCard.tsx", "clients/web/src/views/SelfView.tsx", "clients/web/src/views/SettingsView.tsx", "clients/web/src/components/DisagreementsSection.tsx", "clients/web/src/components/VoiceCard.tsx"],
      },
      {
        id: "cli-shell-render",
        name: "工作台壳层与不可信渲染器",
        layer: 1,
        role: "统一导航壳、右侧检查器、命令面板，以及针对不可信内容的防注入渲染层",
        capabilities: [
          "WorkbenchShell + InspectorPane + CommandPalette：统一四分区切换与上下文抽屉",
          "Markdown / CodeBlock / DiffView：把 agent 输出、邮件、diff 当不可信文本纯安全渲染",
          "LinkGate：外链跳转前拦截分类，阻断恶意协议与钓鱼跳转",
        ],
        dataIn: "不可信 Markdown、工具 diff、外链点击",
        dataOut: "安全 React 节点与受控外链打开",
        gate: "零 dangerouslySetInnerHTML、零远程资源加载",
        anchors: ["clients/web/src/shell/WorkbenchShell.tsx", "clients/web/src/shell/InspectorPane.tsx", "clients/web/src/render/Markdown.tsx", "clients/web/src/shell/LinkGate.tsx"],
      },
      {
        id: "cli-conn-store",
        name: "零框架跨端共享层 (clients/shared/)",
        layer: 1,
        role: "web / app / desktop 唯一单向依赖的零框架公共内核：承载 Noise 连接机、状态库、五环写操作与安全解析",
        capabilities: [
          "单向依赖约束：web / app / desktop → clients/shared/ → protocol/（零 React/Electron/Expo 耦合）",
          "conn/machine.ts + runtime.ts + bridge.ts：跨端 Noise 握手、帧分片、断线指数退避与 seq 续传",
          "store/store.ts + w5/actions.ts + render/md.ts + selftest/evil.ts：统一状态缓存、五环动作、不可信文本解析与安全自检样本",
        ],
        dataIn: "Relay WebSocket 密文流 + 三端 UI Action",
        dataOut: "响应式跨端状态 + 加密 Req 帧",
        gate: "校验 Hub 公钥指纹，防中继中间人；import-check 锁定单向依赖",
        anchors: [
          "clients/shared/src/bridge.ts",
          "clients/shared/src/conn/machine.ts",
          "clients/shared/src/conn/runtime.ts",
          "clients/shared/src/store/store.ts",
          "clients/shared/src/w5/actions.ts",
          "clients/shared/src/render/md.ts",
          "clients/shared/src/selftest/evil.ts",
        ],
      },
      {
        id: "cli-mobile",
        name: "Expo 移动端原生适配",
        layer: 1,
        role: "提供 iOS/Android 扫码配对、系统推送通知与原生健康/拍照采集",
        capabilities: [
          "pair/Scanner：摄像头扫 untread://pair#v1 二维码完成零配置入网",
          "push/notify：接收离线审批提醒并直达目标会话",
          "w5/healthSync + body/Photo：采集身体节律数据同步至私域账本",
        ],
        dataIn: "二维码、原生推送、系统健康数据",
        dataOut: "配对凭证、身体记录写入请求",
        anchors: ["clients/app/src/pair/incoming.ts", "clients/app/src/push/push.ts", "clients/app/src/w5/healthSync.ts", "clients/app/src/self/HabitLoopCard.tsx"],
      },
      {
        id: "cli-desktop-host",
        name: "Electron 安全宿主与零终端托管",
        layer: 2,
        role: "隔离文件系统与 OS 钥匙串，托管本机 Hub/Relay、SSH 隧道与自动更新",
        capabilities: [
          "protocol.ts：自建 ut-app:// 协议并在响应头注入严格 CSP，配 --selftest 恶意样本门禁",
          "keys.ts + model-vault.ts：依托 OS safeStorage 托管设备私钥（绝不离开设备）",
          "local-hub.ts + tunnel.ts + bootstrap.ts + updater.ts：一键拉起本地 Hub 或 SSH 远端初始化与 SHA-256 校验更新",
        ],
        dataIn: "窄 IPC 签名/配对/托管请求、GitHub Release 元数据",
        dataOut: "签名字节、本地 loopback Hub/Relay、自动更新包",
        gate: "严格 CSP 响应头 + 私钥永不离端 + CI --selftest 0 违规",
        anchors: ["clients/desktop/main.ts", "clients/desktop/protocol.ts", "clients/desktop/keys.ts", "clients/desktop/local-hub.ts", "clients/desktop/tunnel.ts", "clients/desktop/updater.ts"],
      },
    ],
    internalEdges: [
      { from: "cli-chat-work", to: "cli-shell-render", label: "安全渲染" },
      { from: "cli-reflect-self", to: "cli-shell-render", label: "视图承载" },
      { from: "cli-chat-work", to: "cli-conn-store", label: "读写 Action" },
      { from: "cli-reflect-self", to: "cli-conn-store", label: "账本/口吻 API" },
      { from: "cli-mobile", to: "cli-conn-store", label: "共享状态机" },
      { from: "cli-conn-store", to: "cli-desktop-host", label: "窄 IPC 签名/配对", kind: "gate" },
      { from: "cli-desktop-host", to: "cli-shell-render", label: "ut-app:// + CSP", kind: "gate" },
    ],
  },
  {
    id: "node",
    title: "Node 执行节点",
    subtitle: "node/ · 本地或远端编码执行器、Worktree 与本地 KB 宿主",
    zone: "execution",
    trustBoundary: "本机/开发机执行域；不持有 Hub 密钥与 LLM proxy token，仅通过 /node/v1 受控接单",
    summary: "把重型编码与本地文件/知识库留在开发者机器上：经 hub.sock 或 Relay+Noise 连上 Hub，拉起隔离 Git worktree 驱动 Claude/Codex/Pi/ACP 编码，并把本机联邦 KB 暴露给 Hub。",
    keyCapabilities: [
      "双模连 Hub：本机 hub.sock 长度帧 / 远端 Relay Noise 加密",
      "多编码器统一适配：Claude Code / Codex / Pi / ACP",
      "Git worktree 隔离创建、清理与 PR checks 查询",
      "断线期间事件本地缓冲回传（outbox.ts）",
      "挂载本地联邦 KB 并通过 /node/v1 响应 Hub 检索",
    ],
    protocolsIn: ["Hub /node/v1 任务、执行、文件与 KB 查询指令"],
    protocolsOut: ["任务事件流、Diff/Checks 结果、本地 KB 检索响应"],
    layerNames: ["1 · 链路与节点协议", "2 · 会话、Git 与编码适配器", "3 · 工具控制与本地 KB 桥"],
    modules: [
      {
        id: "node-link",
        name: "双模连接与认证守护",
        layer: 0,
        role: "连接 Hub 并上报本机可用编码器与存活会话，维护断线退避与安全重连",
        capabilities: [
          "本地直连 hub.sock（文件权限即锁）或远程经 Relay /v1/peer 走 Noise + 设备签名",
          "1/2/5/10/30s 指数退避重连；设备被吊销（4401/4410）立即停止等待重配",
          "Peer 请求分发与 outbox 断线事件可靠补发",
        ],
        dataIn: "Hub /node/v1 Req 帧",
        dataOut: "Hello 能力上报、Res 帧与事件流",
        gate: "远端 Noise 认证 + 被吊销即停",
        anchors: ["node/src/main.ts", "node/src/link.ts", "node/src/peer.ts", "node/src/keys.ts", "node/src/outbox.ts"],
      },
      {
        id: "node-sessions",
        name: "任务会话、Git 与受控执行",
        layer: 1,
        role: "管理并发编码会话生命周期、独立 Git worktree 与受控文件/命令执行",
        capabilities: [
          "为每条编码任务维护独立 worktree，避免污染主工作目录",
          "执行命令、读写文件、查询 Git diff 与 GitHub PR checks 状态",
          "支持节点自升级与运行状态恢复",
        ],
        dataIn: "任务启动/续跑/停止/清理指令",
        dataOut: "结构化任务事件、Git diff、checks 摘要",
        anchors: ["node/src/sessions.ts", "node/src/git.ts", "node/src/exec.ts", "node/src/upgrade.ts"],
      },
      {
        id: "node-adapters",
        name: "多引擎编码适配器",
        layer: 1,
        role: "复用 executors/acp-wire.ts 屏蔽 Agy / Claude / Codex / Pi / ACP 差异，统一事件流与权限门控",
        capabilities: [
          "启动前全量探测本机已安装编码 CLI、一等 agy 适配器与可用配额（PR #122）",
          "acp.ts 复用 executors/acp-wire.ts（AcpRpcClient / isOwnAcpToolTitle / buildAgyChildEnv）防外部 MCP 冒充",
          "policy.ts（TaskPolicy）结合 reviewPatterns 与 writeCapableMcp 拦住高敏动作并转成标准 ask/glance 审批事件",
        ],
        dataIn: "任务提示词、工作目录、编译后外部 MCP 规格与用户答复",
        dataOut: "归一化工具调用、日志进度与产出摘要",
        gate: "isOwnAcpToolTitle 防冒充 + TaskPolicy reviewPatterns / writeCapableMcp 门控",
        anchors: ["node/src/adapters/index.ts", "node/src/adapters/claude.ts", "node/src/adapters/codex.ts", "node/src/adapters/pi.ts", "node/src/adapters/acp.ts", "node/src/adapters/policy.ts"],
      },
      {
        id: "node-mcp-kb",
        name: "MCP 协议翻译与远端 KB 桥接",
        layer: 2,
        role: "将 Hub 下发的外部 MCP 按 Agy/Claude/Codex/Pi 原生协议翻译注入，并承载远端 /node/v1/kb/query 回落",
        capabilities: [
          "mcp-translate.ts + pi-ext.ts：跨引擎协议翻译、Claude 0600 临时 --mcp-config 生命周期、host_env_refs 节点本地解析与 pi-ext 消费后立即删环境变量",
          "mcp.ts：经本地 ctl socket 向编码 Agent 暴露受控 UnTread 回调工具",
          "kb.ts：挂载本地 KB 实例响应 Hub 在无本地库或迁 VPS 时的 /node/v1/kb/query 远端联邦回落",
        ],
        dataIn: "Hub /node/v1 外部 MCP 规格与联邦 KB 请求、编码器本地 MCP 调用",
        dataOut: "各引擎原生 MCP 配置、受控工具响应与本地 KB 片段",
        gate: "offline 会话 422 零外部 MCP；sessions.json 零密钥落盘；pi-ext finally 清理环境变量",
        anchors: ["node/src/mcp.ts", "node/src/kb.ts", "node/src/adapters/mcp-translate.ts", "node/src/adapters/pi-ext.ts"],
      },
    ],
    internalEdges: [
      { from: "node-link", to: "node-sessions", label: "任务/文件/Git 指令" },
      { from: "node-link", to: "node-mcp-kb", label: "联邦 KB 请求" },
      { from: "node-sessions", to: "node-adapters", label: "拉起编码器" },
      { from: "node-adapters", to: "node-mcp-kb", label: "本地 MCP 工具" },
      { from: "node-adapters", to: "node-link", label: "归一化事件流" },
    ],
  },
  {
    id: "kb",
    title: "KB 本地联邦知识库",
    subtitle: "kb/ · 5 原语摄取、SQLite FTS5/Claims 溯源与 MCP 服务",
    zone: "execution",
    trustBoundary: "本机只读/索引域；数据留在本地 SQLite，不上传第三方向量云，仅按作用域返回片段",
    summary: "本地优先的知识底座：把代码仓、挂载文档、Agent 会话和在线材料统一解析为 5 原语（Artifacts / Chunks / Claims / Views / Events），通过 MCP 与 Node 桥接同时服务编码器与主对话。",
    keyCapabilities: [
      "4 类来源增量摄取（repos 并发 git 批扫 / mounts / sessions / online）",
      "AR-02 物理双库：独立 kb.sqlite 不进主权备份，供 Hub local-transport.ts 同进程只读直查",
      "12 张 SQLite 表 + FTS5 全文检索 + 论断溯源（Claims）",
      "三路服务输出：Hub 本机只读直连 + Node /node/v1/kb/query 远端回落 + stdio MCP（编码器）",
      "内置可复现性能基准（ingest-bench.ts）与文件变更监听",
    ],
    protocolsIn: ["本地文件夹/Git 仓/会话日志", "MCP JSON-RPC（stdio）", "Node/Hub 联邦查询调用"],
    protocolsOut: ["溯源片段、论断列表、时间线、知识大纲与 Wiki 视图"],
    layerNames: ["1 · 多源摄取与解析管线", "2 · 5 原语存储与论断", "3 · 检索与外部服务接口"],
    modules: [
      {
        id: "kb-sources-parse",
        name: "多源采集与解析器",
        layer: 0,
        role: "扫描代码仓、挂载目录、历史会话与在线源，并归一化抽取文本与结构",
        capabilities: [
          "sources/repos + git-batch.ts：worker 线程有界并发读取 Git 元数据与变更",
          "sources/mounts / sessions / online：分别采集本地文档、AI 会话轨迹与在线摘录",
          "parse-text / parse-binary / parse-session：按格式分派抽取正文与分节结构",
        ],
        dataIn: "Git 仓库、本地目录、会话 JSONL、在线文档",
        dataOut: "标准化文档对象与分块输入",
        anchors: ["kb/src/ingest.ts", "kb/src/ingest/sources/repos.ts", "kb/src/ingest/sources/mounts.ts", "kb/src/ingest/sources/sessions.ts", "kb/src/ingest/parse-text.ts", "kb/src/ingest/parse-session.ts"],
      },
      {
        id: "kb-writer",
        name: "路由、增量写入与收口",
        layer: 0,
        role: "执行作用域路由、内容哈希去重、SQLite 批量事务写入与索引维护",
        capabilities: [
          "routing.ts + files.ts：按规则过滤噪声文件并打上领域/作用域标签",
          "writer.ts + finalize.ts：轮次预编译 SQL、利用二级索引做增量删改并临时抬升 cache_size",
          "context.ts：统一管理单次摄取事务上下文与统计指标",
        ],
        dataIn: "解析后的结构化文档与分块",
        dataOut: "更新后的 SQLite 5 原语记录与统计报告",
        stores: ["artifacts", "chunks", "events", "sources"],
        anchors: ["kb/src/ingest/routing.ts", "kb/src/ingest/writer.ts", "kb/src/ingest/finalize.ts", "kb/src/ingest/context.ts"],
      },
      {
        id: "kb-db-claims",
        name: "SQLite 引擎、FTS5、版本治理与 Vault 预览",
        layer: 1,
        role: "以本地 SQLite 存储 5 原语、版本族治理与跨进程写租约（ingest_lease），并通过 Vault 存储原件与 Office→PDF 预览缓存",
        capabilities: [
          "db.ts + tokenize.ts：维护本地表、FTS5 索引、ingest_lease CAS 写锁与 64MB WAL 限额",
          "curation/lifecycle.ts：四态生命周期治理（canonical/draft/superseded/legacy）与同族版本裁决",
          "vault/store.ts + vault/preview.ts：RustFS/本地原件存储（含 UTEV1 信封加密）与按需无头 LibreOffice Office→PDF 预览缓存",
        ],
        dataIn: "写入管线产物、原件流与检索条件",
        dataOut: "索引命中集、版本治理状态与加密/明文 PDF 预览缓存",
        stores: ["kb/src/db.ts", "kb/src/vault/store.ts"],
        anchors: ["kb/src/db.ts", "kb/src/tokenize.ts", "kb/src/curation/lifecycle.ts", "kb/src/vault/store.ts", "kb/src/vault/preview.ts"],
      },
      {
        id: "kb-query-mcp",
        name: "混合检索、MCP 与服务入口",
        layer: 2,
        role: "对外提供总览、近期动态、时间线、浏览、检索、大纲、片段读取与论断查询",
        capabilities: [
          "query.ts + dispatch.ts：统一执行 kb_overview / kb_search / kb_outline / kb_read_chunk / kb_claims 等能力",
          "mcp.ts：标准 MCP 工具服务，直接接入 Claude/Codex/Antigravity 会话",
          "watch.ts / server.ts / cli.ts：支持监听增量刷新与命令行运维",
        ],
        dataIn: "MCP 工具调用、Node 联邦请求、CLI 命令",
        dataOut: "带出处行号的精简片段与结构化视图",
        anchors: ["kb/src/query.ts", "kb/src/dispatch.ts", "kb/src/mcp.ts", "kb/src/watch.ts", "kb/src/cli.ts"],
      },
    ],
    internalEdges: [
      { from: "kb-sources-parse", to: "kb-writer", label: "解析产物" },
      { from: "kb-writer", to: "kb-db-claims", label: "批量增量写库" },
      { from: "kb-db-claims", to: "kb-query-mcp", label: "FTS5 / Claims 查询" },
    ],
  },
  {
    id: "executors",
    title: "Executors 共享执行器协议",
    subtitle: "executors/ · 服务端共享 ACP 线协议与子进程环境白名单",
    zone: "contract",
    trustBoundary: "零三方依赖服务端共享原语层；仅被 hub/ 与 node/ 单向导入，clients/ 与 relay/ 永不依赖",
    summary: "抽离 Hub 主对话（agy-acp）与 Node 编码适配器（acp）的公共执行器底层：统一 LF 分帧 JSON-RPC 2.0 线协议、防外部 MCP 冒充校验与显式子进程环境白名单，消除双端漂移与环境密钥泄漏风险。",
    keyCapabilities: [
      "AcpRpcClient + readAcpJsonl：严格按 LF 分帧的 stdio JSON-RPC 2.0 客户端，避免 Unicode 行分隔符切裂消息",
      "isOwnAcpToolTitle + RESERVED_MCP_SERVERS：阻止外部 MCP 通过前缀或 _meta.serverName 冒充 UnTread 内置工具",
      "buildAgyChildEnv：显式白名单构造子进程环境，隔离 Hub 私有密钥与无关宿主变量",
      "零三方依赖，由 import-check 锁定仅允许 hub/ 与 node/ 单向导入",
    ],
    protocolsIn: ["无上游业务依赖（纯 Node 内置 stream / child_process）"],
    protocolsOut: ["被 hub/src/runner/* 与 node/src/adapters/* 单向导入"],
    layerNames: ["1 · 服务端共享 ACP 线协议与环境白名单"],
    modules: [
      {
        id: "exec-acp-wire",
        name: "ACP 线协议、工具身份校验与环境白名单",
        layer: 0,
        role: "统一承载服务端 ACP JSON-RPC 传输、内置工具防冒充识别（isOwnAcpToolTitle）与子进程环境白名单（buildAgyChildEnv）",
        capabilities: [
          "readAcpJsonl + AcpRpcClient：统一超时、stderr 尾部收集、请求/通知分发与单次关闭回调",
          "isOwnAcpToolTitle + RESERVED_MCP_SERVERS：统一校验 sbot / ut / untread 命名空间并拦截外部服务器伪装",
          "buildAgyChildEnv：只放行白名单运行期环境变量，确保 secrets.env 与敏感宿主变量不泄露给外部 CLI 子进程",
        ],
        dataIn: "子进程 stdio 字节流、ACP toolCall 元数据与宿主 process.env",
        dataOut: "结构化 JSON-RPC 响应、内置工具归属判定与净化后的子进程 env",
        gate: "isOwnAcpToolTitle 防外部 MCP 冒充 + buildAgyChildEnv 显式白名单隔离",
        anchors: ["executors/acp-wire.ts"],
      },
    ],
    internalEdges: [],
  },
  {
    id: "protocol",
    title: "Protocol 线协议契约",
    subtitle: "protocol/ · 零运行态共享加密、帧格式与 API/Node Schema",
    zone: "contract",
    trustBoundary: "纯静态共享契约层；不依赖任何业务模块，单向被 hub / node / relay / clients / kb 引用",
    summary: "全仓唯一的依赖汇聚底座：定义 Noise NK（Noise_NK_25519_ChaChaPoly_SHA256）端到端加密、一次性配对码、中继最小信封、512KiB 帧分片，以及只增不删的 /api/v1 与 /node/v1 Schema（由 protocol-check.ts + snapshot.json 守门）。",
    keyCapabilities: [
      "单向依赖铁律（0 违规，import-check 强制检查）",
      "Noise NK（Noise_NK_25519_ChaChaPoly_SHA256）协议状态机（带标准 Cacophony 向量单测）",
      "中继最小密文信封（relay/ 仅允许 import envelope.ts）",
      "350+ 强校验 Schema，/api/v1 与 /node/v1 只做加法演进（protocol/snapshot.json 锁定基线）",
    ],
    protocolsIn: ["无上游模块依赖（纯原语）"],
    protocolsOut: ["被 clients/shared / hub / node / relay / kb 单向导入"],
    layerNames: ["1 · 加密与配对原语", "2 · 帧编码与信封", "3 · API 与节点契约"],
    modules: [
      {
        id: "proto-noise-pair",
        name: "Noise NK 加密与配对规范",
        layer: 0,
        role: "实现跨端一致的 Noise NK（Noise_NK_25519_ChaChaPoly_SHA256）握手与对称加密通道，以及配对链接编解码",
        capabilities: [
          "handshake.ts / cipher-state.ts / symmetric-state.ts：纯协议状态机，可插拔 Node/Web/Native 加密实现",
          "pair.ts：定义 untread://pair#v1 与兼容前缀、认证签名域分隔常量",
        ],
        dataIn: "静态/临时密钥对与原始明文帧",
        dataOut: "认证密文与配对凭证对象",
        gate: "密钥域分隔与不可变加密常量单测锁定",
        anchors: ["protocol/noise/channel.ts", "protocol/noise/handshake.ts", "protocol/pair.ts"],
      },
      {
        id: "proto-frames",
        name: "信封、帧与分片编码",
        layer: 1,
        role: "统一定义中继信封、RPC 请求/响应/事件帧、大负载分片与本地 Socket 长度帧",
        capabilities: [
          "envelope.ts：中继唯一可见的最小路由头（sid + 操作类型 + 密文负载）",
          "frames.ts + fragment.ts：支持最大 1 MiB 帧与 512 KiB Blob 分片重组",
          "lenframe.ts：本地 hub.sock 无配对长度前缀帧编解码",
        ],
        dataIn: "JSON/二进制消息负载",
        dataOut: "规范化线帧字节流",
        anchors: ["protocol/envelope.ts", "protocol/frames.ts", "protocol/fragment.ts", "protocol/lenframe.ts"],
      },
      {
        id: "proto-schemas",
        name: "/api/v1 与 /node/v1 Schema 注册表",
        layer: 2,
        role: "集中声明全部实体、读写接口、流事件与节点契约，保障跨版本向后兼容",
        capabilities: [
          "api/*：涵盖对话、审批、任务、五环账本、行为轨迹、VOICE 版本、配置表单与推送",
          "node/*：涵盖节点 Hello 能力上报、Exec/FS、Task 事件流与联邦 KB 协议",
          "schemas.ts + snapshot.json + version.ts：配合 scripts/protocol-check.ts 强制只增不删",
        ],
        dataIn: "协议版本声明",
        dataOut: "运行时校验器与 TypeScript 类型",
        gate: "CI protocol-check 比对 protocol/snapshot.json 禁止破坏性删除或收窄字段",
        anchors: ["protocol/schemas.ts", "protocol/snapshot.json", "protocol/version.ts", "protocol/api/entities.ts", "protocol/api/ledgers.ts", "protocol/api/traces.ts", "protocol/node/v1.ts", "protocol/node/kb.ts"],
      },
    ],
    internalEdges: [
      { from: "proto-noise-pair", to: "proto-frames", label: "加密通道承载" },
      { from: "proto-frames", to: "proto-schemas", label: "帧内载荷校验" },
    ],
  },
  {
    id: "relay",
    title: "Relay 密文中继",
    subtitle: "relay/ · 可选公网盲转交换机（零信任边界）",
    zone: "boundary",
    trustBoundary: "不可信公网/DMZ 域；不持解密密钥、不落盘消息内容，只做认证注册、盲转与自保防护",
    summary: "极简（<400 行）WebSocket 密文交换机：让不在同一内网的手机/桌面端和远程 Node 能连上家里的 Hub；即使中继被攻破，攻击者也只能看到 Noise 密文且无法冒充 Hub。",
    keyCapabilities: [
      "单连接 Hub 复用（/v1/hub）↔ 多并发端/节点接入（/v1/peer?hub=<pk>）",
      "仅导入 protocol/envelope.ts，完全看不懂业务内容",
      "自带抗滥用自保：每 IP 限流 429、鉴权失败封禁 403、首包超时、背压断流 4429",
    ],
    protocolsIn: ["Hub WS (/v1/hub)", "Client/Node WS (/v1/peer?hub=<pk>)", "GET /healthz"],
    protocolsOut: ["按 sid 双向盲转 Noise 密文帧"],
    layerNames: ["1 · 入口与注册", "2 · 限流与背压自保", "3 · 密文按 sid 盲转"],
    modules: [
      {
        id: "relay-core",
        name: "密文多路交换与防护引擎",
        layer: 0,
        role: "维护 hub 公钥到 WS 的在线表，并保护中继免受暴力连接、大包与慢消费者拖垮",
        capabilities: [
          "校验 hub 注册 token 与公钥白名单；新注册自动顶替旧连接并通知旧会话 4404",
          "按 IP 令牌桶限流、连续鉴权失败封禁、单消息 64KiB 上限、首包回复超时强断",
          "检测慢 Hub/慢端背压直接断开 4429，绝不无界缓存密文",
        ],
        dataIn: "Noise 密文二进制帧 + Envelope 控制头",
        dataOut: "对端 WS 转发帧 + 脱敏元数据日志",
        gate: "零解密、零内容缓冲、背压与防暴力自保",
        anchors: ["relay/src/relay.ts", "relay/src/config.ts", "relay/src/main.ts"],
      },
    ],
    internalEdges: [],
  },
];

export const DATA_FLOW_SPECS: readonly DataFlowSpec[] = [
  {
    id: "chat-roundtrip",
    title: "主对话一轮闭环与流式推理",
    subtitle: "从客户端敲下一句话，到密文穿越、LLM 代理注入密钥、工具权限裁剪，再到流式 delta 回到屏幕",
    trigger: "用户在桌面端 / 移动端「对话」页输入消息并发送",
    outcome: "消息落盘、模型按 tier 流式吐字、敏感工具受权限列约束、用量精准计入 usage 表",
    trustHighlight: "端到端 Noise 加密防中继窃听；LLM API Key 只在 Hub proxy.ts 注入，绝不进 Runner 环境变量或客户端",
    steps: [
      {
        id: "s1",
        zone: "客户端",
        unit: "clients",
        title: "发送输入并封装加密帧",
        actor: "ChatView + conn/machine.ts",
        action: "收集文本与附件引用，通过共享连接状态机封装 POST /api/v1/inputs 请求帧并用当前 Noise 会话密钥加密。",
        payload: "Req(/api/v1/inputs) → Noise AEAD 密文帧",
        anchors: ["clients/web/src/views/ChatView.tsx", "clients/shared/src/conn/machine.ts"],
      },
      {
        id: "s2",
        zone: "密文中继",
        unit: "relay",
        title: "按 sid 盲转密文（本地模式走 loopback）",
        actor: "relay/src/relay.ts",
        action: "中继校验限流与帧长后，按 session id 把二进制密文直接转发到已注册的 /v1/hub 隧道，不解密、不缓存。",
        payload: "Envelope(DATA, sid, ciphertext)",
        gate: "不解包、零落盘、64KiB 限额与背压 4429",
        anchors: ["relay/src/relay.ts", "protocol/envelope.ts"],
      },
      {
        id: "s3",
        zone: "Hub 控制面",
        unit: "hub",
        title: "鉴权收口并幂等写入 inbox",
        actor: "link/service.ts → api/ → inbox.ts",
        action: "终结 Noise 会话并校验设备角色，写入 inbox 表（按 source+source_msg_id 去重）同时 touchThread，随即微任务 kick 调度器。",
        payload: "inbox(lane, kind='user', turn_ctx_json)",
        stores: ["inbox", "threads"],
        gate: "authz.ts 拦截非客户端角色",
        anchors: ["hub/src/link/service.ts", "hub/src/api/authz.ts", "hub/src/inbox.ts"],
      },
      {
        id: "s4",
        zone: "Hub 控制面",
        unit: "hub",
        title: "按 lane 串行起 run、编译 MCP 与 AR-07 权限列",
        actor: "dispatch.ts → turn.ts → mcp-inject.ts → acp-wire.ts",
        action: "同一 lane 串行认领待跑行，计算 AR-07 三层权限列（typed 放手干活 / system 只读原生+isReadOnlyCommand()+allow_in_jobs MCP / others 隔离），由 mcp-inject.ts（配 own-secrets.ts）按 mcp.yaml 编排外部 MCP，经共享 executors/acp-wire.ts（buildAgyChildEnv）驱动 Pi 或 Agy-ACP。",
        payload: "Run(col='typed'|'system'|'others', mcpBundle, prompt)",
        stores: ["runs", "sessions", "run_items", "action_traces"],
        gate: "AR-07 三层切分 + own-secrets.ts 拦截自有密钥 + 非 typed 禁默认定制",
        anchors: ["hub/src/dispatch.ts", "hub/src/turn.ts", "hub/src/runner/pi.ts", "hub/src/runner/agy-acp.ts", "hub/src/runner/mcp-inject.ts", "hub/src/config/own-secrets.ts", "executors/acp-wire.ts"],
      },
      {
        id: "s5",
        zone: "上游模型",
        unit: "hub",
        title: "LLM 代理换密钥、切模型并计量",
        actor: "hub/src/proxy.ts",
        action: "验证单次 run_token（仅存 sha256），把别名 sbot-<tier> 解析为最新 models.yaml 真实模型，唯一在此注入 secrets.env 密钥调用上游，并记录 usage 与预算告警。",
        payload: "HTTPS 上游请求 + usage(tokens, cost_usd)",
        stores: ["run_tokens", "usage"],
        gate: "密钥唯一注入点；越权 tier 403；run 结束立刻吊销 token",
        anchors: ["hub/src/proxy.ts", "hub/src/secrets.ts"],
      },
      {
        id: "s6",
        zone: "Hub 控制面",
        unit: "hub",
        title: "工具权限裁剪与安全回流推端",
        actor: "tools/guard.ts → api/pump.ts → clients",
        action: "若模型触发工具调用，先过 guard 权限列校验与 redact 脱敏；回答文本以实时 delta 事件经 change_log 推回端设备，客户端纯安全渲染无原始 HTML。",
        payload: "Stream(delta, live_key) → 安全 Markdown 渲染",
        stores: ["change_log", "run_items"],
        gate: "tools/guard.ts + redact.ts + 客户端 CSP 无原始 HTML",
        anchors: ["hub/src/tools/guard.ts", "hub/src/api/pump.ts", "clients/web/src/render/Markdown.tsx"],
      },
    ],
  },
  {
    id: "feishu-approval",
    title: "飞书群消息分拣与 L2 审批外发",
    subtitle: "外部群消息如何静默落盘、归类成「事」、起草回复并被 L2 审批卡拦住，直到用户拍板才幂等外发",
    trigger: "飞书群聊出现新消息（他人会话 / 工作群）",
    outcome: "静默归档到事项与事件流；任何以用户名义对外发声必须经用户点击审批卡，杜绝擅自外发",
    trustHighlight: "所有对外发声强制过 approvals 事务锁（draft_version），且仅认用户 ID 的点击操作",
    steps: [
      {
        id: "f1",
        zone: "外部渠道",
        unit: "hub",
        title: "渠道收消息并落入 messages 原文表",
        actor: "channels/feishu + channels/host.ts",
        action: "飞书长连接收到群消息后按 (source, source_msg_id) 去重写入 messages 表；他人消息不直接唤醒私域对话，保持默认安静。",
        payload: "messages(surface='feishu', chat_id, sender_kind, text)",
        stores: ["messages", "chats", "chat_cursors"],
        gate: "他人会话隔离，无法接触 self/ 与生辰隐私",
        anchors: ["hub/src/channels/host.ts", "hub/src/channels/feishu"],
      },
      {
        id: "f2",
        zone: "Hub 控制面",
        unit: "hub",
        title: "定时分拣归类事项与 draft:* 受控起草",
        actor: "triage/triage.ts → tools/registry.ts → ledgers/events.ts",
        action: "每隔 45 秒批处理未分拣消息归类成「事（Matter）」；进入 draft:* 起草通道时按 AR-07 仅允许访问 Hub 强制锁定 work_only 范围的只读 KB 工具（真实外部 other@ 会话严禁），强制关闭默认定制防本机裸工具污染。",
        payload: "Event + Matter + draft:* (work_only KB) 回复草案",
        stores: ["events", "matters"],
        gate: "AR-07 draft:* 仅产 L2 草稿且锁定 work_only 只读 KB",
        anchors: ["hub/src/triage/triage.ts", "hub/src/tools/registry.ts", "hub/src/ledgers/events.ts"],
      },
      {
        id: "f3",
        zone: "Hub 控制面",
        unit: "hub",
        title: "生成渠道中立的 L2 审批卡",
        actor: "hub/src/approvals.ts",
        action: "写入 approvals 表并生成带 draft_version 乐观锁的审批卡（附承诺检查 hits、脱敏后的草案文本与推荐操作项），同步推送到客户端与管理群。",
        payload: "Card(approval_id, kind='send', draft_version, options)",
        stores: ["approvals", "push_queue"],
        gate: "draft 经 redact.ts 脱敏；未批前绝不写 outbox",
        anchors: ["hub/src/approvals.ts", "hub/src/tools/redact.ts"],
      },
      {
        id: "f4",
        zone: "客户端",
        unit: "clients",
        title: "用户审阅草案并拍板（可改稿）",
        actor: "ApprovalCard.tsx / 飞书管理群卡片",
        action: "用户在「对话 / 办事」页或飞书管理群一键点批准、修改后发送或拒绝，请求携带当前 draft_version 提交回 Hub。",
        payload: "POST /api/v1/approvals/:id/decide { decision, draft_version }",
        gate: "仅用户客户端设备或 people.yaml 用户 ID 有效",
        anchors: ["clients/web/src/components/ApprovalCard.tsx", "hub/src/api/writes.ts"],
      },
      {
        id: "f5",
        zone: "Hub 控制面",
        unit: "hub",
        title: "单事务核锁并写入 Outbox 幂等外发",
        actor: "approvals.ts → outbox.ts → channels/feishu",
        action: "单事务检查状态与 draft_version（过期或并发二次点击一律拒绝），写入带 idem_key 的 outbox 行并立刻唤醒外发器，按批准原文经飞书发送。",
        payload: "outbox(idem_key, as_identity, approved_text)",
        stores: ["approvals", "outbox"],
        gate: "首次决定胜出；严格按批准原文发送，防窜改与重发",
        anchors: ["hub/src/approvals.ts", "hub/src/outbox.ts"],
      },
    ],
  },
  {
    id: "task-dispatch",
    title: "轻派活给编码节点与人工插手",
    subtitle: "UnTread 如何保持「编码 UI 轻」，把代码执行下沉到本机/远端 Node 的独立 Worktree",
    trigger: "用户在对话或办事页指派一项编码/查仓任务",
    outcome: "Node 在隔离 worktree 内驱动 Claude/Codex/Pi/ACP 执行，客户端只看进度摘要、审批卡与 PR 链接",
    trustHighlight: "Node 永不拿 Hub 的 LLM proxy token 与私钥；编码在独立 worktree 跑，遇决策回传审批卡",
    steps: [
      {
        id: "t1",
        zone: "Hub 控制面",
        unit: "hub",
        title: "建任务单并挑选在线执行节点",
        actor: "tasks/tools.ts → tasks/engine.ts",
        action: "主对话工具写入 tasks 记录，任务引擎根据节点在线态与声明的可用适配器（claude/codex/pi/acp）选择目标 Node。",
        payload: "tasks(id='t...', repo, adapter, state='queued')",
        stores: ["tasks", "nodes"],
        anchors: ["hub/src/tasks/tools.ts", "hub/src/tasks/engine.ts", "hub/src/tasks/nodes.ts"],
      },
      {
        id: "t2",
        zone: "Hub 控制面",
        unit: "hub",
        title: "经 /node/v1 下发任务到目标节点",
        actor: "tasks/node-api.ts → node-link.ts",
        action: "本机节点走 hub.sock 长度前缀帧，远端节点经 Relay Noise 通道发送 /node/v1 任务启动帧。",
        payload: "/node/v1/tasks/start { task_id, repo, prompt, adapter }",
        gate: "节点角色隔离：Node 无法访问 /api/v1 私域接口",
        anchors: ["hub/src/tasks/node-api.ts", "hub/src/node-link.ts", "protocol/node/v1.ts"],
      },
      {
        id: "t3",
        zone: "执行节点",
        unit: "node",
        title: "隔离 Worktree、翻译 MCP 并拉起编码器",
        actor: "node/src/sessions.ts + mcp-translate.ts + acp-wire.ts",
        action: "Node 在隔离 worktree 检出分支，由 mcp-translate.ts 将 Hub 下发的外部 MCP 按 Agy/Claude/Codex/Pi 协议翻译（本地解析 host_env_refs，pi-ext 消费后立即删环境变量），复用 executors/acp-wire.ts（isOwnAcpToolTitle / buildAgyChildEnv）拉起编码器。",
        payload: "Worktree + 原生 MCP 配置 + 归一化事件流",
        stores: ["worktrees", "task_sessions"],
        gate: "isOwnAcpToolTitle 防冒充 + sessions.json 零密钥落盘 + pi-ext 清理 env",
        anchors: ["node/src/sessions.ts", "node/src/git.ts", "node/src/adapters/mcp-translate.ts", "node/src/adapters/pi-ext.ts", "executors/acp-wire.ts"],
      },
      {
        id: "t4",
        zone: "Hub 控制面",
        unit: "hub",
        title: "事件回流、PR 检查与按需弹出看一眼卡",
        actor: "node/outbox.ts → tasks/engine.ts → approvals.ts",
        action: "进度与产出摘要实时回传 task_sessions；遇到需拍板的方案或权限问题，Hub 发 glance/ask 审批卡，用户答复后持久投递回 task:<id> lane 续跑。",
        payload: "TaskEvent + Card(kind='glance'|'ask') + PR checks",
        stores: ["task_sessions", "task_prs", "approvals"],
        gate: "断线期间节点缓冲事件，重连自动补传不丢上下文",
        anchors: ["node/src/outbox.ts", "hub/src/tasks/engine.ts", "hub/src/approvals.ts"],
      },
      {
        id: "t5",
        zone: "客户端",
        unit: "clients",
        title: "「办事」页轻摘要验收与一键跳 PR",
        actor: "clients/web/src/views/WorkView.tsx",
        action: "客户端展示精炼进展、CI 检查结果与关键 diff 摘要，不在 App 内堆重型 IDE，提供一键跳转本地编辑器或 GitHub PR。",
        payload: "Task 视图实体 + 外部跳转门控",
        anchors: ["clients/web/src/views/WorkView.tsx", "clients/web/src/shell/InspectorPane.tsx"],
      },
    ],
  },
  {
    id: "kb-federated",
    title: "AR-02 物理双库摄取、本机只读直连与远端回落",
    subtitle: "独立 kb.sqlite 如何与主权库 ut.db 物理隔离，并同时支持 Hub 同进程只读直连、远端 /node/v1/kb/query 回落与编码器 MCP",
    trigger: "定时/手动执行 kb ingest、文件变更 watch、或对话/编码器发起知识检索",
    outcome: "本机停 node/ 仍可直接只读查库不失忆，迁 VPS 时自动回落远端节点联邦检索，存储页只读观测不误删索引",
    trustHighlight: "物理双库隔离：Hub 仅用短生命周期 SQLITE_OPEN_READONLY + query_only=ON 读 kb.sqlite；永不写索引也不混入 ut.db 主备份",
    steps: [
      {
        id: "k1",
        zone: "联邦 KB",
        unit: "kb",
        title: "多源并发扫描与格式解析",
        actor: "kb/src/ingest.ts → sources/* + parse-*",
        action: "按配置扫描 Git 仓（worker 线程有界并发查 git 状态）、本地挂载目录、Agent 会话与在线源，分别经 text/binary/session 解析器抽正文。",
        payload: "NormalizedDoc(source, path, sections, mtime)",
        anchors: ["kb/src/ingest.ts", "kb/src/ingest/sources/repos.ts", "kb/src/ingest/git-batch.ts", "kb/src/ingest/parse-session.ts"],
      },
      {
        id: "k2",
        zone: "联邦 KB",
        unit: "kb",
        title: "作用域路由、去重与 kb.sqlite 增量落盘",
        actor: "kb/src/ingest/routing.ts → writer.ts → db.ts",
        action: "按路由规则打标签并过滤噪声；在 ingest_lease CAS 租约保护下三阶段原子落盘，利用 source_artifact 二级索引精准替换变更分块，写入独立 kb.sqlite（13 表 + FTS5）。",
        payload: "kb.sqlite: artifacts + chunks + claims + views + events + ingest_lease",
        stores: ["kb/src/db.ts (13 tables + FTS5)"],
        anchors: ["kb/src/ingest/routing.ts", "kb/src/ingest/writer.ts", "kb/src/db.ts"],
      },
      {
        id: "k3",
        zone: "Hub 控制面",
        unit: "hub",
        title: "本机同进程只读直连 kb.sqlite（优先路径）",
        actor: "hub/src/kb/local-transport.ts → kb/src/dispatch.ts",
        action: "本机同盘部署时，Hub 经 local-transport.ts 以短生命周期 SQLITE_OPEN_READONLY + PRAGMA query_only=ON 直接查 kb.sqlite（停 node/ 不失忆、不锁 WAL），严格按作用域过滤（work_only / non_sensitive / owner）。",
        payload: "LocalKbTransport(SQLITE_OPEN_READONLY) → SearchHits",
        gate: "物理双库只读直连；Hub 绝不以写模式打开 kb.sqlite",
        anchors: ["hub/src/kb/local-transport.ts", "kb/src/query.ts", "kb/src/dispatch.ts"],
      },
      {
        id: "k4",
        zone: "执行节点",
        unit: "node",
        title: "远端联邦回落与编码器 stdio MCP",
        actor: "node/src/kb.ts ｜ kb/src/mcp.ts",
        action: "本机无 kb.sqlite 或迁 VPS 运行时，local-transport.ts 自动回落到 node/src/kb.ts 的 /node/v1/kb/query 远端联邦查询；本机编码器另经 kb/src/mcp.ts 获取 stdio MCP 工具。",
        payload: "/node/v1/kb/query 回落 ｜ MCP JSON-RPC",
        anchors: ["kb/src/mcp.ts", "node/src/kb.ts", "protocol/node/kb.ts"],
      },
      {
        id: "k5",
        zone: "Hub 控制面",
        unit: "hub",
        title: "对话融合、存储分项观测与白名单缓存清理",
        actor: "hub/src/tools/kb.ts + hub/src/storage.ts",
        action: "主对话与 draft:*（锁定 work_only）融合 KB 片段参与推理；/api/v1/system/storage 只读观测 ut.db / kb.sqlite / 缓存体积，并仅清理 5 类 Hub 侧白名单缓存，绝不碰 kb.sqlite。",
        payload: "ToolResult(kb_hits) + GET/POST /api/v1/system/storage",
        gate: "assertPrunableTarget 双重红线保护主权库与 kb.sqlite",
        anchors: ["hub/src/tools/kb.ts", "hub/src/storage.ts", "clients/web/src/components/KbWorkbenchPanel.tsx"],
      },
    ],
  },
  {
    id: "five-rings-dream",
    title: "五环账本互参、分歧高亮与夜间 Dream",
    subtitle: "事实痕迹、身体节律与断网镜头如何并排对照不投票、不判死，并在夜间安全演化记忆",
    trigger: "日常记录沉淀、打开「回看」页、或夜间定时 Dream / 月复盘触发",
    outcome: "集中呈现三类「对不上」分歧供人自决；夜间整理不触碰私域红线，口吻与系统改进均可追溯回滚",
    trustHighlight: "self-guard.ts 硬隔离：Dream 与定时任务绝不可直接读写 self/ 与 VOICE.md，只能提议等用户拍板",
    steps: [
      {
        id: "r1",
        zone: "Hub 控制面",
        unit: "hub",
        title: "四路事实沉淀进五环账本",
        actor: "ledgers/events.ts + body.ts + self.ts + lens/lens.ts",
        action: "群分拣事件、对话记事、移动端身体节律（healthSync）与断网本地运行的 Lens 镜头（八字/紫微/六爻）分别落入结构化账本表。",
        payload: "events / matters / body / readings / self",
        stores: ["events", "matters", "persons", "relations"],
        gate: "Lens 全程断网本地算；生辰与 self/ 仅私域可见",
        anchors: ["hub/src/ledgers/events.ts", "hub/src/ledgers/body.ts", "hub/src/ledgers/self.ts", "hub/src/lens/lens.ts"],
      },
      {
        id: "r2",
        zone: "Hub 控制面",
        unit: "hub",
        title: "多视角互参计算「对得上 / 对不上」",
        actor: "hub/src/ledgers/crosscheck.ts → ledger-routes.ts",
        action: "并排对照事实痕迹、身体状态、原话与镜头结论，不做加权投票也不给凶象判死，输出三类分歧并经 /api/v1/disagreements 暴露。",
        payload: "GET /api/v1/disagreements → { items, kinds }",
        anchors: ["hub/src/ledgers/crosscheck.ts", "hub/src/api/ledger-routes.ts"],
      },
      {
        id: "r3",
        zone: "客户端",
        unit: "clients",
        title: "回看页呈现分歧，自己页掌控口吻与惯性",
        actor: "ReflectView.tsx + SelfView.tsx + VoiceCard.tsx",
        action: "「回看」页集中展示分歧由人裁决；「自己」页展示惯性两段开关（初始仅看见，点认可才轻提醒）以及 VOICE.md 版本历史与一键回滚。",
        payload: "DisagreementsSection + POST /api/v1/self/page/rollback",
        anchors: ["clients/web/src/components/DisagreementsSection.tsx", "clients/web/src/components/VoiceCard.tsx", "clients/web/src/views/SelfView.tsx"],
      },
      {
        id: "r4",
        zone: "Hub 控制面",
        unit: "hub",
        title: "夜间 Dream 整理记忆并受隐私守卫约束",
        actor: "hub/src/memory/dream.ts + self-guard.ts",
        action: "定时任务在夜间回看近期运行轨迹、整理 pages 与图谱摘要，写入 git 版本化的 agent-home；遇到 VOICE.md 或 self/ 仅能写 dream_note 提议。",
        payload: "memory pages git commit + dream_note 提议",
        stores: ["pages", "graph_nodes", "graph_edges"],
        gate: "self-guard.ts 严禁定时/Dream 直接读写 self/ 与 VOICE.md",
        anchors: ["hub/src/memory/dream.ts", "hub/src/memory/self-guard.ts", "hub/src/memory/pages.ts"],
      },
      {
        id: "r5",
        zone: "Hub 控制面",
        unit: "hub",
        title: "自我改进（RSI）生成可回滚审批提案",
        actor: "hub/src/improve/run.ts → proposals.ts → approvals.ts",
        action: "基于运行指标与复盘反馈生成结构化改进提案，按目标去重后送入审批卡；D 级红线项绝不由 Agent 自动放宽，批准后附带回滚句柄。",
        payload: "Proposal → Approval(kind='proposal') → config_changes",
        stores: ["approvals", "config_changes"],
        gate: "D 级红线（权限/预算/auto/闸门）必须用户亲批",
        anchors: ["hub/src/improve/run.ts", "hub/src/improve/proposals.ts", "hub/src/approvals.ts"],
      },
    ],
  },
  {
    id: "zero-trust-pair",
    title: "零信任配对、Noise 握手与客户端防注入",
    subtitle: "一台新设备如何零信任入网，确保私钥不离端、中继看不懂、不可信内容打不穿渲染沙箱",
    trigger: "新桌面端 / 移动端首次安装或扫码配对 Hub",
    outcome: "建立双向认证端到端加密通道，并由 Electron 响应头 CSP 封死外部资源与脚本注入",
    trustHighlight: "私钥永不离端、Relay 盲转密文、CSP 响应头 + CI --selftest 恶意样本零请求泄漏",
    steps: [
      {
        id: "z1",
        zone: "Hub 控制面",
        unit: "hub",
        title: "Hub 签发一次性配对链接",
        actor: "hub/src/up.ts / link/pairing.ts",
        action: "生成包含 Relay 地址、Hub 静态公钥指纹与短时一次性邀请码的 untread://pair#v1 链接，邀请记录落入 device_invites。",
        payload: "untread://pair#v1.<base64url(relay, hub_pk, code)>",
        stores: ["device_invites"],
        anchors: ["hub/src/link/pairing.ts", "hub/src/up.ts", "protocol/pair.ts"],
      },
      {
        id: "z2",
        zone: "客户端",
        unit: "clients",
        title: "端上生成设备私钥并锁入系统钥匙串",
        actor: "clients/desktop/keys.ts (OS safeStorage)",
        action: "客户端本地生成 Ed25519/X25519 密钥对并存入系统钥匙串（safeStorage），渲染层只能经窄 IPC 请求签名，私钥永不导出、不上传服务器。",
        payload: "OS Keychain 私钥 + 公钥 pk_device",
        gate: "设备私钥不离开设备；Hub 仅存公钥",
        anchors: ["clients/desktop/keys.ts", "clients/desktop/main.ts"],
      },
      {
        id: "z3",
        zone: "密文中继",
        unit: "relay",
        title: "Noise NK 加密握手与设备签名鉴权",
        actor: "protocol/noise/handshake.ts ↔ hub/src/link/session.ts",
        action: "客户端连上 Relay /v1/peer?hub=<pk>，基于预置 Hub 公钥完成 Noise NK（Noise_NK_25519_ChaChaPoly_SHA256）握手并发送带设备 Ed25519 签名的 pair/auth 帧；Hub 核验邀请码后将公钥记入 devices 表。",
        payload: "Noise NK msg1/msg2 + Ed25519 auth → AEAD 双向加密流",
        stores: ["devices", "device_audit"],
        gate: "Hub 公钥绑定配对码，中继无法中间人冒充",
        anchors: ["protocol/noise/handshake.ts", "hub/src/link/session.ts", "hub/src/link/devices.ts"],
      },
      {
        id: "z4",
        zone: "客户端",
        unit: "clients",
        title: "Electron 自定义协议与响应头 CSP 守门",
        actor: "clients/desktop/protocol.ts + selftest/evil.ts",
        action: "页面仅经 ut-app:// 协议加载，响应头强制注入严格 CSP（仅允许连接已配对 Relay 原点），阻断一切远程图片/字体/脚本与原始 HTML 执行；每次 CI 跑 --selftest 验证 0 违规。",
        payload: "ut-app:// + Content-Security-Policy 响应头",
        gate: "CI --selftest 注入恶意样本，外发请求与 CSP 违规必须双 0",
        anchors: ["clients/desktop/protocol.ts", "clients/shared/src/selftest/evil.ts"],
      },
    ],
  },
];

function anchorMatchesPath(filePath: string, anchor: string): boolean {
  const normAnchor = anchor.replace(/\/+$/, "");
  return filePath === normAnchor || filePath.startsWith(`${normAnchor}/`);
}

export function verifyArchModel(
  codeDir: string,
  allSrcFiles: HotspotFile[],
  unitTests: Map<UnitName, number>,
  routes: ApiRoute[],
  tables: SqlTable[],
): VerifiedArchModel {
  const missingAnchors: { scope: string; path: string }[] = [];
  let totalAnchors = 0;
  let verifiedAnchors = 0;

  const checkAnchorList = (scope: string, anchors: string[]): string[] => {
    const missing: string[] = [];
    for (const a of anchors) {
      totalAnchors++;
      if (existsSync(join(codeDir, a))) {
        verifiedAnchors++;
      } else {
        missing.push(a);
        missingAnchors.push({ scope, path: a });
      }
    }
    return missing;
  };

  const subsystems: VerifiedSubsystemArch[] = SUBSYSTEM_SPECS.map((spec) => {
    const subMissing: string[] = [];
    const unitFiles = allSrcFiles.filter((f) => f.unit === spec.id);
    const modules: VerifiedSubModule[] = spec.modules.map((mod) => {
      const modMissing = checkAnchorList(`${spec.id}/${mod.id}`, mod.anchors);
      subMissing.push(...modMissing);
      const matched = unitFiles.filter((f) => mod.anchors.some((a) => anchorMatchesPath(f.path, a)));
      // Deduplicate by path when anchors overlap
      const unique = new Map<string, HotspotFile>();
      for (const f of matched) unique.set(f.path, f);
      let srcLines = 0;
      for (const f of unique.values()) srcLines += f.lines;
      return {
        ...mod,
        srcFiles: unique.size,
        srcLines,
        missingAnchors: modMissing,
      };
    });

    const apiRoutes =
      spec.id === "hub"
        ? routes.filter((r) => r.file.startsWith("hub/")).length
        : spec.id === "node"
          ? routes.filter((r) => r.file.startsWith("node/")).length
          : 0;
    const sqlTables =
      spec.id === "hub"
        ? tables.filter((t) => t.db === "hub" && t.kind === "table").length
        : spec.id === "kb"
          ? tables.filter((t) => t.db === "kb" && t.kind === "table").length
          : 0;

    return {
      ...spec,
      srcFiles: unitFiles.length,
      srcLines: unitFiles.reduce((acc, f) => acc + f.lines, 0),
      testFiles: unitTests.get(spec.id) ?? 0,
      apiRoutes,
      sqlTables,
      modules,
      missingAnchors: subMissing,
    };
  });

  const dataFlows: VerifiedDataFlow[] = DATA_FLOW_SPECS.map((flow) => {
    const flowMissing: string[] = [];
    const steps: VerifiedDataFlowStep[] = flow.steps.map((step) => {
      const m = checkAnchorList(`flow:${flow.id}/${step.id}`, step.anchors);
      flowMissing.push(...m);
      return { ...step, missingAnchors: m };
    });
    return { ...flow, steps, missingAnchors: flowMissing };
  });

  return {
    subsystems,
    dataFlows,
    verification: {
      totalAnchors,
      verifiedAnchors,
      missingAnchors,
    },
  };
}
