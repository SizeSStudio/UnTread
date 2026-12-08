# 席位状态机（v0.30 S0 定稿）

席位 = 主 agent（角色 `main`，兜底时 `fallback`）现在跑在哪台节点、用哪个 agent。来源：12 §1「席位切换」、§4.1、§4.2、§7.3 `TaskLifecycle`；D7、D14、D19。表在 `schema.sql` 的 `seat`、`seat_handoffs`、`lane_handoffs`、`reviews`、`agent_health`；线上类型在 `ut_protocol::node`（`SeatGrant`、`Fence`、`StaleReport`）和 `ut_protocol::api::views::SeatView`。

## 1. 状态

席位是一行记录，两个维度正交：**持有方**（哪台节点）和 **slot**（`primary` = agy / `fallback` = Claude Code），外加一个阶段。

| 字段 | 取值 | 说明 |
|---|---|---|
| `phase` | `vacant` | 没有可用节点。输入照收、排队，不起 run |
| | `active` | 持有方正常干活 |
| | `draining` | 已决定切换，等持有方当前轮结束；这期间席位 lane 不起新 run，输入排队 |
| `holder` | 节点 id / 空 | |
| `slot` | `primary` / `fallback` | 兜底期 = `fallback` |
| `epoch` | 单调整数 | 持有方或 slot 每变一次加一 |
| `target` | `{node, slot, reason}` | 只在 `draining` 时有 |

**首选节点**：在线且「可接」的节点里 `seat_rank` 最小的那台（Mac 配 0，VPS 配 1）。不按平台名硬编码，换机器只改设置。
**可接**：在线、`seat_rank` 非空、目标 slot 的 agent 探测 `ready`；不是首选节点的还要 `capabilities.headless`（D19）。

## 2. 谁写

- **只有主写**：席位行、交接、复核都由 `ut-hub` 的写线程 Actor 改。节点只上报事实（心跳、轮结束、错误、探针结果、`StaleReport`），客户端只读。
- 每次 `epoch` 加一，同一个事务里做完：改 `seat`；插 `seat_handoffs`（`to_epoch UNIQUE`）；把旧 epoch 的 run 标 `fenced`；吊销旧 epoch 的桥令牌；作废旧 session 上未答的看一眼 / 问我卡（`voided`）；写 `change_log`（`seat`）。
- 事务提交后才给节点发 `SeatRevoke`（旧持有方）和 `SeatGrant`（新持有方），然后按 lane 发 `StartSession`（带交接文本）。

## 3. 触发事件

| 事件 | 来源 | 判定 |
|---|---|---|
| **E1 持有方丢失** | 主 | 持有方 60 秒※没心跳（`takeover_ms`） |
| **E2 节点上下线** | 主 | 通道建立 / 断开；断开时清空该节点的 `preferred_online_since` |
| **E3 首选节点稳定** | 主 | 比持有方优先的节点连续在线 120 秒※（`preferred_online_since`）；按防抖规则加长（§5） |
| **E4 主 agent 不可用** | 会话监工 | 走完 §4.1 自动退避后：没容量从 `primary_down_since` 起持续 10 分钟※，或额度用完；登录失效、封号见 README 待拍板 Q2 |
| **E5 主 agent 恢复** | 探针 | 兜底期每 5 分钟※起一个最小 agy 会话问一句（`NodeCmd::Probe`），通了才算；不按时间猜 |
| **E6 轮边界** | 节点 | 持有方所有席位 lane 都没在跑（`TurnEnded` 或本来空闲） |
| **E7 目标掉线** | 主 | `draining` 的目标节点断开 |

复核任务（`review`）自己的错误**不进 E4**（§6 S7）。

## 4. 转移表

`→` 后带「+1」的表示 `epoch` 加一并写一条交接，`reason` 写进 `seat_handoffs.reason`。

