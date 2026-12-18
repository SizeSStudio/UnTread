# ut.db 表结构说明（v0.30 首版）

DDL 在同目录 `schema.sql`，以它为准；这里写每张表为什么存在、怎么写、留多久。冻结的 TS 表（`hub/src/db/v*.sql`、`docs/tech/04-schema.md`）只当需求参考，不兼容（D12，空库起步）。

## 约定

- **引擎**：`rusqlite`（`bundled`，含 FTS5 trigram，需 SQLite ≥ 3.42 的 `unixepoch('subsec')`）。1 个写线程 Actor（显式 `BEGIN IMMEDIATE`）+ N 个只读连接（`query_only = ON`）（G2）。`seq` 的顺序就是提交顺序。
- **版本**：`PRAGMA user_version` 从 1 起，之后只加表、加列、加索引，每次加一。不写 down 迁移。追加的迁移写在 `schema.sql` 末尾，每段以 `-- @migration <n>` 开头，开库时按标记切段、只跑还没跑过的段。
  - 编号 = 位置 + 1（标记之前是 v1），段内必须恰好一句 `PRAGMA user_version = <n>`；同号、跳号、标记写错（`--@migration`、`<n>` 不是数字、带前导 0、缩进）开库直接报错，不猜。
  - 已落地的段冻结：测试里写死每段 sha256（去掉末尾空白），改旧段即红；要改表结构只能在末尾追加新段，并把它的哈希加进测试。
  - 每段一个 `IMMEDIATE` 事务，`user_version` 在事务里读：两个进程同时开库，后到的等写锁，再看到前一个提交的版本，不会重跑同一段。
  - v2（#361）：`inputs_received` 部分索引；`timers.failures`、`timers.retry_at`。
  - v3（hub-core ⑤）：`reviews.changed_json`（D23：复核期间节点前后比对出的改动，只列出、不判失败、不回滚）；`runs.native_tools_open`（D22：agent 关不掉原生工具，带着工具跑并在角色、run 视图标出；run 上按 agent 标、不分角色，含 `main` 会话，D25、12-10 真机 F2；角色表只标轻活），触发器 `cl_runs_tools` 让它进事件流。
  - v17：`lanes.relationship=delegate` 的 `parent_lane`、`parent_run` 是创建来源；有父任务才写 `tasks.parent_task`。首条 `mcp_delegate` 输入用父 lane + 请求号去重（无请求号则按 run + 调用号）。`delegate_states` 视图按审批、活跃轮、非被动输入和最近轮结果投影；原触发器只刷新直属父视图，不改父时间线或活动时间，任务行仍保持创建时的 `queued`。
  - v18：在同一事务内把 `delegate_states` 的结果写入既有 `tasks.status`，供 TaskView、过滤、Bootstrap、事件回放和幂等重试共用。停止和中断都映射为 `needs_you`，直接子项摘要区分二者。显式取消不可恢复，丢弃未消费输入，迟到结果不能覆盖。
- **类型**：全部普通表 `STRICT`，写错类型当场报错。时间是毫秒整数；布尔 0/1；JSON 列以 `_json` 结尾。
- **枚举**：写在列注释里，不写 `CHECK`。理由：改 `CHECK` 要重建表，而协议只加不减，枚举会长。枚举值和 `ut-protocol` 里的 Rust 枚举同名（snake_case）。例外是守底线的 `CHECK`（`outbox` 的「要确认的必须经审批且哈希一致」、`client_ops` 的「明文邀请不落库」）：这两条只会更严、不会因加枚举值而要改。
- **外键**：不声明。关系由代码维护；按 id 清理时不想级联。
- **id**：会出现在线上、文本里的用带前缀的 TEXT（`ob_…`、`ap_…`、`pj_…`、`r_…`、`t<n>`），由代码生成；只在库里用、量大的用 `INTEGER AUTOINCREMENT`（`inputs`、`run_items`、`messages`），线上转成字符串。客户端和节点一律当不透明字符串。
- **内部 ID 不外露**：飞书 `oc_`、`ou_`、`om_` 只出现在以 `_ref` 结尾的列里，给人看的文字一律先经 `names` 解析（§6 验收 2）。
- **大载荷**：文件放 `$UT_HOME/blobs/<sha256>`，表里存 `blob:<sha256>`，只放在 `*_ref` 列（GC 只扫这些列）。`run_items.text`、`approvals.detail` 超过 16 KB 全文进 blob，表里留前 2 KB。
- **只存查不回来的**：能从 git、渠道、节点现查的不存；例外是**缓存**（`names`、`memory_*`、`projects.config_json`），都标了「可重建」和为什么缓存。
- **密钥**：库里一个密钥值都没有。桥令牌、配对码只存 sha256；配对邀请的明文链接只在那一次回执里出现，`client_ops` 只存 `invite_already_issued`；飞书卡片回调 token（30 分钟有效）只放内存，主重启就重发一张卡。

