# 席位状态机（v0.30 S0 定稿）

席位 = 主 agent（角色 `main`，兜底时 `fallback`）现在跑在哪台节点、用哪个 agent。来源：12 §1「席位切换」、§4.1、§4.2、§7.3 `TaskLifecycle`；D7、D14、D19。表在 `schema.sql` 的 `seat`、`seat_handoffs`、`exec_segments`、`reviews`、`agent_health`；线上类型在 `ut_protocol::node`（`SeatGrant`、`Fence`、`StaleReport`）、`ut_protocol::api::views::SeatView`，谓词在 `ut_protocol::api::policy`。

## 1. 状态

席位是一行记录，两个维度正交：**持有方**（哪台节点）和 **slot**（`primary` = agy / `fallback` = Claude Code），外加一个阶段。

| 字段 | 取值 | 说明 |
|---|---|---|
| `phase` | `vacant` | 没有可用节点。输入照收、排队，不起 run |
| | `active` | 持有方正常干活 |
| | `draining` | 已决定切换，等持有方当前轮结束；这期间席位 lane 不起新 run，输入排队 |
| | `blocked` | 持有方在，但当前 slot 的 agent 不可用、也没有能接的另一个 slot：主对话可读不可写，界面标「等 Mac / 等 agy」 |
| `holder` | 节点 id / 空 | |
| `slot` | `primary` / `fallback` | 兜底期 = `fallback` |
| `epoch` | 单调整数 | 持有方或 slot 每变一次加一 |
| `target` | `{node, slot, reason}` | 只在 `draining` 时有 |
| `blocked_on` | `preferred_node` / `primary_agent` | 只在 `blocked` 时有；任一项满足就解除 |

**席位 lane**：`policy::is_seat_lane(kind, role)` = 主对话和我开的一般线程里、角色是 `main` / `fallback` 的 lane。只有它们的 session 带 `epoch`、跟着席位走。任务、复核、巡检、一键动作开跑时挑当时的节点，之后按自己的 `attempt` 走，席位换了不打断它们。
**首选节点**：在线且「可接」的节点里 `seat_rank` 最小的那台（Mac 配 0，VPS 配 1），同值按 `device_id` 升序（Q12）。不按平台名硬编码。
**可接（对某个 slot）**：在线、`seat_rank` 非空、该 slot 的 agent 探测 `ready` 且 `agent_health(这台, 这个 agent)` 不是 `unavailable`；不是首选节点的还要 `capabilities.headless`（D19）。

## 2. 谁写

- **只有主写**：席位行、交接、复核都由 `ut-hub` 的写线程 Actor 改。节点只上报事实（心跳、轮结束、错误、探针结果、`StaleReport`），客户端只读。
- 每次 `epoch` 加一，同一个事务里做完：改 `seat`；插 `seat_handoffs`（`to_epoch UNIQUE`）；把旧 epoch 的 run 标 `fenced`；吊销旧 epoch 的桥令牌；处理旧 session 上未答的看一眼 / 问我卡（立即切换 → `voided`，轮边界切换 → `forwarded`，见 §5）；每条席位 lane 开一段新的 `exec_segments`（记 `handoff_id`、`base_commit`、交接文本 blob、没推的改动、只在 Mac 的文件）；写 `change_log`（`seat`）。
- **兜底期记账（所有转移通用，S13）**：
  - 这次交接 `to_slot = fallback` 而 `from_slot` 不是（或从 `vacant` 直入）：`seat.fallback_handoff_id = 这次交接`，开始一个兜底期。
  - 这次交接 `to_slot = primary` 且 `seat.fallback_handoff_id` 非空：按兜底期里每条席位 lane 碰过的每个仓库建 `reviews(fallback_handoff_id, lane, repo)`，然后清空 `fallback_handoff_id`。T1、T2、T6、T15、T16、T17 都走这一条，不分别写。
- 事务提交后才给节点发 `SeatRevoke`（旧持有方）和 `SeatGrant`（新持有方），然后按 lane 发 `StartSession`（带交接文本和新签发的桥令牌）。

