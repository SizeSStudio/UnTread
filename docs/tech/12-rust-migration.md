# 12 · v0.30 全栈 Rust 重来：施工总规约

> **状态**：Fable 终审已过，阻塞项已改进本文，终审三问我已答（§12，2026-12-08）。S0 可开工，S1 等 S0 准出（§9.1）。本文件是 v0.30 唯一施工真源；`docs/design/` 正文与本文件冲突时以本文件为准，并在同一 PR 里改正正文。
> **分支**：原集成分支 `refactor/rust-v030` 已于 2026-12-17 通过 #331 合入 `main` 并退役，所有 v0.30 PR 现统一提向 `main`。
> **怎么读**：§0 是我定的事，不再讨论；§1–§8 是按 §0 推出来的设计；带 ※ 的是 agent 按原则推的默认，不对就否。

---

## 0. 我定的（2026-12-08，两轮评审 + 逐题拍板）

| # | 决定 | 一句话原因 |
|---|---|---|
| D1 | 整体用 Rust 重来，不移植 TS；TS（`main` 上的 `core/ protocol/ hub/ node/ relay/ kb/ clients/`）冻结，只修线上故障 | 上一轮重写方向也不对，再改是贴膏药 |
| D2 | 复用优先，我们写胶水；自写要在 PR 里说为什么没复用 | 相信开源 |
| D3 | 安全放宽：主壳渲染富文本和远程图片、外链直接打开、Linux 重沙箱可选；远程图片/联网页面的外带风险知情接受 | 限制多到总被拦，还不如用原生工具 |
| D4 | **一个界面解决干活**，不把干活留在别的工具里 | 核心问题是 UT 干活能力太差 |
| D5 | **UT 不做模型网关和多 Key 轮转**；每个角色直接指定一个 agent（可附模型），agent 背后是订阅还是 magpie 无所谓 | 角色→agent 是唯一的模型层 |
| D6 | 客户端自己用 `longbridge/nsh`（纯 Rust 模式）写；Paseo（Apache-2.0）、T3 Code（MIT）只借交互和适配写法 | 想自己写一个 |
| D7 | 主 agent 席位在节点上：Mac 优先，Mac 离线由 VPS 节点同类 agent 接手，Mac 回来再切回 | 活在 Mac 上；always-on 要有人接 |
| D8 | 第一段桌面先行；安卓第二段，先做派单和跟 agent 对话，看板慢慢来 | 干活在桌面；安卓派单交流可借鉴的多 |
| D9 | 第一段直接原地切换，不先在副本和测试机器人上试 | — |
| D10 | 不再叫 `sbot`，全部改 `ut`（§9.2） | — |
| D11 | 飞书交互可以推倒重做 | 现在的飞书交互不好用，我几乎不用 |
| D12 | 切换只带文件；`ut.db` 新表结构、空库起步；消息和事项从飞书重读重分拣；旧库只读存档，不写导入器 | 不被旧表结构绑住 |
| D13 | 主 agent 用 Antigravity `agy`，经符合 agy 政策的 agy-acp（§2.2） | — |
| D14 | agy 没容量/额度时由 Claude Code 接手（`claude-agent-acp`），agy 恢复后自动复核 Claude 的改动 | 让原来那个回来复核 |
| D15 | 轻活角色也可选模型（如 Gemini Hydrogen、Claude Haiku）；首次 init 重分拣时让 Opus 和 Neon 当裁判比性价比，赢家做默认（§2.3） | 便宜的选择很多，用实测定 |
| D16 | 正式开工前 Fable 终审一遍 | — |
| D17 | 现在的客户端工作台整体打碎重来；kickoff-2027 主控工作台那种思路（事实留在项目里、巡检算状态、发件箱确认、一键动作）可以借，做成通用的 | 现在的工作台不好用 |
| D18 | 节点不做账号隔离，和主同机的 VPS 节点可以直接用主账号；兜底期 `self/` 和密钥靠模型自觉 | 先宽松地干，相信模型的自觉 |
| D19 | Mac 离线时 VPS 也接正常干活，agent 用 headless 模式，代码从仓库远端拉 | 代码平时及时推 git，问题不大 |
| D20 | S1 不拆，一波做完；开发期间我日常主力用 Antigravity，给回归样例当参照（§9.1） | — |
| D21 | 节点上的 agent 一律走最宽模式（agy turbo + `--dangerously-skip-permissions`、Claude `bypassPermissions`、Codex 跳过审批和沙箱），不因操作和权限来问我；施工期的 agent 也一样（§3.1） | 尽量不被操作和权限询问打断 |
| D22 | 轻活（分拣、代拟、承诺检测、六爻日运解读等）默认用 Claude（如 Haiku），经 `claude-agent-acp` 的 `_meta.claudeCode.options` 真正关工具（`tools: []`、`strictMcpConfig: true`、`settingSources: []`）。owner 仍可在 `roles.yaml` 把轻活指给 agy / Gemini 或 pi：这类 agent 关不掉原生工具，就**带着工具跑，不拒绝**；角色表和界面要标出「此角色原生工具未关」（§2.3） | 被注入的消息诱导读本机文件的风险知情接受（同 D3），不为一刀切卡死轻活选型 |
| D23 | agy 回来后用**正常模式**复核兜底期改动（`base..head`），提示词要求不改任何东西；节点在复核前后比对 HEAD 和工作区（含未跟踪文件），有改动就在结果卡上写明「复核期间改了这些文件」，不判失败、不自动回滚（§4.2） | 信任模型（同 D18）；不需要只读模式，靠前后比对托底 |
| D24 | 切换时知识库**不再完全停摆**：保留「不让两套系统同时成为权威写入器」以及停旧业务写入口和旧 `⌘5` 工作台的原则。Rust `ut-hub` 接入只读 `LegacyKbBridge`，由 Hub `policy.rs` 显式下发 `caller / origin / lane / scope ceiling`；桥返回必须携带 `source=legacy_ts`、`freshness`、`last_updated_at`、`migration_epoch`、`scope`，`memory_search` 不得冒充完整 KB。独立 append-only `migration capture queue` 不写回旧 `kb.sqlite`，持续记录切换期间的新文件、会话和来源变化，供后续 Rust `ut-kb-*`（`model/store/search/ingest/vault/sync/policy/curation/bridge/api`）幂等导入和双读 parity 验收（§9.3 第 8 步） | 不并行产生两套权威写入器，同时保住切换期间的增量和可验收性 |
| D25 | 节点上的 agy 用我自己的完整 `~/.gemini` profile 跑（技能、MCP、已以我身份登录的 `lark-cli` 都在），不另开 profile、不拦命令。因此它技术上能用 `lark-cli … --as user` 以我名义直接发消息而不过审批卡，「以我名义外发一律走审批卡」对 agy 靠提示词和 `untread.send` 引导，不靠技术拦截；这类 run 一律标 `native_tools_open`（D22）。用户 2026-12-10 实测后亲自决定 | 和我日常在 Antigravity 里用的是同一个 agy、同一个登录；放宽是我做的决定，不由 agent 改回或扩大 |
| D26 | **桌面端工作台形态定版（2026-12-11，Direction A v8，原型归档 `docs/brand/v030-prototypes/`）**：① 视觉与信息架构锁定单色石墨底盘、0.5px 细线、克制语义色，全站去掉「私域 / 仅本人可见 / 仅本机」胶囊标签（隐私策略继续由后台能力边界静默守护）；② `今日`（纯定夺与跨项目总览板，无底部输入框）与 `主对话`（独立侧栏入口）彻底分离，左栏单树面向 12+ 项目高并发（分组折叠、关键词/人名/线程筛选、仅看活跃、顶部运行中/待复核快跳、多项目独立展开、超 4 线程折叠）；③ 发件箱取消滑动确认，采用**一次点击即完成哈希锁（`outbox_preimage_v2`）与干跑预检并直接发出**（失配或检出内部 ID 即阻断），支持内联「让 AI 帮我改稿」（走 `draft` 角色原地 `draft_version + 1` 并记 `outbox_revisions`）与仅限飞书渠道的结构化卡片预览（卡片元数据锁入哈希）；④ 项目页改为单列叙事档案（巡检现状判断 + 待批外发条 + 动作/派活开线程），所有证据、外发草稿、HTML 产物、图片与 Diff 统一在右侧按需展开的 **`活页`（Inspector）** 中查看；⑤ 看文件修订（更新原 D3 / §5.1）：桌面端右侧 `活页` 直接用 `nsh` 原生 `<WebView>`（`web_view_html`，无 JS 桥、无密钥访问）在应用内渲染 agent 产出的完整独立 HTML 产物，同时保留「在系统浏览器打开」按钮，UT 不向 agent 注入窄聊天小卡片提示词；⑥ 明确 **S1 vs S2/S3 边界**：完整 `人 × 事` KB 拓扑图谱、跨项目 7 日结构化事件账本/Sparkline 与「复盘 \| 六爻 \| 紫微 \| 八字」四视图原生 GUI 留在 S2/S3（不绑架 S1 首版交付；S1 保持复盘/卦象在 `主对话` 经 `lens_read` 对话交互）（§5.1） | 原型经实操验收定版：桌面高并发项目单树、单列叙事与右侧按需活页最克制顺手；S1 先闭环核心干活与定夺，重可视化留给 S2/S3 |
| D27 | **用户于 2026-12-12 明确拍板：不通过沙箱化限制 agent 能力**。桌面端 agent 产出的交互式 HTML 制品在无 preload、无 IPC、无密钥桥的 `<WebView>` 中保留完整交互与联网能力，不加限制性沙箱削弱能力；VPS/Mac 侧沿用 D18 用户确认的务实执行策略。该放宽不改变外发审批、密钥只写不读和个人域隔离三条底线。 | 以完整能力优先，限制不再替用户做决定 |
| D28 | **默认自动走 Tailscale 直连，不再依赖公网 `ut-relay`（2026-12-16 用户拍板）**：因 FlClash 已原生集成 Tailscale，所有常用设备在同一私网互通，`ut-hub` 在非临时端口启动时默认（`UT_TAILSCALE_DIRECT=auto` / `hub.yaml tailscale.direct`）通过零子进程 `getifaddrs` 自动检测本机 Tailscale 隧道接口 IP（`100.64.0.0/10` 排除 `100.100.100.100` 与 ISP CGNAT，或 `fd7a:115c:a1e0::/48`）并额外绑定同端口 Tailscale 专用 `/v1/api` 监听，未配 `UT_RELAY_URL` 时配对链接优先下发该 `ws://<ts_addr>/v1/api`；`ut-client` 与 `ut-node` 放行 Tailscale IP 及合法 `*.ts.net` 的 `ws://` 直连。**仍强制保留 Noise NK + Ed25519 设备认证 + G5 `hub_id` 绑定**，严禁绑定 `0.0.0.0`/`::`/局域网/公网 IP，也严禁非回环非 Tailscale 地址使用明文 `ws://`。`ut-relay` 代码保留作可选公网回退。 | FlClash 集成 Tailscale 后免去公网中继运维与 TLS 证书负担，保留 Noise NK 实现零证书端到端鉴权与防脑裂 |