## 表

「数据」列：**持久** = 我的数据或查不回来的决定，不删；**重读** = 切换时从渠道重拉；**可重建** = 缓存；**日志** = 有保留期。

| 区 | 表 | 为什么存在 | 数据 | 事件流 |
|---|---|---|---|---|
| 基础 | `kv` | 主自己的小状态（任务序号、init 做没做过），不值得单开表 | 持久 | — |
| | `change_log` | 事件流的 `seq` 来源，和业务写入同事务，回滚就没有事件 | 日志 7 天 | — |
| | `client_ops` | 写操作幂等；`request_hash` 区分「重试」和「同键换内容」（后者回 `client_op_reused`）；明文回执不存（`PairInvite` 重试回「已签发，请重新生成」，CHECK 兜底） | 日志 30 天 | — |
| lane | `lanes` | 线程 = lane，一一对应，不另设 thread id；线程状态（跑着、排队、等你）由 runs/inputs/approvals 现算，不存 | 持久 | 触发器 `thread` |
| | `lane_sessions` | 每开一次 agent session 一行：`attempt` 单调、`session_ref` 续接用；旧 session 不删，切回还能用 | 持久 | — |
| | `inputs` | 收件箱：先落库再 ack；`(source, source_msg_id)` 去重；`not_before` 让定时事件等上游恢复；`kind = user` 只收 `origin = owner`（只有它能插话）；部分索引 `inputs_received` 让调度器每轮只扫 received，不随历史变慢（v2） | 持久 | 触发器 `input` |
| | `runs` | 每轮一行；**部分唯一索引 `runs_one_active` 在库里守住「一条 lane 同时一个 run」**；`side_effects > 0` 的重启后不自动重跑；`last_event_seq` 给节点事件去重；存 `TurnEnded` 的快照 ref 和 `head`（交接拼「没推的改动」、复核取 head 都要，节点离线时查不回来） | 持久 | 触发器 `run` |
| | `run_items` | 时间线里库里别处没有的：回复、工具调用、计划、通知；进表前打码；`(run_id, node_item)` 唯一，节点重发不重复 | 持久 | 触发器 `item` |
| 消息 | `messages` + `messages_fts` | 渠道消息原文，检索和分拣用；trigram FTS，外部内容表 + 同步触发器；`thread_ref` 只放话题 id，`parent_ref` / `root_ref` 是回复关系，`mention_refs` 是被 @ 的人，「@所有人」存保留值 `@_all`（迁移 4，分拣认「回过」和「@ 本人」用） | 重读 | — |
| | `source_cursors` | 每个群 / 源读到哪；断线恢复后从这里补拉（§6 验收 1、5） | 持久 | — |
| | `names` | 内部 ID → 显示名缓存；给我看的文字不出现 ID | 可重建 | — |
| | `events` | 事件账本：分拣出的「我会去追的事」，`(source, ref)` 去重；我在别处回过就 `done`——`reply`/`decide` 级的要模型看过我的回复才关（同批，或下一批的「已有事项」），「收到/稍后/明天看」这类延后不关；`reviewed_ref` 记模型判「还没了结」时看过的那条回复（迁移 4），同一条不重复问；迁移 11 增加 `due_at` / `silent_consent` / `thread_ref` / `meta_json` 承接强时效邮件（合同预评审等）的倒计时升级、`SENT` 自动 `reply -> watch` 与建项提议 | 持久 | `waiting`（含 `event:<id>`） |
| 项目 | `projects` | 项目工作区；存 `ut-project.yaml` 的解析结果和错误，因为文件在 Mac 节点上，VPS 上的主读不到原文件 | 持久（config 可重建） | 显式 `project` |
| | `project_bindings` | 文件里只写显示名，这里记解析成的内部 ID；重名时我选过一次的结果查不回来 | 持久 | — |
| | `patrols` | 每次巡检一行；最近一条 `ok` 的 `page_md` 就是状态页，旧页用来算「差异」；`sources_read_json` 记这次读了哪些源 | 日志 30 天，每个项目至少留最新 1 条 `ok`（Q11） | 显式 `project` |
| | `project_events` | Direction A v8 项目时间线。记录用户笔记、归项后的事件及可关联的线程/外发，`project_id` 为空表示未归项 | 持久 | 通过 `project` emit 刷新 |
| | `briefings` | Hub 根据审批、待安装交付、需你处理的任务和项目数量生成结构化早报，最新一条供 `TodayBriefing` 读取 | 持久 | 查询读取 |
| 外发 | `outbox` | 所有外发先成草稿（§3.3、§5.1）。`content_hash` = `sha256(policy::outbox_preimage_v2(身份, 渠道, 目标, 目标显示名, meta, 正文))`（显示名由发件箱按目标自己查，不收调用方给的；迁移 3 起），`approved_hash` 锁住它；**CHECK：以我名义的必须要确认；要确认的进了批准及之后的状态必须有审批且两个哈希相等**；CHECK 在哈希或审批为 NULL 时拦不住，迁移 3 的触发器补上并加严：`outbox_status_*` 只许十个状态值；`outbox_lock_i` / `outbox_lock_u` 按白名单（除 `queued_unsent`/`rejected`/`expired`/`invalidated` 外都要锁），要求审批是本行的、`kind = send`、`approved`、版本与本行一致，且这一版上有生效的 approve 点击；`outbox_fixed_u` 让身份、渠道、目标、显示名、meta 落库后不变，`confirm_required` 只升不降；`outbox_body_u` 让正文和哈希只能经改稿变（清锁、回 `queued_unsent`、版本 +1）；渠道幂等键第 1 版用 `idem_key`，之后每版加 `:v<n>`（改稿再批不被渠道按旧键去重）；手动重试的状态由 `policy::outbox_retryable` 定，要确认的行只有当前版已获批才能重试；`retries` 记手动重试次数（进 lane 事件去重键）；`OutboxEdit` 原地升版（旧版进 `outbox_revisions`）；`approval_id UNIQUE` 一个审批最多发一次；`idem_key` 补发沿用；`attempts` 与 `auth_waits` 分开计 | 持久 | 触发器 `outbox` |
| | `outbox_revisions` | 每一版草稿谁改的、改成什么。新恢复的历史稿用 `by_kind=restore`，保留操作人引用，避免把旧稿当成本人亲改 | 持久 | — |
| | `approvals` | 等我答的卡（外发确认、看一眼、问我、计划、复核结论）；`attempt` 记发起时的 session，session 换了卡作废，`forwarded` 的除外（席位轮边界切走后答案进新 session）；绑定外发改稿时换新卡（新 approval id，旧卡 `superseded` 指向新卡，新卡不照抄 `expires_at`）：一个 approval id 只对应一版文本；`card_msg_ref` 是飞书上的卡，点击要来自这张卡才认；断线恢复后只更新有变化的卡 | 持久 | 触发器 `approval` |
| | `approval_actions` | 每次点击一行：`event_key` 去重（飞书同一次点击会来多个事件）；**部分唯一索引 `approval_actions_once` 保证一张卡只生效一次**（`ApprovalOutbox`）；非 owner 的点击也记下但不生效 | 持久 | — |
| 任务 | `tasks` | 任务 = lane + 节点 session；只存任务自己的（目标、状态、结果）；角色、agent、工作目录在 `lanes`，`attempt`、节点在 `lane_sessions`，不重复存 | 持久 | 触发器 `task` |
| | `exec_segments` | 「这段是谁干的」：每段执行的 agent、机器、slot、`base..head`；因交接开始的段同时是这条 lane 的交接点（交接文本 blob、没推的改动、只在 Mac 的文件）；复核和界面都靠它 | 持久 | 随 `task` / `thread` 显式 |
| 席位 | `seat` | 主 agent 席位，一行；epoch、阶段（含 `blocked` 及在等什么）、持有方、slot、切换目标、兜底期起点、`primary_down_since`、切回退避（`return_stable_ms`、`preferred_losses_json`）都要扛过主重启；`preferred_online_since` 重启时清空 | 持久 | 触发器 `seat` |
| | `seat_handoffs` | 每次 epoch 加一一行，与变更同事务（`to_epoch UNIQUE`）；旧持有方交回的结果只附在这里；每条 lane 的交接点在 `exec_segments` | 持久 | 显式 `seat` |
| | `reviews` | 兜底后的复核；**`UNIQUE(handoff_id, lane, repo)` 保证一个兜底期、一条 lane、一个仓库只复核一次**（`TaskLifecycle`） | 持久 | 触发器 `review` |
| | `agent_health` | 每台节点上每个 agent 的健康和恢复探针结果，主键 `(node_id, agent)`：登录失效只是一台的事，封号写进该 agent 的每一行并停探针；「没容量超过 10 分钟」要扛过主重启。错误指纹熔断计数（§4.1）只在内存，重启清零无妨 | 持久 | 随 `seat` 显式 |
| | `usage` | 用量，自动重试也计入；只告警不拦 | 日志 1 年 | — |
| 设备 | `devices` | 配对过的设备，只存公钥；节点的 `seat_rank`、`max_parallel` 是我设的；`probes_json` 让离线节点照旧显示上次报的 agent | 持久 | 显式 `device` / `node` |
| | `device_invites` | 配对码，只存哈希，10 分钟、一次；配上后的角色以这里为准（`PairRequest` 不带 role） | 日志 30 天 | — |
| | `device_audit` | 配对、改名、删除、新 IP 段的审计 | 持久 | — |
| | `version_reports` | 设备上报的版本（§4.4），含 CI 构建序号；最新一行就是现在装的 | 持久 | 显式 `device` |
| | `deliveries` | 一个修复等我的设备报出含它的版本才算交付，之前进「等你」标「还没装上」；「含」按 `build_seq >= min_build_seq` 判，VPS 不用 git | 持久 | 显式 `waiting` |
| 角色 | `roles_snapshots` | 每次加载 `roles.yaml` 一份；run 记用的哪份。实例配置不进仓库，历史只在这里 | 持久 | — |
| 进度 | `progress` | 目标、已完成、下一步、约束（§4.7）；每次更新加一版，旧版防 agent 改丢目标 | 持久 | 触发器 `progress` |
| 令牌 | `bridge_tokens` | 桥令牌只存 sha256；一个 run 一张（新 run 换发、插话沿用）；绑定 lane、run、来源、场所、`self_scope`（签发时按 `policy::self_scope` 算死）、epoch / attempt；run 结束或 epoch 变了一并吊销（§3.2）。预热的主 lane 会话（`NodeCmd::WarmSession`）另有一张：`run_id = warm:<attempt>`、来源 owner，只能列工具、不能调用，第一个 run 绑上时吊销（`bound`），预热失败吊销（`warm_failed`） | 日志 7 天 | — |
| 记忆 | `memory_docs` + `memory_fts` | `agent-home` git 的检索索引；`visibility` 决定谁搜得到；少于 3 字的中文查询回退 `LIKE`（G2） | 可重建 | — |
| | `rule_inbox` + `rule_sources` | v14，已完成的本人输入入队，次日按本地日期消化。出处只存输入 ID 和正文指纹，按输入去重 | 可重建 | — |
| | `rule_reviews` + `rule_candidates` | v14，按日记过滤数，每个指纹只出卡一次。保留两处出处、决定及写入后的规则哈希，收下和撤销与 `memory.head`、`client_ops` 同事务 | 持久 | 本人客户端查询 |
| | `self_access` | `self/` 每次访问一行：哪个 run、什么来源、整份 / 条目 / 被拒；只追加 | 持久 | — |
| 定时 | `timers` | 主是唯一调度器：定时任务、follow-up、巡检、恢复探针、重试、空闲释放都在这；定义在 `jobs.yaml` / `ut-project.yaml`，这里只存运行状态。一次性定时投递失败不结束：`failures` 计数、`retry_at` 退避重试，满 5 次 `gave_up` 并告警；周期的直接排下一期，连续失败满 5 次告警（v2） | 持久 | — |