| # | 当前 | 事件 | 条件 | 动作 | 下一状态 |
|---|---|---|---|---|---|
| T1 | `vacant` | E2 有节点上线 | 有可接节点 | 选首选节点；slot = agy 健康则 `primary`，否则 `fallback` | `active` +1 `vacant_filled` |
| T2 | `active` / `draining` | E1 | 另有可接节点 | 立刻换到最优的那台（不等轮边界：旧持有方已失联）；清掉 `target` | `active` +1 `holder_lost` |
| T3 | `active` / `draining` | E1 | 没有可接节点 | 仍加一，隔离旧持有方 | `vacant` +1 `holder_lost` |
| T4 | `active`，持有方非首选 | E3 | — | `target = {首选, 当前 slot}`；持有方正空闲则直接走 T6 | `draining` |
| T5 | `active`，`slot = fallback` | E5 | — | `target = {首选可接节点, primary}`；与 T4 同时成立时合并成一个目标 | `draining` |
| T6 | `draining` | E6 | 目标仍可接 | 切到目标；拼反向交接（期间的 commit 范围与进度）；若 slot 从 `fallback` 回到 `primary`，同事务按兜底期涉及的每个仓库建 `reviews` | `active` +1 `preferred_back` / `primary_back` |
| T7 | `draining` | E7 | — | 清掉 `target`，留在原持有方 | `active` |
| T8 | `active`，`slot = primary` | E4 | 持有方装了 `fallback` 的 agent 且可接 | 同一台换 slot，立刻切（agy 这轮本来就没在干活）；记 `fallback_handoff_id`，每条 lane 记 `base` | `active` +1 `primary_down` |
| T9 | `active`，`slot = primary` | E4 | 持有方没有可用的 `fallback` | 换到有它的最优节点 | `active` +1 `primary_down` |
| T10 | `active`，`slot = fallback` | E1 | — | 同 T2 / T3，slot 保持 `fallback`，`fallback_handoff_id` 不变（同一个兜底期） | 同 T2 / T3 |
| T11 | 任意 | 主重启 | — | 不加 epoch；从库里恢复 `phase`、两个防抖起点；持有方 60 秒内没重连按 E1 | 不变 |
| T12 | `active`，`slot = primary` | E5 | — | 无操作（探针只在兜底期跑；重复的恢复信号不再建复核） | 不变 |

## 5. 切换细节

**Mac → VPS（T2）**
- VPS 用 headless 模式，从仓库远端拉 `lane_sessions` 记的分支开 worktree（D19）。
- 交接文本由代码按预算拼，不让模型总结：长期规则 + 目标与进度（§4.7）+ 分支与 commit 范围 + Mac 上没推的改动清单（来自上一次 `TurnEnded.head` 和之后到达的 `StaleReport`）+ 未完待办。
- 只在 Mac 本机、不在 git 里的文件写进 `lane_handoffs.local_only_json`，界面标「等 Mac」。

**VPS → Mac（T4 → T6）**
- 只在轮边界切：VPS 这一轮做完再走，不打断。
- 反向交接带 VPS 期间的 commit 范围（`exec_segments` 里该段的 `base..head`）和进度。Mac 先 fetch 再续接原 session（`lane_sessions` 里 Mac 那一代的 `session_ref`），续接不上开新 session + 交接文本。

**切回防抖**
- `preferred_online_since` 在首选节点每次断开时清空，连续在线满 120 秒※才触发 E3。
- 加长规则※（README Q3）：首选节点 30 分钟内因 E1 丢席位满 3 次，所需稳定时长翻倍（240、480 秒…封顶 30 分钟），稳定满 2 小时后复位。

**兜底与回来复核（T8 / T9 → T5 → T6）**
- 进入兜底：每条席位 lane 在 `lane_handoffs.base_commit` 记交接点；`exec_segments` 开新段，`slot = fallback`。
- 恢复只认探针（E5）。回到 `primary` 时每个仓库的 `head` = 当前分支 HEAD，按 `(fallback_handoff_id, repo)` 建复核（唯一约束防重复），开 `review` 任务：agy 只读复核 `base..head`，结论出一张 `review` 卡（没问题 / 有问题及位置）。
- 兜底期间已推送或合并的改动只出结论，不自动回滚。
- 复核途中 agy 又不可用：复核 `paused`，等探针通了再继续；复核自己的失败不触发兜底（S7）。