**三条底线不动**（`CLAUDE.md`「底线」）：以我名义发给别人的消息一律过审批卡；密钥只写不读、不进 agent 上下文和环境变量；`self/`、出生信息、命盘只在我私聊和客户端整份给。§3 写怎么守。

---

## 1. 整体形态

```
 手机飞书私聊 ─┐                 ┌─ 桌面 ut-app（S1） ─┐
 飞书群/邮件 ──┤                 │  安卓 ut-app（S2）  │
              ▼                 ▼                    │
     ┌──────────────── ut-hub（VPS，常驻单二进制）────────────────┐
     │ 收件箱/lane · 定时 · 发件箱+审批 · 记忆与 self/ · 飞书收发   │
     │ 角色表 · 会话监工 · untread MCP 服务 · 状态与事件流           │
     └───────────────┬───────────────────────────┬──────────────┘
                     │ Tailscale 直连（Noise NK，默认自动，D28）或 ut-relay
          ┌──────────▼─────────┐        ┌────────▼─────────┐
          │ ut-node（Mac，优先）│        │ ut-node（VPS，兜底）│
          │ ACP 适配：agy 主席位 │        │ 同类 agent 接手     │
          │ claude 兜底、pi 轻活 │        └──────────────────┘
          └────────────────────┘
```

- **主（ut-hub）只做常驻的轻活**：收件箱和 lane（一条 lane 同时一个 run）、定时、发件箱和审批、记忆（`agent-home` git）与 `self/`、飞书收发、角色表、会话监工（§4）、对外提供 `untread` MCP。主不跑任何模型循环（D5）。
- **主 agent = 节点上一个常驻 agy 会话**（D7、D13）：带 agy 全部原生工具；UT 能力经 `untread` MCP 挂入；长期规则写进各 agent 用户级规则文件里 UT 管的一段，人设和 lane 上下文走会话级注入，都不碰仓库文件（§4.3）。客户端里的每条线程是一条 lane，各绑一个角色或我当场指定的 agent。
- **轻活**（分拣、代拟、承诺检测、六爻日运解读、dream、标题）：一次性调用某个 agent，关掉原生工具，只给它需要的数据（§2.3）。含 `self/` 的轻活只在主上跑（§3.1）。
- **席位切换**（状态机在 S0 定稿，§9.1）：
  - 席位带主发的单调 `epoch`（同 `attempt` 语义），主只认当前 epoch 的写。
  - Mac 心跳丢失 60 秒※ → 主把 epoch 加一，席位给 VPS 节点。Mac 节点自己连不上主时不再发起新的工具轮；回来发现 epoch 已变，只交回已完成的结果，不再写。
  - VPS 接正常干活（D19）：agent 用 headless 模式，从仓库远端拉最新代码开 worktree 接着干。Mac 上没推的改动接不上，交接文本里列出来；只在 Mac 本机、不在 git 里的文件，界面标「等 Mac」。
  - 切回：Mac 连续在线 120 秒※，且 VPS 当前轮结束后，带反向交接（VPS 期间的 commit 范围和进度）切回。
  - 交接文本由代码按预算拼：进度（§4.7）、分支和 commit 范围、Mac 上未推送的改动清单、未完待办。界面始终显示席位在哪台机器、是不是兜底期。
