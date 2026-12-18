# v0.30 S0 四份定稿

施工真源是 `docs/tech/12-rust-migration.md`（下称 12）。这里是 12 §9.1 S0 准出要 owner 审的四份东西，给 S1 施工 agent 直接照着写。规约没定的点集中在文末：Q1–Q13 已定（※ = 默认值，owner 可否）。

| # | 东西 | 文件 |
|---|---|---|
| 1 | `ut.db` DDL | `schema.sql`（真源）、`schema.md`（每张表为什么存在） |
| 2 | `/api/v1`、`/node/v1` 首版类型 | `crates/ut-protocol/src/api/`、`src/node/`；快照 `crates/ut-protocol/snapshot.json` |
| 3 | 配置文件 schema + 虚构样例 | `roles.schema.json` + `roles.example.yaml`；`ut-project.schema.json` + `ut-project.example.yaml` |
| 4 | 席位状态机 | `seat-state-machine.md` |

之后补的：`ut-home.md`（主的 `UT_HOME` 布局），`node.md`（节点给 claude-agent-acp 的供应商环境、探针时机与时限），`sources.example.yaml`（外部源 `UT_HOME/sources.yaml` 虚构样例，Wave 6）。

## 怎么验证

```
cargo test -p ut-protocol          # 快照只加不减、样例能解析、帧能往返
sqlite3 :memory: '.read docs/tech/v030/schema.sql'
```

- 快照检查（`src/api/snapshot.rs`）：删类型、删字段、删枚举值、改类型或 format、新加必填、收紧额外字段，测试都失败并列出位置。`$ref` 旁边的同级关键字（带标签枚举的标签字段）照样比；`enum` / `const` / 纯取值的 `oneOf` 展平成值集再比，换写法也查得出删值；独立的配置 schema 没有 `roots`，根对象自己也比。只有加法也失败，提示用 `UT_SNAPSHOT=update cargo test -p ut-protocol` 把加法写进基线，让变化进 diff 被人看到。CI 不设这个变量，所以基线不会被悄悄重建。
- 两份 `*.schema.json` 由 Rust 类型生成（`config_schema::<T>()`），测试比对磁盘上的文件，规则同上；样例 YAML 用 `serde_yaml_ng`（dev 依赖）反序列化成同一组类型。

## 协议要点（`ut-protocol`）