## 3. 触发事件

| 事件 | 来源 | 判定 |
|---|---|---|
| **E1 持有方丢失** | 主 | 持有方 60 秒※没心跳（`takeover_ms`） |
| **E2 节点上下线** | 主 | 通道建立 / 断开；断开时清空该节点的 `preferred_online_since` |
| **E3 首选节点稳定** | 主 | 比持有方优先的节点连续在线满 `return_stable_ms`（默认 120 秒※，按 §5 退避加长） |
| **E4 主 agent 不可用** | 会话监工 | 持有方上的 agy，走完 §4.1 自动退避后：没容量从 `primary_down_since` 起持续 10 分钟※；或额度用完；或登录失效、封号（立刻，不等 10 分钟，Q2） |
| **E5 主 agent 恢复** | 探针 | 兜底期和 `blocked` 期间每 5 分钟※起一个最小 agy 会话问一句（`NodeCmd::Probe`），通了才算；不按时间猜。封号后探针停，等我确认（Q2） |

探针只决定「可接」（§1：拿席位、选目标），不决定「守」：持有方的探针转成不通，不收席位，也不挡席位 lane 的 run；收席位只看 E1 和 E4（真实轮次）。节点对没通的 agent 自己按退避重测并上报 `Probes`（`node.md`「探针」）。
| **E6 轮边界** | 节点 | 持有方所有席位 lane 都没在跑（`TurnEnded` 或本来空闲）；停在看一眼 / 问我上的 lane 等满 `drain_wait_ms`（5 分钟※）也算没在跑 |
| **E7 目标掉线** | 主 | `draining` 的目标节点断开 |
| **E8 兜底 agent 不可用** | 会话监工 | `slot = fallback` 时持有方上的 Claude Code 按 E4 同样的判据不可用 |

复核任务（`review`）自己的错误**不进 E4**（Q4、S7）：复核暂停，主对话自己没容量 10 分钟仍照常兜底。

## 4. 转移表

`→` 后带「+1」的表示 `epoch` 加一并写一条交接，`reason` 写进 `seat_handoffs.reason`。每条 +1 转移都套 §2 的兜底期记账。