- **复用自 TS 的经验**：`hub/src/runner/harness.ts` 的 `agy-acp` 路径已验证「主 agent = 未改动的 agy + MCP 桥」，S1 按它的做法用 Rust 写，不逐行翻译。

---

## 2. 角色 → agent

### 2.1 角色表（`roles.yaml`，可随时改）
| 角色 | 默认 agent | 原生工具 | 说明 |
|---|---|---|---|
| `main`（主对话、我开的线程） | agy | 全开，最宽模式（D21） | 席位见 §1 |
| `fallback` | Claude Code（`claude-agent-acp`） | 同 `main` | §4.2 |
| `review` | 和产出方不同的那家 | Claude 强制只读；agy 正常模式 + 前后比对（D23） | 兜底后的复核、我点名的交叉审 |
| `triage`、`draft`、`commit_check`、`lens_read`、`dream`、`title` | 默认 Claude（如 Haiku，经 `claude-agent-acp` 关工具）；可在 `roles.yaml` 改指 agy / Gemini / pi（D22） | Claude 关；agy / pi 原生工具未关（界面标出） | 每个角色可单独指定 `agent` + `model`；`lens_read`、`dream` 固定 `node: hub`（§3.1） |

- 一条记录 = `{ agent, model?, node? }`（`node: hub` 表示只在主账号下跑）。字段 schema 和虚构样例在 S0 定稿。没有档位、没有端点、没有 Key 池（D5）。agent 的登录和额度都是它自己的。
- 我在线程里可以当场换 agent，只对这条线程生效。

### 2.2 agy-acp 合规写法（D13）
照 `hub/src/runner/agy-acp.ts` 开头的约定：
- 跑**未改动**的官方 `agy` 二进制，只经它官方的 `agy acp --stdio` JSON-RPC 对话；
- 用我自己的 agy 登录；**不提取、不转用 agy 的凭证，不拿它直接调 Gemini 接口，不打补丁**；
- 人设和 lane 上下文经会话级注入（落点见 §4.3），不写进仓库文件；UT 工具经本机 stdio MCP 桥（`untread` MCP）给它，桥令牌见 §3.2；
- ACP 用官方 Rust SDK `agent-client-protocol`，锁精确版本（2026-12-08 是 5.7.0，两周 5 个版本，只含核心类型和 trait）；SDK 没有类型的方法（TS 版在用的 `session/resume`、`session/set_config_option`、`session/compact`、会话中再发 `session/prompt` 当插话）走原始 JSON-RPC。agy、`claude-agent-acp`、`pi-acp` 共用同一个适配，各家差异写成小的 per-agent 补丁。
- `claude-agent-acp` 是 Node 包（内含 Claude Agent SDK），包版本和 Node 运行时都锁。它新会话默认 `auto`、不发权限请求（log.md 实测）；兜底席位用 `bypassPermissions`（P2 实测 0 次权限请求）。

### 2.3 轻活选模型与工具隔离（D15、D22）
- 默认用 Claude（如 Haiku），经 `claude-agent-acp` 的 `_meta.claudeCode.options` 真正关工具（`tools: []`、`strictMcpConfig: true`、`settingSources: []`）。owner 仍可在 `roles.yaml` 把轻活指给 agy / Gemini 或 pi：这类 agent 关不掉原生工具，就**带着工具跑，不拒绝**；「被注入的消息诱导它读本机文件」的风险 owner 知情接受（同 D3），角色表和界面标出「此角色原生工具未关」。
- 候选：Gemini Hydrogen、Claude Haiku（`claude-haiku-5-5`）、magpie 上的 Qwen 等便宜开源模型；都经 agent 一次性调用（`claude-agent-acp`、agy、pi 等），不在 UT 里直连 API。
- 时机：S1 开发期间先跑，不压到切换当天。样本从旧库只读抽 200 条※（只在本机，不进仓库），我标其中 50 条当金标；每个候选各跑一遍，Opus 和 Neon 各自盲评质量（按 §6 的验收口径：不夸大、不漏、不立闲聊），对照金标，记成本和时延。切换当天按定下的模型重分拣，只抽查。
- 结果写进 `roles.yaml`，并存一份评测记录；两个裁判分歧大的样本出一张卡给我看。以后换模型可以重跑同一套样本。

---

## 3. 底线怎么守：拿走能力，不靠审批（D3、D4）

### 3.1 谁能碰什么
| 东西 | 在哪 | 谁能碰 |
|---|---|---|
| UT 自己的密钥（飞书应用、FCM、主私钥）、`secrets.env`、`ut.db` | `/srv/ut`，属主账号 `ut` | 主进程用；UT 绝不放进 agent 环境变量、提示词和注入的规则（同机 agent 技术上读得到，见 D18） |
| 外发凭证（飞书 user 身份的 `lark-cli` 登录、邮件） | 主账号下 | 只有发件箱；agent 只能调 `untread.send`（§3.3） |
| `agent-home`（记忆 git）、`self/` | 主账号下，不同步到任何节点 | 正式入口只有 `untread` MCP，按 §3.2 的来源判断 |
| agent 自己的登录、订阅 | 各节点、节点账号下 | agent 自己；本来就不是 UT 的密钥 |

- **不做账号隔离（D18）**：Mac 节点用我的账号；VPS 上和主同机的节点可以直接用主账号 `ut`。节点上的 agent，包括兜底席位，带全部原生工具。VPS 兜底期间，agent 技术上能读到同机的 `self/`、`secrets.env`、`lark-cli` 登录；底线 2、3 在这时靠模型自觉，我知情接受。UT 自己不把这些给它：不进环境变量、提示词、注入的规则。要隔离时装 §10 的可选件 `ut-w`。
- **主账号下只跑轻活**：一律关原生工具、`cwd` 指向空临时目录、只给需要的数据。含 `self/` 的轻活（`lens_read`、`dream`、读 `self/` 的复盘）只在这里跑，因为 agent 会把会话内容落进它自己的会话库（TS 实测 agy 会，见 `hub/src/runner/agy-acp.ts`）。
- **底线 1 的范围按原文**：只管以我名义发给别人的消息。旧稿写宽成的「外部副作用动作」作废（D3）。
- **最宽模式（D21）**：节点上起的普通任务 agent 会话，不论我亲手开的线程、任务还是兜底席位，一律用该 agent 最宽的模式，不因操作和权限来问我。巡检也受当前 D21 约束；严格只读巡检是待探针和单独拍板的候选，不能把它写成已实现能力：
  - agy：进程带 `--dangerously-skip-permissions`，会话用 `set_config_option` 设最宽档（turbo / `auto`）；
  - Claude（`claude-agent-acp`）：`bypassPermissions`；
  - Codex：跳过审批和沙箱（`--dangerously-bypass-approvals-and-sandbox` 或 app-server 的对应设置）；
  - pi 本来没有权限系统。