- **帧**：Noise 通道里跑带标签的 JSON 帧，不再套 HTTP 路由。客户端 → 主 `ClientFrame`：`hello`、`auth`、`pair`、`query`、`write`、`subscribe`、`expand`；主 → 客户端 `HubFrame`：`challenge`、`welcome`、`pair_result`、`refused`、`reply`、`durable`、`delta`、`snapshot`、`beat`、`reset`。节点同理（`NodeFrame` / `HubToNode`）。理由：一个枚举让快照覆盖全部操作，主那边 `match` 是穷尽的。
- **握手**：`AuthProof.signature` 签 `types::auth_transcript(h, hub_id, nonce)` = `"ut-auth/v1" || h || len(hub_id) || hub_id || nonce`，`h` 是 `NoiseTransport::handshake_hash()`，签名只对这条通道有效。主拒绝时发 `refused`（`wrong_hub` 带对方 `hub_id`、`upgrade_required` 带最低协议、`device_revoked`、`auth_failed`）后断开，客户端明确提示、不静默改连（G5）。
- **配对**：`PairRequest` 不带角色，角色以邀请记录 `device_invites.role` 为准，`PairResult::Paired` 回告。`PairInvite` 的明文链接只在那一次回执里出现；`client_ops` 存 `invite_already_issued`，同键重试拿到它（请重新生成），库里 CHECK 兜底。
- **幂等写**：`ClientFrame::Write` 的 `client_op_id` 是必填字段，没有它反序列化就失败。主存 `client_ops(device, client_op_id, request_hash, result)`：重试拿同一个回执（同 `seq`），同键换内容回 `client_op_reused`。回执带 `seq`，客户端追到它再去掉乐观层。
- **事件**：`Durable { seq, ts, change: upsert{data: EntityView} | delete{entity, id} }`，内容是发送时现取的视图；`Delta` / `Snapshot` 只发给展开了那一项的连接；`Beat` 20 秒一次带最新 `seq`。
- **S1 闭环要的读**：`Bootstrap` 带线程、运行中的 run、项目、等你、未决审批、未终态外发、未结束任务和复核、席位、设备、节点、角色、组件灯；`Query` 有各实体的列表（`*_list`，`before` / `next` 翻页）和单查（`*_get`）；`ThreadItems` 把我发的输入以 `kind = user` 的条目合进时间线（`id = in:<input>`，带来源和附件）。
- **写的语义定死**：`OutboxEdit` 同一行原地升版（版本加一、旧版进 `outbox_revisions`、重算哈希、清预检，已批回到 `queued_unsent`，绑定的卡原地升版要重批）；`NodeSettings` 整份覆盖（空 = 不限 / 不接席位，不存在「空 = 不改」）；席位 `blocked` 时发往席位 lane 的 `ThreadSend` 回 `unavailable`。
- **外发哈希**：`content_hash = sha256(policy::outbox_preimage(身份, 渠道, 目标, meta, 正文))`，长度前缀编码；主题、抄送、回复哪条（`OutboxMeta`）也进哈希。
- **等你 N**：主算 `WaitingView` 并推流（不是客户端各自聚合），这样桌面、安卓、飞书、托盘看到的是同一个 N（见 Q7）。
- **节点**：ACP 原始消息留在节点里，翻成 `AgentEvent` 再上来；不把官方 SDK 的类型放进快照（两周 5 个版本，放进来等于上游替我们决定什么算「减」）。每条上行带 `Fence { lane, run, attempt, epoch? }`，主只认当前值（S2）。只有席位 lane（`policy::is_seat_lane`：主对话和一般线程里角色为 `main` / `fallback` 的）带 `epoch`。
- **节点事件编号（S1 接线 ②）**：每个 `(run, attempt)` 的 `AgentEventFrame.seq` 从 1 起连续。主只收 `last + 1`；跳号的不应用、游标不动，并立即回 `HeartbeatAck`（每节点至多 250 ms 一次）让节点按 `runs` 游标补发。游标只报**已落库**的 `seq`（流式文本块随批量落库一起推进），所以主重启后节点手里仍有缺的那段。节点补不出的一段（断线缓冲 2048 条满、未确认日志每 run 4096 条满）发 `NodeFrame::EventsLost { fence, from_seq, to_seq, reason }`：主在 `from_seq ≤ last + 1 ≤ to_seq` 时记一条 `notice` 条目「丢了 N 条事件」、游标推到 `to_seq`、接着收。同一缺口超过三个心跳周期仍补不上（老节点、bug），主自己记同样的条目并跳过。不卡住，也不静默丢。这是对 S0「run 内单调」的收紧，类型上只加了 `EventsLost`。
- **心跳列会话**：`NodeHello.sessions` / `Heartbeat.sessions` 列节点手里的**全部**会话（席位 lane 和不带 `epoch` 的任务类 lane），主按它判自己派到该节点、已回执的每个 run：连两拍不在列表里算丢（`node_dropped_run`），连两拍空闲而 run 未结则收尾。只有席位 lane 复用节点上空闲的会话；任务类 lane 每个 run 自己开会话（按 run 选 agent）。轻活 `OneShot` 不是 run，心跳不管。节点的命令应答缓存（同 id 同内容重发回同一答复）留 15 分钟、至多 1024 条，超出先丢最旧的。
- **节点的其余通道**：Blob 双向分块（`BlobGet` → `Blob`、`BlobPut` → `BlobAck`，每段 ≤ 64 KiB，按 sha256 幂等，G3）；`ut-project.yaml` 由节点读原文、主解析（`ProjectWatch` 回一次，之后变了节点主动推 `ProjectFile`）；`GitDiff` 供 `Query::Diff`；`RulesSync` 把长期规则写进各 agent 用户级规则文件里 UT 管理的那一段，`NodeHello.rules_hash` 不同就重发（12 §4.3）；握手拒绝同客户端（`HubToNode::Refused`）。
- **MCP 桥**：`McpCall` 每次带桥令牌（`SecretToken`，`Debug` 打码、丢弃时清零），主无状态校验哈希、到期和绑定。**一个 run 一张**：`StartSession.bridge` 和新 run 的 `Prompt.bridge` 都带新签发的令牌，插话（`interject = true`）不带、沿用当前 run 的令牌和来源，所以定时 run 里我插话不会升级成 `owner`。签发时按 `policy::self_scope(来源, 场所)` 算死 `self/` 范围存进 `bridge_tokens.self_scope`：`owner` 在客户端或私聊 = 整份，在群或工作台 = 条目级；`job` / `system` = 条目级；他人 = 不给（§读5.1）。节点只经桥自己的管道把令牌交给桥进程。
- **读的一方要容忍新变体**：只加不减意味着老客户端会收到不认识的枚举值。`ut-client` 和 `ut-node` 解帧时遇到未知标签记日志、跳过这一帧或显示「未知」，不崩。
- **握手帧放在哪**：`ChannelHello`、`AuthChallenge`、`AuthProof`、`PairRequest` 暂放 `api::types`（客户端和节点共用）。如果 `noise.rs` / `frame.rs` 那边把设备签名挑战做进帧层，这几个类型挪过去，快照里改成引用（类型名不变就不算减）。