## 不变量落在库里的

| 不变量 | 怎么守 |
|---|---|
| 一条 lane 同时一个 run（`DispatcherInbox`） | `runs_one_active`：`status IN ('starting','running')` 的部分唯一索引 |
| 输入不重复 | `inputs UNIQUE(source, source_msg_id)` |
| 一张卡只生效一次（`ApprovalOutbox`） | `approval_actions_once` 部分唯一索引 + `event_key UNIQUE` |
| 一个审批最多发一次 | `outbox.approval_id UNIQUE` |
| 发出的就是批准的那版 | 发送器在同事务里校验 `status = 'approved' AND approved_hash = content_hash`，不等就不发；CHECK 再兜一层 |
| 一次 epoch 变更一条交接 | `seat_handoffs.to_epoch UNIQUE` |
| 一个兜底期一条 lane 一个仓库只复核一次（`TaskLifecycle`） | `reviews UNIQUE(handoff_id, lane, repo)` |
| 以我名义的外发必经审批，发出的就是批准的那版 | `outbox` 的两条 CHECK + 迁移 3 的触发器（`outbox_lock_*` 要本行这一版已批的审批和生效的 approve；`outbox_fixed_u`、`outbox_body_u` 锁住目标、身份和正文） |
| 明文配对链接不落库 | `client_ops.result_json` 的 CHECK |
| 节点重发不重复 | `run_items UNIQUE(run_id, node_item)`；`runs.last_event_seq` |