- 万一 agent 仍发 `session/request_permission`，节点直接选「总是允许」回掉并记一行审计，不出卡※。「看一眼」卡只留给 agent 真正问我的问题（`ask` 一类）。
- 这样仍守住三条底线：以我名义外发只能经 `untread.send` 进发件箱（审批卡不是权限询问，照旧）；`self/` 和密钥不靠 agent 的询问守（§3.1 上文、§3.2）。主账号下的轻活关原生工具，那是不给工具，不会来问。
- 本地误删靠 worktree + 每轮快照（§4.6）一键回退；这是保证对错的机制，不是限制。
- 删掉的旧机制：任务默认 `strict`、逐请求「看一眼」、826 行命令正则守卫、旧稿 allow/ask/deny 规则、LLM 凭证代理、run 令牌、定时任务的三层工具切分。

### 3.2 MCP 怎么认会话来源
- 主为每个 run 签发短期桥令牌，绑定 `lane`、`run`、来源（`owner` 亲手 / `job` / `system` / 他人）和到期时间。
- 令牌只交给 MCP 桥进程：`ut-node` 拉起 stdio 桥时经桥自己的管道传入；不进 agent 的环境变量，不写进 `mcpServers` 配置文本或任何规则文件。
- 来源按 run 定。定时 run 进行中我插话，不会把这个 run 升级成 `owner`；我的插话照样送达，但需要 `owner` 权限的事进下一个 run（TS 的 W5 验收踩过这个坑，见 `log.md`）。
- `self/` 类工具：`owner` 整份；`job` / `system` 只给条目级、不整份；他人一律不给（§读5.1）。
- 测试：定时 run 进行中我插话，该 run 调 `self_profile` 必须被拒；伪造或过期令牌一律拒。

### 3.3 发件箱语义
- `untread.send` 立即返回 `{ outbox_id, status: "queued_unsent" }`，明确「还没发出」，任务接着跑；agent 不得据此写「已通知」。
- 批准、拒绝（附我的理由）、改稿后发出、发送失败，各作为事件回到发起的 lane，下一个 run 看得到。只是进度的（批准、发出、本人已亲自处理、不带理由的拒绝）只记一笔（`passive`），不单独起 run，跟着下一个 run 进去；要 agent 动的（失败、过期、结果不明、授权问题、带理由的拒绝）才起 run（12-10 真机：每条进度各起一轮约 16 s，占住主 lane）。
- 状态页、复核、摘要里提到外发，一律按发件箱的真实状态写。
- 授权过期先自检续期，`awaiting_auth` 恢复后自动补发；审批和授权分开计数，都进「等你 N」。

---

## 4. 长任务韧性：最该写的胶水

### 4.1 自己接着跑
- 会话监工把错误分类：断网、5xx、没容量、额度、登录失效、封号。
- 前三类同一会话里自动退避后继续（等于替我说「继续」）；同一错误指纹连续 N 次※（默认 5）才出卡。额度用完按订阅窗口到点续跑。登录失效、封号直接出卡并说清是哪家。
- 自动重试计入用量，按指纹熔断。

### 4.2 兜底和回来复核（D14、D23）
- agy 走完 §4.1 仍不行（没容量持续超过 10 分钟※，或额度用完）：席位交给 `fallback`（Claude Code），交接点记下 commit（`base`），交接文本见 §1。
- 「恢复」用探针判：每 5 分钟※起一个最小 agy 会话问一句，通了才算，不按时间猜。
- 恢复后席位交回 agy，交接点记 `head`；自动开 `review` 任务：agy 用**正常模式**复核 `base..head`（D23），提示词要求不改任何东西；节点在复核前后比对 HEAD 和工作区（含未跟踪文件），有改动就在复核卡上写明「复核期间改了这些文件」，不判失败、不自动回滚，结论照常出卡（没问题 / 有问题及位置）。
- 兜底期间已推送或已合并的改动，复核只出结论，不自动回滚。
- 复核途中 agy 又没容量：复核暂停等它，不再触发兜底，避免来回倒。
- 界面一直标出「这段是谁干的」（`base..head` 与执行 agent 记进任务记录）。

### 4.3 长期规则只写一份
- 我的长期规则和写作偏好（先全景后细节、字少、别用比喻、HTML 用系统浏览器看……）存在 `agent-home` 记忆里，一份。
- **落点**：长期规则和写作偏好写进各 agent 用户级规则文件里由 UT 管理的一段（标记包住，只改这一段；如 `~/.claude/CLAUDE.md`、Codex 的用户级 AGENTS.md；agy 写它**实际加载**的位置——作者机器上没有 `~/.gemini/GEMINI.md`，规则在 agy 插件目录的 `rules/AGENTS.md`，以 P2 实测为准，写错位置会静默失效），这样我自己在 T3、agy 里开的会话也一并生效。UT 的人设和 lane 上下文只走会话级注入（ACP 新建会话时的系统提示或首条上下文），不进用户级文件，不碰仓库里的任何文件；仓库自带的规则照常生效。`untread` MCP 只往各家 MCP 配置里**加**一项（agy 是 `~/.gemini/config/mcp_config.json`），不改、不删已有条目（日常在用的飞书、Office、桌面操作等 MCP 和技能照常）。P2 验证每家的注入方式，并检查跑完后真仓库 `git status` 干净。
- 上下文压缩或开新会话后，重新注入规则、目标和进度（§4.7）。
- 每天复盘各会话里我的纠正，提成规则候选，出卡让我一键收下（§进1 的自动化）。

### 4.4 「修好了」以我设备为准
- 节点、桌面端、安卓端启动和更新后上报版本（提交 SHA）。
- 一个修复只有在我正在用的设备报出包含它的版本后才算交付；否则这条留在「等你 N」里并提示「还没装上」。
- 客户端和节点自动更新（`nsh-updater`、`ut-deploy`）放进 S1，不等后面。

### 4.5 上游一升级就坏
- 每个外部 CLI（`agy`、`claude`、`claude-agent-acp` 及其 Node 运行时、`pi`、`lark-cli`）在节点上锁版本；升级先跑一遍探针会话，过了再换，不过自动退回上一版。
- 组件状态灯只认实测（握手、探针），不认配置开关。坏了直接告诉我是哪个依赖、哪个版本。

### 4.6 快照与 worktree
- 同一仓库同时有多条线程在动时，每条线程自动开自己的 worktree（§办3.4），我点了才清。
- 每轮结束在本地提交一个快照到 `refs/ut/snap/<lane>/<epoch>/<n>`，用于一键回退和复核取 `base..head`。**快照不推任何远端**：公开仓的远端会把没整理的工作和可能的实例数据公开出去。
- VPS 接手靠仓库自己的远端（§1、D19），所以平时干完一段就推分支（agent 规则里写明）。