**断连节点不再写**
- 节点侧租约：`lease_ms` = 45 秒※（`NodeWelcome.lease_ms`，必须小于主的 60 秒）。超过租约没收到 `HeartbeatAck`：
  1. 对每个席位 session 发 ACP `session/cancel`，`TurnEnded.stop_reason = fenced`；
  2. 之后到来的 `request_permission` 一律拒，不再发起新的一轮；
  3. 事件先存在本地。
- 重连后发 `Hello { epoch_seen }`：
  - epoch 没变（断得短，主还没换人）：照旧上报缓存的事件；主把被 `fenced` 停下的那轮当成「上游中断」，按 §4.1 自动续一句「继续」。
  - epoch 变了：只发 `StaleReport`（已完成的轮摘要、没推的改动、只在本机的文件），主把它附进 `seat_handoffs.stale_json` 当参考，不改任何 lane 状态；节点关掉旧席位 session，`session_ref` 留着，切回时还能续接。

## 6. 不变量（对应 `TaskLifecycle`）

S1–S6 必须写成 `ut-hub` 的状态机测试（`proptest` 随机交错事件序列）；S3 写成 `ut-node` 的测试；全部用 S0 的假 ACP agent 跑端到端。

| # | 不变量 | 怎么守 |
|---|---|---|
| **S1** | `epoch` 只增不减，每次持有方或 slot 变化恰好加一，且恰好一条交接记录 | 只有写线程改 `seat`；`seat_handoffs.to_epoch UNIQUE`；同事务 |
| **S2** | 主只接受 `fence.epoch == seat.epoch` 且 `fence.attempt == lane 当前 attempt` 的席位 lane 写入；旧的一律丢弃（记日志），不改 lanes / runs / run_items / outbox / approvals / progress | 写线程入口统一比较 `Fence`；`runs.last_event_seq` 去重 |
| **S3** | 节点租约 < 主接管时限（45 < 60 秒）；节点没有新鲜的 `HeartbeatAck` 不发起新的一轮 | `ut-node` 租约计时器。正确性不靠它（S2 才是最终防线），它只是让旧持有方先停手，少做白工、少重复推 git |
| **S4** | 任一时刻一条 lane 最多一个 run；epoch 变更时旧 run 同事务标 `fenced` | `runs_one_active` 部分唯一索引 |
| **S5** | 因 E3 / E5 的切换只发生在轮边界；因 E1 / E4 的切换立即发生 | 只有 T6 处理 E3 / E5 的落地，且要求 E6 |
| **S6** | 每个兜底期、每个仓库恰好一次复核；重复的恢复信号不再建 | `reviews UNIQUE(handoff_id, repo)`，与 `primary_back` 交接同事务；T12 无操作 |
| **S7** | 复核不触发兜底；agy 在复核途中不可用时复核暂停 | 会话监工按 lane 角色过滤：`review` 任务的错误不进 E4 |
| **S8** | 兜底 → 主要靠探针成功；主 → 兜底要持续 10 分钟没容量或额度用完。两边判据不同，天然防来回倒 | `agent_health`、`primary_down_since` 扛过重启 |
| **S9** | 旧 epoch 交回的结果只附在交接记录上；旧 epoch 不能再进发件箱、提审批、写进度 | epoch 变更同事务吊销该 epoch 的 `bridge_tokens`，MCP 调用当场被拒 |
| **S10** | 旧 session 上未答的看一眼 / 问我卡在 epoch 变更时作废，我再答回「已作废」 | 同事务把 `approvals.attempt` 等于旧 attempt 的 pending 卡标 `voided` |
| **S11** | 界面始终知道席位在哪台、是不是兜底期 | `seat` 触发器与变更同事务写 `change_log` |
| **S12** | `vacant` 和 `draining` 时输入不丢，只排队 | 调度器不为席位 lane 起 run，`inputs` 保持 `received` |

## 7. 测试要点

- 交错：E1 与 E6 同时到；E3 期间首选节点抖动；E4 发生在 `draining` 中；E5 与 E3 同时成立（只产生一次交接）；主重启夹在 `draining` 中。
- 断开 Mac 测一次真实切换和切回（S1 准出，12 §9.1）。
- 回放：随机序列跑完后检查 S1、S2、S4、S6 —— `seat_handoffs` 的 `to_epoch` 连续，每个兜底期的 `reviews` 每仓库一条，没有一个 `fenced` 之后的写入落进业务表。