| # | 当前 | 事件 | 条件 | 动作 | 下一状态 |
|---|---|---|---|---|---|
| T1 | `vacant` | E2 有节点上线 | 有可接节点 | 选首选节点；agy 在它上面可接则 `primary`，否则 `fallback`（开始兜底期）。若是 `fallback→vacant→primary`，按兜底期记账建复核 | `active` +1 `vacant_filled` |
| T2 | `active` / `draining` / `blocked` | E1 | 另有对某个 slot 可接的节点 | 立刻换到最优的那台（不等轮边界：旧持有方已失联）；slot 尽量不变，新节点上当前 slot 不可接才换另一个；清掉 `target`、`blocked_on` | `active` +1 `holder_lost` |
| T3 | `active` / `draining` / `blocked` | E1 | 没有可接节点 | 仍加一，隔离旧持有方；`fallback_handoff_id` 保留（兜底期没结束） | `vacant` +1 `holder_lost` |
| T4 | `active`，持有方非首选 | E3 | 首选节点对当前 slot 可接 | `target = {首选, 当前 slot}`；持有方正空闲则直接走 T6 | `draining` |
| T5 | `active`，`slot = fallback` | E5 | 有对 `primary` 可接的节点 | `target = {首选可接节点, primary}`；与 T4 同时成立时合并成一个目标 | `draining` |
| T6 | `draining` | E6 | 目标仍可接 | 切到目标；拼反向交接（期间的 commit 范围与进度）；回到 `primary` 时按兜底期记账建复核 | `active` +1 `preferred_back` / `primary_back` |
| T7 | `draining` | E7 | — | 清掉 `target`，留在原持有方 | `active` |
| T8 | `active`，`slot = primary` | E4 | 持有方上 `fallback` 可接 | 同一台换 slot，立刻切（agy 这轮本来就没在干活） | `active` +1 `primary_down` |
| T9 | `active`，`slot = primary` | E4 | 持有方上 `fallback` 不可接，别的节点可接 | 换到对 `fallback` 可接的最优节点 | `active` +1 `primary_down` |
| T10 | `active`，`slot = primary` | E4 | 没有任何节点对 `fallback` 可接 | 不加 epoch（持有方、slot 都没变）；`blocked_on = [primary_agent]`，首选节点离线且它装了兜底时再加 `preferred_node`；开始跑 E5 探针 | `blocked` |
| T11 | 任意 | 主重启 | — | 不加 epoch；从库里恢复 `phase`、`blocked_on`、`primary_down_since`、`return_stable_ms`、`preferred_losses_json`；**清空 `preferred_online_since`**（连接全断了，重连后重新计时）；持有方 60 秒内没重连按 E1 | 不变 |
| T12 | `active`，`slot = primary` | E5 | — | 无操作（重复的恢复信号不再建复核） | 不变 |
| T13 | `draining`，`slot = primary` | E4 | — | 立刻按 T8 / T9 / T10 处理（E4 不等轮边界，S5），清掉 `target`；落地后持有方仍非首选且 E3 成立，按新 slot 重走 T4 | 同 T8 / T9 / T10 |
| T14 | `draining`，`target.slot = primary` | E4（目标上的 agy 在切过去前又不可用） | — | 撤销回到 `primary` 的目标：T4 仍成立则改成 `{首选, fallback}`，否则清掉 `target` | `draining` / `active` |
| T15 | `blocked` | E5 | — | `slot = primary`：解除，不加 epoch。`slot = fallback`（由 T16 进来）：立刻切到对 `primary` 可接的最优节点，按兜底期记账建复核 | `active` / `active` +1 `primary_back` |
| T16 | `active`，`slot = fallback` | E8 | — | 别的节点对 `fallback` 可接：换过去 +1 `holder_lost`；对 `primary` 可接：切回 +1 `primary_back`（建复核）；都没有：`blocked`，`blocked_on = [primary_agent]`（± `preferred_node`），不加 epoch | `active` +1 / `blocked` |
| T17 | `blocked` | E2 有节点上线 | 新节点能解围（`blocked_on` 含 `preferred_node` 时通常就是它） | `slot = primary`：它对 `fallback` 可接 → 换过去，进兜底期 +1 `primary_down`。`slot = fallback`：它对 `primary` 可接 → +1 `primary_back`（建复核）；否则对 `fallback` 可接 → +1 `holder_lost` | `active` +1 |

## 5. 切换细节

**Mac → VPS（T2）**
- VPS 用 headless 模式，从仓库远端拉 `lane_sessions` 记的分支开 worktree（D19）。
- 交接文本由代码按预算拼，不让模型总结：长期规则 + 目标与进度（§4.7）+ 分支与 commit 范围 + Mac 上没推的改动清单（来自上一次 `TurnEnded.head`，存在 `runs.head_json`，和之后到达的 `StaleReport`）+ 未完待办。
- 只在 Mac 本机、不在 git 里的文件写进新段的 `exec_segments.local_only_json`，界面标「等 Mac」。

**VPS → Mac（T4 → T6）**
- 只在轮边界切：VPS 这一轮做完再走，不打断。
- 反向交接带 VPS 期间的 commit 范围（`exec_segments` 里该段的 `base..head`）和进度。Mac 先 fetch 再续接原 session（`lane_sessions` 里 Mac 那一代的 `session_ref`），续接不上开新 session + 交接文本。

**`draining` 遇到等待点不冻结席位**
- 看一眼 / 问我本身不设超时（§办3.3），但 `draining` 不能因此一直等：停在等待点上的 lane 等满 `drain_wait_ms`（5 分钟※）就当作没在跑（E6）。
- 这样切走时，那张卡不作废，标 `forwarded`：我之后照样能答，答案作为一条新输入进新持有方的 session（「上一段问的 X，我答 Y」），由新 session 决定是否重做；不回旧 session。
- 立即切换（E1、E4、E8）时旧 session 上的卡照旧 `voided`（S10）：旧进程已失联或不可用，答了也没人接。