### 4.7 上下文用尽也不丢目标
- 每个任务和线程有一份进度记录（目标、已完成、下一步、约束），存在主上，agent 每轮经 `untread.progress_update` 更新；不写进仓库。
- 上下文压缩、开新会话、席位切换、兜底交接时，先注入长期规则 + 目标 + 进度。
- 测试：强制压缩后，agent 仍能说出目标和下一步，并接着做。

---

## 5. 客户端（D6、D8）

### 5.1 桌面（S1）：按项目组织的工作台（D26 定版）
借 kickoff-2027 主控工作台的思路，做成通用的：**事实留在项目自己那里**（仓库文件、issue、群），聊天只做路由；**agent 巡检算状态**，要外发的先写成**草稿进发件箱**；我在一处**审、改、预检、确认**；常用操作**一键化**。视觉与信息架构按 D26 锁定为 **Direction A v8**（交互原型归档 `docs/brand/v030-prototypes/`）：单色石墨底盘、0.5px 细线、克制语义色；全站去掉「私域 / 仅本人可见 / 仅本机」胶囊标签，隐私策略继续由后台能力边界静默守护。
- **全局与高并发左栏**：
  - **`今日`**（纯定夺与跨项目总览板，无底部输入框，汇聚「等你 N」：审批卡、发件箱待确认、看一眼卡、复核结论、「还没装上」，按该谁动排序）与 **`主对话`**（独立侧栏入口，承接不属于任何项目的事及 S1 经 `lens_read` 的复盘/卦象对话）彻底分离；界面常驻席位状态（主 agent 在哪台机器、谁在干、是不是兜底期）。
  - **左栏单树**面向 12+ 项目高并发：分组折叠、关键词/人名/线程筛选、「仅看活跃」过滤、顶部运行中/待复核快跳、多项目独立展开、超 4 线程折叠。
- **项目 = 一个工作区**：一个或多个目录（仓库、文档）+ 外部源（GitHub/GitLab issue 和 MR、飞书群、邮件标签）+ 项目目录里一份 `ut-project.yaml`（agent 可代写）：源、巡检节奏、一键动作、默认角色、外发渠道。没有这份文件的目录也能直接开线程。
- **项目页（单列叙事档案 + 右侧按需 `活页` Inspector）与四块能力**：项目主栏改为单列叙事档案（巡检现状判断 + 待批外发条 + 动作/派活开线程），所有证据、外发草稿、HTML 产物、图片与 Diff 统一在右侧按需展开的 **`活页`（Inspector）** 中查看：
  1. **线程**：agent 在干的活；实时显示工具调用、改了哪些文件、diff（`DiffView`，在右侧 `活页` 查看）；能插话、停、续，可当场换 agent。
  2. **状态**：巡检 agent 按节奏读项目的源，写一页状态（md：进展、卡点、差异、待拍板，每条附出处）。只读；待办不在 UT 里手工维护，留在项目自己的事实源。
  3. **发件箱**：巡检和线程里产生的外发（群消息、issue 评论、邮件）一律先成草稿。取消滑动确认，采用**一次点击即完成哈希锁（`outbox_preimage_v2`）与干跑预检（dry-run）并直接发出**（哈希失配或检出内部 ID 即阻断），发出内容记审计；支持内联「让 AI 帮我改稿」（走 `draft` 角色原地 `draft_version + 1` 并记 `outbox_revisions`）与仅限飞书渠道的结构化卡片预览（卡片元数据锁入哈希）。以我名义的就是底线 1 的审批卡；以机器人名义的照 kickoff 的做法默认也先确认，`ut-project.yaml` 可改成直接发※。
  4. **动作**：`ut-project.yaml` 里声明的一键动作（跑脚本、同步、重建、生成催办），点了在节点上跑，输出进一条线程。
- **看文件（D26 修订，更新原 D3 / §5.1）**：图片、md、Diff 与独立 HTML 产物统一在右侧 `活页` 查看；桌面端右侧 `活页` 直接用 `nsh` 原生 `<WebView>`（`web_view_html`，无 JS 桥、无密钥访问）在应用内渲染 agent 产出的完整独立 HTML 产物，同时保留「在系统浏览器打开」按钮；UT 不向 agent 注入窄聊天小卡片提示词。（注：2026-12-08 初版仅交系统浏览器打开，D26 修订为应用内右侧活页原生 `<WebView>` 渲染并保留系统浏览器出口。）
- **桌面原生**：菜单栏常驻显示「等你 N」（先试 nsh 自带的 `examples/tray`，不够再用 `tray-icon`）、全局快捷键（`global-hotkey`）、截图 `⌘V` 粘贴、拖文件进窗、`rfd` 选目录。
- **旧客户端不保留**：现在的 `clients/` 工作台整体作废，不迁就它的布局和交互（2026-12-08 我说：不好用，可以打碎从头来过）。
- **S1 不做（S1 vs S2/S3 边界）**：内置终端、编辑器（点 `file.rs:42` 用我自己的编辑器打开）、知识库工作台、五环视图、跨项目看板，以及完整 `人 × 事` KB 拓扑图谱、跨项目 7 日结构化事件账本/Sparkline 与 `复盘 | 六爻 | 紫微 | 八字` 四视图原生 GUI（留在 S2/S3，不绑架 S1 首版交付；S1 保持复盘/卦象在 `主对话` 经 `lens_read` 对话交互）。

### 5.2 安卓（S2）
- 先做派单和交流：项目和线程列表、跟 agent 对话、派活、「等你 N」、批卡和发件箱确认、看项目状态页、看图片和 md、HTML 用系统浏览器、系统分享进 UT。
- 走 nsh `embed-android` 薄 Kotlin 壳：FCM、`ACTION_SEND` 分享、Keystore 设备私钥、`onTrimMemory`。数据全部重新开始（D12），包名和签名不受旧 App 约束。
- 所有连接在 FlClash 开着时测。
- 看板、五环、命盘图后置。

### 5.3 nsh 用法
- 依赖用 git + tag `v0.8.1`（或锁 SHA）引具体子 crate（`nsh-core`、`nsh-base`、`nsh-testing`、`nsh-updater` 等）。crates.io 上叫 `nsh` 的是另一个无关项目，别装错。按波次主动升级；紧急小钩子用根 `Cargo.toml` 的 `[patch]`。
- #4808、#4910、#4911 是 12-07、12-08 才提的，当作长期缺口自己绕，不等上游。
- 所有 nsh 组件在 `ut-app/src/ui/` 包一层薄封装，业务视图不直接调；`DockArea` 节点一律带稳定 `id`（上游 #4808）。
- 已知缺口的绕法：选目录走 `rfd`（#4910）；聊天输入框用多行 `Input` + 自己的提交和输入法 `composing` 保护，不用 `RichEditor`（#4911）。
- 流式 Markdown：`pulldown-cmark` 解析前先补齐未闭合的代码围栏、行内代码、`$`、表格行、半截链接，并处理中文标点紧挨 `**` 的边界；只重解析尾部活跃块。
- 纯状态和排版逻辑放 `ut-client`（不依赖 UI，`cargo test` 秒级）；UI 交互用 `nsh_testing::Headless` 测。
- 探针不过的组件按 §8 P1 的退路换组件，不换框架。