## change_log 覆盖

- **触发器**（写入点分散或写得频）：`lanes`→`thread`、`inputs`→`input`、`runs`→`run`、`run_items`→`item`、`approvals`→`approval`、`outbox`→`outbox`、`tasks`→`task`、`seat`→`seat`、`reviews`→`review`、`progress`→`progress`。`UPDATE OF` 只列影响视图的列，`lanes.last_item_at` 这类高频列不触发（靠 `item` 事件）。
- **显式 emit**（只有一个模块写，同事务一句 `INSERT INTO change_log`）：`project`（`projects`、`patrols`）、`device` / `node`（`devices`、`version_reports`；节点在线状态只在内存，变了就 emit）、`waiting`（「等你」由多张表现算，重算后 emit 变了的条目）、`seat`（`seat_handoffs`、`agent_health`）。
- 不发：`messages`、`names`、`usage`、`memory_*`、审计类。客户端按需查。
- 序号太旧：`after < hi 且 (lo IS NULL 或 after + 1 < lo)` 发 `reset`（同 TS 版）。

## 后续按需加表（只做加法）

只做加法，所以按波次增量落库：
- **迁移 12（Wave 2）**：`dismissals`、`push_queue`、`dream_runs`、`learned_items` 及 `approvals.snoozed_until`。
- **迁移 13（Wave 3）**：严格仅限本人的五环后三环与生活深化表 `readings`、`crosschecks`、`outlooks`、`life_revisits`、`personal_reviews`、`self_items`、`noticings`、`life_notes`、`body_entries`（冻结账本核心列由 `BEFORE UPDATE` 触发器锁死，回看只追加 `life_revisits`）。
- 仍留待后续按需建的表：`matters` / `matter_ops`（§读3）、`persons` / `relations` / 图谱（§读4）、`signals` / `eval_cases` / `proposals`（§进）、`rooms`、`task_deps`。要用时在同一个 PR 里加表、更新快照。

## 和 TS 版的主要差别

- `threads` 并进 `lanes`（一一对应）；`sessions`、`run_tokens`、`usage.tier`、LLM 代理相关全删（D5）。
- `nodes` 并进 `devices`（节点设置只有两列）。
- 新增：`seat` / `seat_handoffs` / `reviews` / `exec_segments` / `agent_health`（席位与兜底，§1、§4.2）、`outbox_revisions` / `approval_actions`（审计与只生效一次）、`projects` / `project_bindings` / `patrols`（§5.1）、`progress`（§4.7）、`bridge_tokens`（§3.2）、`self_access`、`version_reports` / `deliveries`（§4.4）、`roles_snapshots`（§2）。
- 不进库：错误指纹熔断计数（内存）；轻活选模型的评测（§2.3）写成跑 init 那台机器上的报告文件 `$UT_HOME/reports/role-evals/<ts>.json`，样本原文本来就只在本机，`roles_snapshots.source = init_eval` 那份快照记下胜出结果。
- `outbox` 先成草稿：TS 版是批准后才进 outbox；现在草稿就进，状态从 `queued_unsent` 起（§3.3），审批只是其中一步。