**切回防抖（Q3）**
- `preferred_online_since` 在首选节点每次断开时清空，主重启时也清空；连续在线满 `return_stable_ms` 才触发 E3。
- 退避※：首选节点 30 分钟内因 E1 丢席位满 3 次（时刻记在 `seat.preferred_losses_json`），`return_stable_ms` 翻倍（240、480 秒…封顶 15 分钟）；连续稳定 2 小时后复位到 120 秒。退避状态在库里，主重启不丢。

**兜底与回来复核（T8 / T9 → T5 → T6）**
- 进入兜底：§2 记 `fallback_handoff_id`；每条席位 lane 开新段（`slot = fallback`，`base_commit` = 交接点）。
- 恢复只认探针（E5）。探针跑在装了 agy、在线、`seat_rank` 最小的节点上。回到 `primary` 时每条席位 lane 在每个仓库的 `head` = 当前分支 HEAD，按 `(fallback_handoff_id, lane, repo)` 建复核（唯一约束防重复），开 `review` 任务：agy 用正常模式复核 `base..head`（D23，提示词要求不改动），节点在复核前后比对 HEAD 和工作区（含未跟踪文件），有改动就在 `review` 卡上写明「复核期间改了这些文件」，不判失败、不自动回滚，结论照常出一张 `review` 卡（没问题 / 有问题及位置）。
- 兜底期间已推送或合并的改动只出结论，不自动回滚。
- 复核途中 agy 又不可用：复核 `paused`，等探针通了再继续；复核自己的失败不触发兜底（S7）。
- **登录失效 / 封号（Q2）**：都立刻按 E4 切 `fallback` 并出卡写清是哪家。登录失效只标 `agent_health(这台, agy)`，别的节点上的 agy 不受影响，探针在这台跑（我重新登录后通）。封号是账号级：该 agent 的每一行都标 `unavailable`、`probe_paused = 1`，探针停，等我在卡上确认后再探。

**没有可用兜底（T10、T16）**
- 席位进 `blocked`：主对话可读不可写，发往席位 lane 的 `ThreadSend` 回 `unavailable`（已排队的输入不丢）；界面按 `blocked_on` 标「等 agy」或「等 Mac」。
- 解除：探针通（T15）、装了兜底的节点上线（T17）、持有方丢失走 T2 / T3。

**断连节点不再写**
- 节点侧租约：`lease_ms` = 45 秒※（`NodeWelcome.lease_ms`，必须小于主的 60 秒）。超过租约没收到 `HeartbeatAck`：
  1. 对每个席位 session 发 ACP `session/cancel`，`TurnEnded.stop_reason = fenced`；
  2. 之后到来的 `request_permission` 一律拒，不再发起新的一轮；
  3. 事件先存在本地。
- 重连后发 `Hello { epoch_seen }`：
  - epoch 没变（断得短，主还没换人）：照旧上报缓存的事件；主把被 `fenced` 停下的那轮当成「上游中断」，按 §4.1 自动续一句「继续」。
  - epoch 变了：只发 `StaleReport`（已完成的轮摘要、没推的改动、只在本机的文件），主把它附进 `seat_handoffs.stale_json` 当参考，不改任何 lane 状态；节点关掉旧席位 session，`session_ref` 留着，切回时还能续接。

## 6. 不变量（对应 `TaskLifecycle`）

S1–S6、S13 必须写成 `ut-hub` 的状态机测试（`proptest` 随机交错事件序列）；S3 写成 `ut-node` 的测试；全部用 S0 的假 ACP agent 跑端到端。