---

## 6. 飞书重做（D11）

- **定位**：飞书是**信息来源**和**推送、批卡出口**。私聊照样能找到主 agent（消息进主对话 lane），但主要跟 UT 说话的地方是桌面和安卓。※
- **收**：应用长连接用 Rust 自写（`tokio-tungstenite` + `prost` 解 `pbbp2.Frame`，约 300 行，3 秒内 ack，参照官方 Node SDK 的行为）。大事件会分包，按头里的 `sum`、`seq` 和 `message_id` 重组。断线（log.md 实测约 90 秒，期间卡片点击会丢）恢复后，用 API 补拉断线期间的消息，并把未决的卡重新推一次。`lark-cli event consume` 不用：仓库 `docs/tech/log.md` 实测过它在应用已有长连接时拒绝启动、CardKit 每次约 2.9 秒。
- **以我身份读**群消息、已读、邮箱，以及批准后以我名义发：主上的 `lark-cli`（user 身份）。以我身份读，所以我在别处回过的消息也看得到。
- **S1 验收用例**（来自真实踩坑，写成自动化测试）：
  1. 我在任何地方回过的事，不再提醒（含断线重连后补拉到的）；
  2. 给我看的任何文字里不出现 `oc_`、`ou_`、`om_` 这类内部 ID，一律先解析成群名、人名；
  3. 闲聊不立成事项；事项粒度按「我会去追的事」，不按消息拆；
  4. 摘要只写确实发生的，附出处，并写明这次读了哪些群、哪些人；
  5. 外发卡授权过期先续期，`awaiting_auth` 恢复后自动补发，断线期间点的卡不丢；
  6. 每天的六爻和日运准时到，漏跑自动补跑并告警；
  7. S1 期间手机上只有飞书：「看一眼」卡、审批卡、发件箱草稿在飞书上都能批，长任务不用等我回电脑。
- 第 3 条的判定：用 §2.3 里我标的 50 条金标，闲聊误立率和粒度一致率的阈值在 S0 定。

---

## 7. Crate 布局（6 个）与依赖边界

| Crate | 产物 | 职责 | 只许依赖 |
|---|---|---|---|
| `ut-protocol` | lib | 线协议类型、Noise NK（`snow`）帧与分片、`/api/v1` `/node/v1` 类型、`schemars` 快照 | 无 |
| `ut-relay` | lib + bin | 端到端加密中继，只转密文 | `ut-protocol` |
| `ut-hub` | lib + bin（`ut`、`ut-hub`） | §1 主的全部职责；存储、发件箱、飞书、定时与项目巡检、`ut-project.yaml` 解析、记忆、`untread` MCP（`rmcp`）、会话监工、角色表 | `ut-protocol` |
| `ut-node` | lib + bin | ACP 适配（`agent-client-protocol`）、席位、一次性调用、版本上报、外部 CLI 锁版本 | `ut-protocol` |
| `ut-client` | lib | 与 UI 无关：连接状态机、幂等写队列、数据模型、「等你」聚合、流式 Markdown 修复、平台胶水（`keyring-core` 各 store、`rfd`、`tray-icon`、`global-hotkey`、登录 shell `$PATH`） | `ut-protocol` |
| `ut-app` | lib + bin | nsh 界面（桌面、安卓） | `ut-protocol`、`ut-client` |

- 跨 crate 只经 `ut-protocol`，Cargo 编译期强制。`/api/v1`、`/node/v1` 只加不减，快照从 Rust 首版起算（`cargo test -p ut-protocol`）。
- workspace `unsafe_code = "deny"`；绕不开的 FFI 集中在该 crate 的 `ffi` 模块，模块上 `#![allow(unsafe_code)]`，每处写 `// SAFETY:`。
- 第 7 个 workspace 成员 `ut-deploy`（`deploy/v030/ut-deploy`，G1 的运维工具）不是产品 crate：不依赖、也不被上面 6 个依赖，只用 `ed25519-dalek`、`sha2`、`hex`、`serde_json`、`libc`（常量）和 std。

### 7.1 复用清单（2026-12-08 查过均在维护；P 探针确认后锁版本）
| 需要 | 用 | 我们只写 |
|---|---|---|
| ACP | `agent-client-protocol`（官方） | per-agent 小补丁 |
| MCP | `rmcp`（官方） | `untread` MCP 工具 |
| Noise NK | `snow` | Envelope、分片、重放窗 |
| SQLite | `rusqlite`（`bundled`，含 FTS5） | 新表结构 |
| 飞书长连接 | `tokio-tungstenite` + `prost` | `pbbp2` 帧处理 |
| 飞书 user 身份 | 官方 `lark-cli`（外部命令） | 调用封装、打码日志 |
| Markdown | `pulldown-cmark` | 流式补齐 |
| 密钥库 | `keyring-core` + apple / windows / dbus-secret-service / android store | — |
| 备份 / 记忆 git | `age` / `gix` | — |
| 桌面原生 | `rfd`、`tray-icon`、`global-hotkey` | — |
| 客户端 UI | `longbridge/nsh` | `ui/` 薄封装和视图 |
| 历法、排盘（S3） | `tyme4rs`；排盘照旧调现成插件脚本 | 结果解析 |
| 文档提取、S3（S3） | `xberg`、`object_store` | — |

### 7.2 工程护栏
- **G1 VPS 不编译**：只在 CI 和开发机构建。CI 产出 Linux x86_64/aarch64 二进制 + `SHA256SUMS` + Ed25519 签名；`ut-deploy` 下载、验签、原子切换 `current` 软链、重启；15 秒内没打印 `hub up` 就切回上一版并记 `ROLLBACK_FROM`。
- **G2 SQLite 并发**：1 个写线程 Actor（`mpsc` + 显式 `BEGIN IMMEDIATE`）+ N 个只读连接（`query_only = ON`）；`bundled`，不链系统 libsqlite3；`trigram` FTS 对少于 3 字的中文查询回退参数化 `LIKE`。
- **G3 大载荷流式**：大于 1 MiB 的传输用 64 KiB 临时文件流式读写 + 增量哈希，不整文件进内存。
- **G4 桌面 OS 细节**：图形界面启动时跑一次 `$SHELL -lic env`（3 秒超时，有保底）拿完整 `PATH`；Windows 子进程 `CREATE_BREAKAWAY_FROM_JOB`，关窗不连坐；macOS 打包由内向外逐个签名，编译期烤入更新验签公钥。
- **G5 防脑裂**：每个主由 `hub.key` 公钥指纹派生 `hub_id`；客户端缓存、草稿、游标按 `hub_id` 隔离；主连不上时绝不静默改连别的主。

### 7.3 形式化
TLA+ 留三套，在对应 crate 落成状态机测试（`proptest` / 交错测试）：`DispatcherInbox`（一条 lane 同时一个 run，不丢唤醒）→ `ut-hub`；`ApprovalOutbox`（一个 `approval_id` 只生效一次，授权恢复后精确投递一次）→ `ut-hub`；`TaskLifecycle`（`attempt` 单调，旧 attempt 晚到丢弃；兜底交接与回来复核不重复）→ `ut-hub` + `ut-node`。其余三套后置。