## 角色默认

文件没写的角色用这些；原生工具和权限模式按角色写死在代码里，不在 `roles.yaml` 里（那份文件 agent 也能代写，放进去等于 agent 能给自己放宽）。

| 角色 | 默认 agent | 在哪跑 | 权限 |
|---|---|---|---|
| `main` | `agy` | `seat` | 最宽（`SessionMode::Widest`） |
| `fallback` | `claude-agent-acp` | `seat` | 最宽 |
| `review` | `other_than_producer: [agy, claude-agent-acp]` | `seat` | 只读 |
| `patrol` | `agy` | `seat` | 只读（读项目目录；状态页和草稿经 MCP 写回主）；`ut-project.yaml` 的 `roles.patrol` 只能选只读角色 |
| `group_worker` | `agy` | `seat` | 隔离群协作者（Issue #507）：运行在 `feishu:chat:*` 非席位 lane，强制 `OriginKind::Other` / `SelfScope::None`（绝不读 `self/`），工作目录锁死在项目根，仅可经绑定 `as: bot` 外发 |
| `triage`、`draft`、`commit_check`、`title` | `claude-agent-acp` + `claude-haiku-5-5`※（D22；§2.3 比测后可改） | `any` | 一次性调用，原生工具真关（`tools: []`、`strictMcpConfig`、`settingSources: []`）；改指 agy / pi 时带工具跑并标「原生工具未关」 |
| `lens_read`、`dream` | 同上 | 固定 `hub`，写别的拒绝加载 | 一次性调用，原生工具关 |

## `ut-project.yaml` 要点

- 群和人只写显示名，主解析成内部 ID 存 `project_bindings`；重名时出卡让我选一次。理由：这份文件常在公开仓库里，ID 是实例数据。
- `aliases`：内部代号、交付物编号前缀、简称（只写显示文字，校验拒 `oc_` 这类 ID）。`dirs[].branch`：在该目录开线程 / worktree 时的默认基线分支，`ThreadCreate` 没给 `branch` 时按工作目录匹配到的那项继承，显式给的优先。
- 分拣归项（`events.project_id`）按序取第一个确定的：① 该群的 `project_bindings`；② 文件 `feishu_chat` 显示名唯一命中，顺手写绑定；③ 工作事件的摘要 / 引用消息 / 群名唯一命中某项目的 `aliases`（ASCII 代号按词边界，两个以上项目命中算不确定）；④ 同一次分拣调用里模型按对话内容填的 `project`，只认 `work` 事件、在用（未归档）项目的 id，编造 / 归档 / 个人事件一律不归。提示词里的项目目录只有名字、≤80 字简介和别名（内部 ID 抹掉），最多 40 个。归项后 emit `project`。
- 项目时间线从知识库补历史：实体或域按 id / 名字 / slug / 目录名 / `aliases` 匹配；另外摘要里出现「够独特」的别名（纯 ASCII ≥ 4 字符、其他 ≥ 3 字符，ASCII 按词边界）也算，挂在泛实体或没有实体的历史事件因此能找回。范围不变：只 `work:*`、非 `private_self`、跳过主自己同步进去的。
- 外发渠道按 `as` 区分：`as: owner` 没有 `confirm` 字段（写了就解析失败），底线 1 不能在文件里关掉；`as: bot` 的 `confirm` 默认 `true`，写 `false` 才直接发 ※；`as: bot` 的渠道是 `BotChannelSpec`，没有 `email`（Q13）。机器人飞书外发可通过 `OutboxMeta.attachments` 携带项目相对路径交付件（由 `ut-node` 校验目录边界与白名单扩展名并走 `BlobPut` 转为不可变 `BlobRef` 锁进 `content_hash`，`ut-hub` 经 `im/v1/files` 上传发出）。
- 群内无人值守协作者（`group_agents[]`，Issue #507）：显式 opt-in，必须绑定同群 `as: bot` 外发渠道并列出非空 `allowed_senders` 显示名白名单；agent 可代写，但未经 owner 一次性 `glance` 确认卡批准前不激活，修改群名/白名单/触发模式/渠道自动失效重审；实时消息忽略机器人自身防循环，经 `not_before` 防抖合并并受 `max_runs_per_hour` 预算护栏约束。
- `patrol` 的 `every` / `cron` 二选一，主加载时检查；一键动作 `run` 是 `{ command }` 或 `{ prompt, role? }`，`node` 只能是 `seat`、`any` 或指定节点，不能是 `hub`（12 §3.1：主账号下不跑命令和带工具的 agent）。要写发件箱的 agent 动作得用开会话的角色（`main`、`patrol`），`draft` 这类一次性调用没有 MCP。
- 发件箱：所有外发先进 `outbox`（`queued_unsent`）。要人确认的（以我名义的全部、机器人名义且 `confirm: true` 的）都开一张 `approvals(kind = send)`：一条路径、一份审计。批准锁住 `content_hash`；发送器在同事务校验 `approved_hash = content_hash` 才发，改稿让旧批准失效。

