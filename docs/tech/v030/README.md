# v0.30 S0 四份定稿

施工真源是 `docs/tech/12-rust-migration.md`（下称 12）。这里是 12 §9.1 S0 准出要 owner 审的四份东西，给 S1 施工 agent 直接照着写。规约没定、要 owner 拍板的点集中在文末。

| # | 东西 | 文件 |
|---|---|---|
| 1 | `ut.db` DDL | `schema.sql`（真源）、`schema.md`（每张表为什么存在） |
| 2 | `/api/v1`、`/node/v1` 首版类型 | `crates/ut-protocol/src/api/`、`src/node/`；快照 `crates/ut-protocol/snapshot.json` |
| 3 | 配置文件 schema + 虚构样例 | `roles.schema.json` + `roles.example.yaml`；`ut-project.schema.json` + `ut-project.example.yaml` |
| 4 | 席位状态机 | `seat-state-machine.md` |

## 怎么验证

```
cargo test -p ut-protocol          # 快照只加不减、样例能解析、帧能往返
sqlite3 :memory: '.read docs/tech/v030/schema.sql'
```

- 快照检查（`src/api/snapshot.rs`）：删类型、删字段、删枚举值、改类型或 format、新加必填、收紧额外字段，测试都失败并列出位置。只有加法也失败，提示用 `UT_SNAPSHOT=update cargo test -p ut-protocol` 把加法写进基线，让变化进 diff 被人看到。CI 不设这个变量，所以基线不会被悄悄重建。
- 两份 `*.schema.json` 由 Rust 类型生成（`config_schema::<T>()`），测试比对磁盘上的文件，规则同上；样例 YAML 用 `serde_yaml_ng`（dev 依赖）反序列化成同一组类型。

## 协议要点（`ut-protocol`）

- **帧**：Noise 通道里跑带标签的 JSON 帧，不再套 HTTP 路由。客户端 → 主 `ClientFrame`：`hello`、`auth`、`pair`、`query`、`write`、`subscribe`、`expand`；主 → 客户端 `HubFrame`：`challenge`、`welcome`、`pair_result`、`reply`、`durable`、`delta`、`snapshot`、`beat`、`reset`。节点同理（`NodeFrame` / `HubToNode`）。理由：一个枚举让快照覆盖全部操作，主那边 `match` 是穷尽的。
- **幂等写**：`ClientFrame::Write` 的 `client_op_id` 是必填字段，没有它反序列化就失败。主存 `client_ops(device, client_op_id, request_hash, result)`：重试拿同一个回执（同 `seq`），同键换内容回 `client_op_reused`。回执带 `seq`，客户端追到它再去掉乐观层。
- **事件**：`Durable { seq, ts, change: upsert{data: EntityView} | delete{entity, id} }`，内容是发送时现取的视图；`Delta` / `Snapshot` 只发给展开了那一项的连接；`Beat` 20 秒一次带最新 `seq`。
- **等你 N**：主算 `WaitingView` 并推流（不是客户端各自聚合），这样桌面、安卓、飞书、托盘看到的是同一个 N（见 Q7）。
- **节点**：ACP 原始消息留在节点里，翻成 `AgentEvent` 再上来；不把官方 SDK 的类型放进快照（两周 5 个版本，放进来等于上游替我们决定什么算「减」）。每条上行带 `Fence { lane, run, attempt, epoch? }`，主只认当前值（S2）。
- **MCP 桥**：`McpCall` 每次带桥令牌（`SecretToken`，`Debug` 打码），主无状态校验哈希、到期和绑定。令牌经 `StartSession.bridge` 下发，节点只经桥自己的管道交给桥进程。
- **读的一方要容忍新变体**：只加不减意味着老客户端会收到不认识的枚举值。`ut-client` 和 `ut-node` 解帧时遇到未知标签记日志、跳过这一帧或显示「未知」，不崩。
- **握手帧放在哪**：`ChannelHello`、`AuthChallenge`、`AuthProof`、`PairRequest` 暂放 `api::types`（客户端和节点共用）。如果 `noise.rs` / `frame.rs` 那边把设备签名挑战做进帧层，这几个类型挪过去，快照里改成引用（类型名不变就不算减）。

## 角色默认

文件没写的角色用这些；原生工具和权限模式按角色写死在代码里，不在 `roles.yaml` 里（那份文件 agent 也能代写，放进去等于 agent 能给自己放宽）。

| 角色 | 默认 agent | 在哪跑 | 权限 |
|---|---|---|---|
| `main` | `agy` | `seat` | 最宽（`SessionMode::Widest`） |
| `fallback` | `claude-agent-acp` | `seat` | 最宽 |
| `review` | `other_than_producer: [agy, claude-agent-acp]` | `seat` | 只读 |
| `patrol`※ | `agy` | `seat` | 只读（读项目目录；状态页和草稿经 MCP 写回主） |
| `triage`、`draft`、`commit_check`、`title` | `pi` + magpie 上的便宜模型※（§2.3 比测后改） | `any` | 一次性调用，原生工具关 |
| `lens_read`、`dream` | 同上 | 固定 `hub`，写别的拒绝加载 | 一次性调用，原生工具关 |