---

## 8. R0 探针（S1 开写前）

| 探针 | 验证点 | 门槛 | 不过时 |
|---|---|---|---|
| **P1** nsh 桌面 | `Headless` 跑通；macOS 冷启 ≤ 250 ms、空载 ≤ 45 MB；流式中文 `TextView`、`DiffView`、多线程列表、输入法 `composing`、截图粘贴、`rfd`、`examples/tray` | 全过 | `DockArea` 不行换 `SplitView` + `Tabs`；`DiffView` 不行用 `TextView` 渲染统一 diff；托盘不行用 `tray-icon`；不换框架 |
| **P2** agy-acp（Rust） | `agent-client-protocol` 跑 `agy acp --stdio`：新建、发消息、取消、`session/load`、`session/resume`、`session/set_config_option`、`session/compact`、会话中再发 `session/prompt` 插话、`request_permission`、MCP 桥注入与 §3.2 令牌、会话级人设注入、没容量和额度错误识别；跑完真仓库 `git status` 干净；同一适配跑 `claude-agent-acp` 完成一次交接，并定下它的最宽权限模式；**补验**（Antigravity 复盘，12-09）：agy 自带的子代理、定时、并行编排、内置浏览器、用户技能和已有 MCP 在 ACP 模式下是否可用，规则与 MCP 配置的实际加载路径（§4.3） | 全过，且符合 §2.2；补验项记结果，不设门槛 | SDK 缺的方法走原始 JSON-RPC；缺的事件给上游提 issue；交接改为新会话 + 交接文本；agy 的编排在 ACP 下不可用时，由 `ut-hub` 的 lane、调度、`untread.messages` 承接「派活 → 回告 → 串行审合」，缺口记进 S1 |
| **P3** 飞书长连接 | 自写 `pbbp2` 帧：保活、3 秒 ack、分包重组、`im.message.receive_v1`、`card.action.trigger`、断线后补拉、CardKit 限频流式更新、日志零密钥 | 全过 | 调退避和限频参数 |
| **P4** 中继 | `snow` Noise NK 握手、分片、重放拦截；桌面 ↔ 中继 ↔ 主跑通 | 全过 | 硬门槛，不设退路 |

数字回填 `docs/tech/log.md`。P3 在停掉 TS 主的窗口里连线上应用测（没有单独的测试应用，log.md 记过）：同一应用同时多条长连接会互相抢事件。安卓探针（`embed-android`、Keystore、分享、FCM）放 S2 开头。

---

## 9. 波次与切换

### 9.1 波次
| 波 | 做什么 | 准出 |
|---|---|---|
| **S0** | 13 crate 骨架合成 §7 的 6 个；P1–P4；design 正文清旧段落（已做 01/08/09）；**四份定稿**：`ut.db` DDL、`/api/v1` 与 `/node/v1` 首版类型快照、`roles.yaml` 与 `ut-project.yaml` 的 schema（各带一份虚构样例）、席位状态机（状态、触发、谁写）；一个**假 ACP agent**（能按脚本注入没容量、额度、断网、慢响应），供 §4 的端到端测试用；开始收**回归样例**（见下） | 探针数字回填；四份定稿过我审；`cargo check/clippy/test` 绿 |
| **S1** | 一波做完（D20）：`ut-hub`（lane、发件箱和审批、定时、项目巡检、记忆和 `self/` 的 MCP、飞书收发、角色表、会话监工）、`ut-node`（ACP 适配、席位与 VPS 兜底、§4 全部、版本上报、自动更新）、`ut-relay`、`ut-app` 桌面（§5.1 全部，含项目工作台；Wave D 的 PTY、外部会话接入与分屏属于已交付的 S1 escape hatch）、`ut-deploy`；§2.3 模型比测 | §6 七条验收自动化全绿；§3.2、§3.3、§4.1、§4.2、§4.4、§4.7 各有端到端测试（假 ACP agent）；断开 Mac 测一次席位切换和切回；回归样例在 UT 里跑一遍，结果不比直接用 agy 差，由我判；挑一个真项目配好 `ut-project.yaml`，巡检出状态页，发件箱里确认发出一条消息；然后按 §9.3 原地切换 |
| **S2** | 安卓（§5.2）、FCM、分享 | 我在手机上派一次活、批一张卡、看一份 HTML |
| **S3** | 按真实使用再长：完整知识库工作台、看板的跨项目拓扑、五环视图、命盘图（SVG + `resvg`）、浏览器 MCP 接入。Wave D 的 PTY、外部会话接入与分屏已作为 S1 escape hatch 交付，不再重复列入 S3。 | 按需逐项定 |

**回归样例**（D20）：S0、S1 开发期间我日常主力用 Antigravity。从我的 agy 会话里挑典型任务（改代码、调研、写文档、飞书和邮件事务、并行多线程、没容量后续跑），整理成回归场景：输入、期望行为、怎么判；另补三类（12-09 复盘）：非代码项目的看板巡检、带最多轮次和到期的定时巡检、只读展示页不擅自加输入。原始会话只留在本机（`~/.config/ut/regression/`），仓库里只放改写成虚构数据的版本。每周补一次，S1 准出时整套跑。

**决定清单与交接**：现行的决定清单和最新交接文档散在 agy 会话目录里，切换不会带走。切换前把仍有效的拷进对应项目：UT 自己的进本仓库 `docs/`，其他项目进各自仓库或 `~/.config/ut/`，不进本仓库（底线：公开仓库不放实例数据）。

### 9.2 改名（D10）
| 旧 | 新 |
|---|---|
| `sbot.db` | `ut.db`（新库，D12） |
| `sbot` 命令 | `ut` |
| `sbot-deploy`、`sbot-deploy.timer` | `ut-deploy`、`ut-deploy.timer` |
| `sbot-hub.service`、`sbot-relay` | `ut-hub.service`、`ut-relay` |
| 系统账号 `sbot`（主）、`sbot-h` / `sbot-w`（节点、worker） | `ut`（主；VPS 节点默认也用它，D18）；`ut-w` 只留给可选的隔离件（§10） |
| `/srv/sbot`、`/srv/data/sbot-app`、`/etc/sbot` | `/srv/ut`、`/srv/data/ut-app`、`/etc/ut` |
| 系统账号 `sbot-relay` | `ut-relay`（中继独立账号，看不到 `/srv/ut`） |
| `~/.config/sbot`、`SBOT_HOME` | `~/.config/ut`、`UT_HOME` |
仓库文档、代码、`deploy/` 里新写的一律用新名；线上路径在 §9.3 切换时一次改完。
路径语义按旧布局一一对应※：`/srv/ut` = 主的 `UT_HOME`（`config/`、`secrets.env`、`ut.db`、`agent-home`，即旧 `/srv/sbot`）；`/srv/data/ut-app` = 代码与发布目录（`releases/`、`current` 软链、`ut-deploy` 的 root 专属 `state/`，即旧 `/srv/data/sbot-app`）。细节 `deploy/v030/README.md`。