---

## 规约没定的点

Q1–Q13 已过主控与 Neon 交叉审。已定（※ = 默认，owner 可否）。

| # | 问题 | 定的 | 落在哪 |
|---|---|---|---|
| Q1 | 巡检用哪个角色？12 §2.1 的角色表里没有。 | ※ 新增 `patrol`：默认 agy、跟席位、只读；项目配置不能把它改成可写（`roles.patrol` 只接受只读角色） | `RoleName::Patrol`、`project::ReadOnlyRole` |
| Q2 | agy 登录失效 / 封号算不算兜底触发（E4）？ | ※ 分情况：两者都立刻切 `fallback` 并出卡写清是哪家。登录失效按 `(node_id, agent)` 隔离，只标那台；封号停探针，等 owner 在卡上确认再探 | `seat-state-machine.md` E4、§5；`agent_health` |
| Q3 | 切回防抖只有「连续在线 120 秒」够不够？ | ※ 加退避：首选节点 30 分钟内因掉线丢席位满 3 次，所需稳定时长翻倍，封顶 15 分钟，稳定 2 小时复位；退避状态落库 | `seat.return_stable_ms`、`seat.preferred_losses_json` |
| Q4 | 「复核途中 agy 又没容量：不再触发兜底」的范围？ | ※ 只指复核任务自己：它暂停、它的错误不算进兜底判据；主对话自己没容量 10 分钟仍照常兜底 | S7 |
| Q5 | 要不要「我手动把席位钉在某台 / 某个 agent」？ | ※ S1 不做，需要时加 `Command::SeatPin`（只加不减，成本低） | — |
| Q6 | 时限默认值 | ※ 心跳 15 秒、节点租约 45 秒、主接管 60 秒、切回 120 秒（退避封顶 15 分钟）、兜底 10 分钟、探针 5 分钟；另加 `draining` 等待点 5 分钟 | 租约必须小于接管（S3） |
| Q7 | 「等你 N」谁算？12 §7 写在 `ut-client` 的职责里。 | ※ 主算并推 `WaitingView`，`ut-client` 只排序、分组、显示。`approvals(kind = send)` 与对应的 `outbox` 不重复计数（算卡一条），`awaiting_auth` 单独一条。**12 §7 那一格的措辞待合规约时同步** | `views::WaitingView` |
| Q8 | 机器人名义要先确认的草稿，也开 `approvals(kind = send)` 吗？ | ※ 是，和以我名义的走同一张表；`ApprovalView.identity` 标明身份 | `views::ApprovalView` |
| Q9 | `/api/v1` 改成带标签的帧，不再按路径（触6.4 原写「路径和语义不变」）。 | ※ 改；操作名沿用原路径的语义（`thread_send`、`approval_decide`…）。**08 §触6.4 那句待合规约时同步** | `api::ClientFrame` |
| Q10 | §6 验收 3（闲聊不立、粒度）的阈值，12 §6 说「在 S0 定」。 | ※ 在 50 条金标上，闲聊误立率 ≤ 5%（分母 = 金标里的闲聊条数）、粒度一致率 ≥ 85%、漏立率 ≤ 5%，其中需回复或要拍板的 0 漏 | 不在这四份的范围里，但 S0 要定 |
| Q11 | 巡检旧状态页留多久？ | ※ 30 天，每个项目至少保留最新 1 条正常页 | `patrols` |
| Q12 | 首选节点怎么标？ | ※ `seat_rank`（我在设备页设，Mac 0、VPS 1），同值按 `device_id` 升序；不按平台名硬编码 | `devices.seat_rank` |
| Q13 | 邮件外发能不能 `as: bot`？ | ※ 不能：拆出 `BotChannelSpec`（没有 `email`），schema 层静态拒绝 | `project::BotChannelSpec` |