| # | 不变量 | 怎么守 |
|---|---|---|
| **S1** | `epoch` 只增不减，每次持有方或 slot 变化恰好加一，且恰好一条交接记录 | 只有写线程改 `seat`；`seat_handoffs.to_epoch UNIQUE`；同事务 |
| **S2** | 主只接受 `fence.epoch == seat.epoch` 且 `fence.attempt == lane 当前 attempt` 的席位 lane 写入；旧的一律丢弃（记日志），不改 lanes / runs / run_items / outbox / approvals / progress | 写线程入口统一比较 `Fence`；`runs.last_event_seq` 去重 |
| **S3** | 节点租约 < 主接管时限（45 < 60 秒）；节点没有新鲜的 `HeartbeatAck` 不发起新的一轮 | `ut-node` 租约计时器。正确性不靠它（S2 才是最终防线），它只是让旧持有方先停手，少做白工、少重复推 git |
| **S4** | 任一时刻一条 lane 最多一个 run；epoch 变更时旧 run 同事务标 `fenced` | `runs_one_active` 部分唯一索引 |
| **S5** | 因 E3 / E5 的切换只发生在轮边界（例外：`blocked` 时持有方本来没在干活，T15 立即切）；因 E1 / E4 / E8 的切换立即发生 | 只有 T6 处理 E3 / E5 的落地，且要求 E6 |
| **S6** | 每个兜底期、每条席位 lane、每个仓库恰好一次复核；重复的恢复信号不再建 | `reviews UNIQUE(handoff_id, lane, repo)`，与回到 `primary` 的交接同事务；T12 无操作 |
| **S7** | 复核不触发兜底；agy 在复核途中不可用时复核暂停 | 会话监工按 lane 角色过滤：`review` 任务的错误不进 E4 |
| **S8** | 兜底 → 主要靠探针成功；主 → 兜底要持续 10 分钟没容量、额度用完或登录失效 / 封号。两边判据不同，天然防来回倒 | `agent_health`、`primary_down_since` 扛过重启 |
| **S9** | 旧 epoch 交回的结果只附在交接记录上；旧 epoch 不能再进发件箱、提审批、写进度 | epoch 变更同事务吊销该 epoch 的 `bridge_tokens`，MCP 调用当场被拒 |
| **S10** | 立即切换时，旧 session 上未答的看一眼 / 问我卡作废，我再答回「已作废」；轮边界切换时等满 `drain_wait_ms` 的卡改为 `forwarded`，答案进新 session | 同事务按切换类型改 `approvals.status = voided` 或 `forwarded = 1` |
| **S11** | 界面始终知道席位在哪台、是不是兜底期、是不是 `blocked` 在等什么 | `seat` 触发器与变更同事务写 `change_log` |
| **S12** | `vacant` 和 `draining` 时输入不丢，只排队；`blocked` 时不收新输入，已排队的不丢 | 调度器不为席位 lane 起 run，`inputs` 保持 `received` |
| **S13** | 进入 `slot = fallback` 的每次交接（含 T1 直入）都设 `fallback_handoff_id`；回到 `primary` 的每次交接（T1、T2、T6、T15、T16、T17）都按它建复核并清空 | §2 兜底期记账是写线程里唯一的一段代码，转移不各写一份 |

## 7. 测试要点

- 交错：E1 与 E6 同时到；E3 期间首选节点抖动；E4 发生在 `draining` 中（T13、T14）；E5 与 E3 同时成立（只产生一次交接）；主重启夹在 `draining` 中；`fallback → vacant → primary`（T3 → T1 要建复核）；`vacant` 直入 `fallback` 再回 `primary`（T1 → T5 → T6 要建复核）；没有兜底时 E4（T10）再 E5（T15）；`draining` 中席位 lane 停在问我卡上（等满 `drain_wait_ms` 后切走，卡 `forwarded`）。
- 断开 Mac 测一次真实切换和切回（S1 准出，12 §9.1）。
- 回放：随机序列跑完后检查 S1、S2、S4、S6、S13 —— `seat_handoffs` 的 `to_epoch` 连续，每个兜底期的 `reviews` 每 (lane, 仓库) 一条，没有一个 `fenced` 之后的写入落进业务表。