### 9.3 原地切换（D9、D12）
推荐流程：首次拷贝 → `deploy/v030/install.sh --replace-ts --sync-cmd '<最后一次同步>'`（`deploy/v030/README.md`）。
1. 切换前在一份线上文件副本上完整演练两遍（仓库规矩）：只走 `shadow`，不连飞书长连接、不发消息（同一应用已有长连接时会冲突，见 `log.md`）。
2. 按 §9.2 改路径和账号；TS 主还在跑时做**首次拷贝**：`agent-home`（记忆 git、`self/`）、`self.yaml`、配置、`secrets.env` 进 `/srv/ut`。`--replace-ts` 停 TS 前查不到就拒绝。
3. 停 TS 主，最后一次同步※。2026-12-08 时它是作者 Mac 上 UnTread 桌面端内置的 local-hub；12-09 起在跑的 TS 主是 green VPS 上的 `ut-hub.service`（`log.md`），所以停的是它，unit 同名，由 `install.sh --replace-ts` 替换：停 TS → 跑 `--sync-cmd`（owner 用它 rsync 上面那些）→ 再查一次数据齐全 → 起新主。钩子失败或数据不齐，自动回到 TS。旧库只读存档，**不改动**。
4. `ut-deploy` 装预编译 `ut-hub`，`ut.db` 空库起步；接管同一个飞书应用。
5. 从飞书重读近 30 天※的消息，按 S1 期间比测定下的模型重分拣（§2.3）；花费上限默认 $30※，超了停下问我。
6. 旧客户端失效；桌面端和节点按新流程配对。
7. 回滚：停 `ut-hub`，起 TS 主开旧库即可（旧库没动过）；代价是切换期间新产生的记录不在旧库里。
8. 知识库切换按 D24 运行：不让 TS 与 Rust 同时成为权威写入器，停旧业务写入口和旧 `⌘5` 工作台。Rust `ut-hub` 接入只读 `LegacyKbBridge`，由 `policy.rs` 显式下发 `caller / origin / lane / scope ceiling`，返回强制携带 `source=legacy_ts`、`freshness`、`last_updated_at`、`migration_epoch`、`scope`，不得让 `memory_search` 冒充完整 KB。旧 `kb.sqlite` 与 Vault 作为只读来源，另起独立 append-only `migration capture queue`，不写回旧库，持续记录切换期间的新文件、会话和来源变化。后续 Rust `ut-kb-*`（`model/store/search/ingest/vault/sync/policy/curation/bridge/api`）从队列幂等导入，并用双读 parity 验收。

---

## 10. 对象关系与逃生舱边界

S1 的权威关系固定为：

```text
Project → Lane → Run → ACP Session
```

- `Project` 是事实与定夺的归属，不是 agent 会话；一个项目可有多条 `Lane`。
- `Lane` 是连续工作流与输入队列的边界；每轮 `Run` 只属于一条 lane。
- `Run` 是一次有 fence、attempt、请求配置和有效配置的执行；不要把它等同于会话。
- `ACP Session` 是节点上的可复用执行载体，由 `lane_sessions` 记录；它可跨多个 run 复用，但不能跨 lane 偷渡上下文。
- `External Session` 是从本机 CLI 发现并显式接入的外部会话，只能通过 `ThreadAttachSession` 形成一条新的 lane/session 关系；它不是隐式的 run 来源。
- `PTY / terminal` 是节点工作目录的观察与接管面，不是新的 lane 或 run；释放后台 agent 后才允许接管同一工作目录。
- `Snapshot` 是 run 结束时的可回退文件状态引用；`Fork` 是从 snapshot 派生的新 lane，不改变原 lane 的历史。

因此项目页展示应优先回答「项目事实、当前 lane、最近 run、有效 agent 配置」，而不是把 patrol、PTY、外部 session 或 snapshot 混成业务进度。巡检沿用长期角色和已有 `agent-home` 记忆，不另造独立 bot 子系统：它只读项目源，写状态页和建议；建议进入现有「等你」/建议队列，不直接派活、改仓库或外发。

## 10.1 后置清单（S3 以后，按使用再定）
从 Antigravity 用法借的候选（12-09 复盘，按使用再定落 S1 还是更晚）：每项目决定清单（`ut-project.yaml` 的 `decisions`）、四段加回滚的交接导出、发件箱草稿的评论线程和修订历史、多评审汇总卡、写合分离的审合队列、看门狗与带 `max_runs`/`expires` 的定时、线程头部「当前焦点」、规则沉淀的字节预算和不沉淀清单。Orca 录播复盘新增的候选只有工作方法：长期角色保留使命和可审阅记忆，巡检先只读产出建议，人工决策统一进「等你」，设计与验收先于并发。它们不新增产品实体，也不把账号轮换、插件商店、内置浏览器或多模型 council 引入 S1。
知识库（联邦检索、在线源、Vault）、作战室、任务依赖图和评审态、改进机制自动开 PR 与 C 级发二进制、自写 Chrome 扩展（用节点上的浏览器 MCP 代替）、Health Connect、Skill 自动提炼、专项幕僚、其余三套 TLA+、Linux 隔离件：`ut-w` 独立账号、bwrap、iptables 出网链（可选运维件，D18 默认不装）。

## 11. 这一轮否掉的
- 自写模型循环 `ut-hub-runner`、`genai`、LLM 凭证代理、多 Key 轮转、Active Image Manager、MCP 三档压缩、四档模型 → D5，主 agent 和轻活都交给指定 agent，2026-12-08。
- 原地打开 v9 `sbot.db`、Rust↔TS 线协议互通、旧设备私钥继承 → D12，空库起步、设备重新配对，2026-12-08。
- 飞书收事件用 `lark-cli event consume` → 仓库实测过不行（log.md），2026-12-08。
- 界面建在 Paseo 上 / fork T3 Code → D6 自己写，2026-12-08。
- R7 一次性全切 → 按使用分段，S1 就原地切，2026-12-08。
- 主 agent 一直跑在 VPS 上 / 只跑在 Mac 上 → D7，2026-12-08。
- 节点内置 `ut-pty` 进第一段 → S3，2026-12-08。
- 把 `herdr` / `herdr-core` 作为节点强依赖 → 上游断代、缺陷多，2026-12-08（沿用）。
- 首期跟进 Alma 的远程桌面推流与全天录屏 → 隐私，2026-12-08（沿用）。

## 12. Fable 终审三问（2026-12-08 我已答）
| # | 问题 | 我的答复 |
|---|---|---|
| Q1 | VPS 兜底节点和主同机，是否强制独立账号隔离？ | 不隔离，先宽松地干，相信模型的自觉 → D18 |
| Q2 | Mac 离线时 VPS 能接什么？ | 正常干活也接，只能用 headless 模式；代码平时及时推 git → D19 |
| Q3 | S1 是否拆成 S1a / S1b？ | 不拆，直接做；之前我日常主力放在 Antigravity 上，给回归样例当参照 → D20 |