## `ut-project.yaml` 要点

- 群和人只写显示名，主解析成内部 ID 存 `project_bindings`；重名时出卡让我选一次。理由：这份文件常在公开仓库里，ID 是实例数据。
- 外发渠道按 `as` 区分：`as: owner` 没有 `confirm` 字段（写了就解析失败），底线 1 不能在文件里关掉；`as: bot` 的 `confirm` 默认 `true`，写 `false` 才直接发 ※。
- `patrol` 的 `every` / `cron` 二选一，主加载时检查；一键动作 `run` 是 `{ command }` 或 `{ prompt, role? }`。
- 发件箱：所有外发先进 `outbox`（`queued_unsent`）。要人确认的（以我名义的全部、机器人名义且 `confirm: true` 的）都开一张 `approvals(kind = send)`：一条路径、一份审计。批准锁住 `content_hash`；发送器在同事务校验 `approved_hash = content_hash` 才发，改稿让旧批准失效。

---

## 待 owner 拍板（附推荐）

| # | 问题 | 推荐 | 为什么 |
|---|---|---|---|
| Q1 | 巡检用哪个角色？12 §2.1 的角色表里没有。 | 新增 `patrol` 角色，默认 agy、跟席位、只读模式 | 巡检要读项目目录（在 Mac 上）并写一页带出处的状态，轻活那种「关原生工具、只喂数据」做不了；单列角色以后能单独换便宜的 |
| Q2 | agy 登录失效 / 封号算不算兜底触发（E4）？12 §4.2 只写了没容量和额度。 | 算：立刻交 `fallback`，同时出卡说清是哪家；恢复照样只认探针 | 不交的话主对话会一直卡着等我回电脑 |
| Q3 | 切回防抖只有「连续在线 120 秒」够不够？ | 加一条：30 分钟内因掉线丢席位满 3 次，所需稳定时长翻倍（封顶 30 分钟），稳定 2 小时复位 | Mac 合盖 / 网络抖时 120 秒会来回切，每次切都是一次交接和重开 session |
| Q4 | 「复核途中 agy 又没容量：不再触发兜底」的范围？ | 只指复核任务自己：它暂停、它的错误不算进兜底判据；主对话自己没容量 10 分钟仍照常兜底 | 按字面全局禁止兜底，复核期间主对话会整段卡死 |
| Q5 | 要不要「我手动把席位钉在某台 / 某个 agent」？ | S1 不做，需要时加 `Command::SeatPin`（只加不减，成本低） | 12 没提；自动规则先跑一段看够不够 |
| Q6 | 时限默认值：心跳 15 秒、节点租约 45 秒、主接管 60 秒、切回 120 秒、兜底 10 分钟、探针 5 分钟。 | 照这组 ※ | 租约必须小于接管（S3）；其余沿用 12 |
| Q7 | 「等你 N」谁算？12 §7 写在 `ut-client` 的职责里。 | 主算并推 `WaitingView`，`ut-client` 只排序、分组、显示；同时改 12 §7 那一格的措辞 | 飞书、托盘、安卓要同一个 N；「还没装上」要主才知道哪台设备装了哪个 commit |
| Q8 | 机器人名义要先确认的草稿，也开 `approvals(kind = send)` 吗？ | 是，和以我名义的走同一张表，卡上标明身份 | 一条批准路径、一份审计；飞书上照样能批（§6 验收 7） |
| Q9 | `/api/v1` 改成带标签的帧，不再按路径（触6.4 原写「路径和语义不变」）。 | 改；操作名沿用原路径的语义（`thread_send`、`approval_decide`…），同时改正 08 §触6.4 那句 | 通道里本来就不是 HTTP；枚举能进快照、能穷尽匹配 |
| Q10 | §6 验收 3（闲聊不立、粒度）的阈值，12 §6 说「在 S0 定」。 | 在 50 条金标上：闲聊误立率 ≤ 5%，粒度一致率 ≥ 85% | 不在这四份的范围里，但 S0 要定；先给一个能测的数 |
| Q11 | 巡检旧状态页留多久？ | 30 天※ | 只用来算「差异」和回看；状态本身随时能重新巡检 |
| Q12 | 标记首选节点用 `seat_rank`（我在设备页设，Mac 0、VPS 1），不按平台名硬编码。 | 照此 | 换机器、加第二台 Mac 只改设置 |
| Q13 | 邮件外发能不能 `as: bot`？ | 不能，加载时报错 | 没有机器人邮箱，邮件只能以我名义发，必过审批卡 |
