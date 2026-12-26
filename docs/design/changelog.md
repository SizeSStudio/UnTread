# SStudioBot 设计变更记录

### v0.30 本机运维收口（2026-12-26）
- EGM v2.1 规范（`design/ut-ade-agnostic-context-decision-spec.md`，#533 已入库）补进索引，作为架构真源。
- 新增 `scripts/install-local-ut.sh`：原子替换本机 `ut` 二进制，并对引用它的 LaunchAgents 做 `bootout` + `bootstrap`，避免重编后 launchd 按旧 cdhash 拒跑（exit 78）；保留最近 3 份旧二进制，`--rollback` 一键回退。
- 未设 `UT_HOME` 且默认 home 没有 `ut-kb.sqlite` 时，`ut` 在 stderr 提示一次实际用的 home，避免误读空库。
- 采集：`local-sessions.py` 接入 Alma 会话（只读、按线程游标，丢弃隐身/定时线程和 cron/dispatch/recovery 回声）；`glab` 遇内网 DNS/TLS 抖动退避重试，整轮不通的主机后续项目直接跳过；wechat-digest 的 LLM 外层超时高于 runner 内层超时，超时后缩小切片重试一次，并设整轮预算；本体构建不再把实体自身名字里的通用词（如 `Compliance`）当别名污染告警。

### v0.30 消息归项更正（2026-12-20）
- 工作域飞书事件可在活页确认更正，过期归属拒绝覆盖，保留原文和来源。

### v0.30 Orca 工作流复盘收口（2026-12-20）
- **Verified**：录播页面正文公开显示，Orca 团队减少无意义并行，把多模型并行留给设计和合并前审查，普通编码偏向单模型串行；长期 bot 以使命、记忆和定时巡查维持连续工作；只读巡查产出建议，人工决策集中进入 Needs you 队列。
- **Derived**：UT 已有 `agent-home`、项目巡检、`suggestions`、`NeedsYou`、每 lane 单 run 和 worktree，因此吸收这些工作方法不需要新增 bot、账号池、插件商店或 War Room 实体。普通任务默认单 agent 串行，只有验收标准、文件边界、依赖和回退点明确时才并行，合并前重新验证。长期规则、用户事实、Hub 任务记录和工作区交接缓存也各自有明确职责，巡检活动与业务活动在项目趋势中分开。
- **Verified**：本轮将本机更新器的活动任务查询改为 fail-closed，数据库缺失、SQLite 失败或非法输出时只进入 `waiting_idle`，不替换后端；桌面端保留独立 app-only 路径。节点排空现在统一拦截新任务入口、保存截止时间并保留取消、回答、释放和心跳等控制路径。项目侧栏和看板不再把巡检失败或巡检时间当成业务异常或业务活动，失败巡检也保留上一次成功状态页。
- **Verified**：等待点的第一段原 ACP 回答闭环已接通。节点保存原始 responder，以 `request_id` 注册 Ask，向 Hub 发出等待事件，Hub 在审批提交后按 `run_id`、`attempt` 和 fence 向原节点发送 `NodeCmd::Answer`，节点一次性消费 responder 并让同一轮继续。等待期间暂停普通 prompt timeout，取消和旧 fence 会清理或拒绝回答。fake ACP 已覆盖 Ask → 回答 → 同一轮继续。
- **Verified**：等待点决定已进入 durable delivery 队列，节点离线、重连和命令超时会保留重试状态。每次投递有独立 attempt，旧命令的迟到成功或失败回执不能覆盖新尝试的状态。审批视图和桌面等待页显示投递中、未送达或已转交新席位，ACP responder 的重复回答、取消清理和 session replacement 清理有回归覆盖。`elicitation/create` 会使用 requestedSchema 的第一字段承载单条回答。
- **Candidate**：`patrol` 目前仍需节点侧严格只读能力来保证“只能读源、写状态页和建议”，不能只依赖提示词或前后差异审计。多字段 elicitation 表单、forwarded 卡真正被新 session 执行、Hub 重启后的完整端到端恢复、ACP transport failure 后的用户可操作补救、统一 Needs you 聚合、并发额度和每轮资源预算仍需代码验证，暂不宣称已实现。

### v0.30 UI/UX 验收标准（2026-12-20）
- 新增 `docs/design/11-ux-acceptance.md`，把“好用”定义成可执行门槛。硬门槛覆盖核心任务完成、事实与推断分离、状态来源可解释、失败可恢复、真实源码窗口走查和自动化回归。质量评分覆盖任务效率、信息架构、可信表达、视觉层次、密度可读性和可访问性。
- “100 分”要求六个质量维度全部满分，当前源码真实窗口、窄窗口、长数据和失败恢复都有证据，且不能留下已知高频认知障碍、视觉拥挤或未验证项。关键场景无法验证时总分封顶 89 分。
- 规定真实窗口走查必须使用当前源码构建，headless 通过不能替代真实窗口验证。未完成的锁屏、权限、配对或连接验证必须记录为未验证，不能标记 UI 完成。

### v0.30 可信状态与 S1 边界补记（2026-12-20）
- `RunView` 明确区分请求配置与 ACP 会话确认的有效配置；节点通过 `SessionStarted.agent` 回报，Hub 以 `lane_sessions` 投影为有效来源，避免失败的 model/thinking 切换继续伪装成已生效。
- `ProjectView` 的业务活动统计不再把巡检运行和 raw run 启动计入业务推进；巡检状态与最近成功状态页时间单独呈现。
- Wave D 的 PTY、外部会话接入与分屏明确归入 S1 escape hatch；S3 保留完整 KB 工作台、跨项目拓扑和其他按真实使用决定的高密度视图。

从新到旧。设计变了，同一个 PR 里改对应文件、`../DESIGN.md` 的索引和这里。旧条目照当时写的留着，不改口吻和编号；v0.26 之前的纯数字号查 `renumber-v026.md`。

### v0.30 Wave E 信息架构收口与「今日」全局态势驾驶舱（2026-12-19）
- **收拢重复的席位 / 配对 / 规则 / 技能与外发壳子**：移除 `workbench.rs` 中重复的 `seat_modal_overlay` 浮窗与只读 `rules_panel`；已配对状态下 `open_seat`、`open_pairing` 与侧栏「配对」统一路由至权威 `Settings` 分栏（未配对时继续保留独立的首次配对引导页 `DesktopRoute::Pairing`），`Settings → 技能` 自动继承进入前所处项目的技能范围并在点选后返回原页面填入草稿；`waiting.rs` 中重复的外发只读详情改为紧凑摘要 + 一键打开权威右侧「活页」外发编辑器。
- **升级「今日」页为更高洞察的 Bigger Picture 驾驶舱**：在 `今日` 顶栏下方新增可点击的 4 格态势脉冲（阻塞与待决 / 推进势能 / 紧迫截止 / 项目健康），直接汇总审批、超时/无异议截止、受阻委派与各项目风险态势并支持一键直达；新增按紧急度排序的「委派进展」条，展示委派子任务最新 `progress` 结论并提供一键「分屏」或「进入 →」。

### v0.30 Wave D 原生 CLI 逃生舱、外部会话导入、双栏分屏与交互式 PTY 终端（2026-12-19）
- **原生 CLI 逃生舱（零锁死）**：`ut.db` 迁移 20 为 `lane_sessions` 补齐 `resolved_cwd`（worktree 线程记录真实 worktree 路径）；`/node/v1` `AgentEvent::SessionStarted` 携带 `resolved_cwd`，`/api/v1` `ThreadView` 透出最新未回退会话的 `session_ref` / `session_node` / `session_agent` / `resolved_cwd` 并新增 `Command::ThreadRelease`；线程顶栏提供「接管」菜单，支持一键「复制 CLI 恢复命令」（安全单引号转义 `cd <cwd> && claude --resume / agy --resume / codex resume`）、「释放并在内置终端接管」与「仅释放后台进程」。
- **主人按需导入外部原生 CLI 会话**：`ut-node` 新增 `NodeCmd::ListExternalSessions` 与只读扫描器 `external_sessions.rs`（仅扫描 `~/.claude/projects` 与 `~/.codex/sessions` JSONL 摘要，全量经 `Redactor` 脱敏，严守 12 §2.2 绝不触碰任何凭证或 `agy` 账号文件）；`/api/v1` 新增 `Query::NodeExternalSessions` 与 `Command::ThreadAttachSession`（导入为新线程并预置可续接 `lane_sessions`），客户端提供按需「导入外部 CLI 会话」浮层。
- **双栏分屏（2-Pane Split Stage）**：`DesktopAppState` 新增 `secondary_lane`、`split_ratio` 与独立草稿 `secondary_composer_draft`；主舞台支持左右可拖拽分屏（`stage-split-divider`），子任务卡片与回流横幅一键「分屏」打开即可与主对话并排实时观察流式输出、快速插话、左右对调。
- **真实交互式内置终端 PTY**：根 `Cargo.toml` 为 `nsh-base` 启用纯 Rust `"term"`（`vte`）特性，`ut-client::terminal::TerminalSession` 暴露原始 PTY 字节流 `drain_raw_output()`，`ut-app` 底部 `⌘J` 终端抽屉升级为真实 `nsh_base::terminal()` 组件，支持完整键盘交互（Tab、方向键、Ctrl-C、Vim、IME、选区复制、动态标题）并与原生 CLI 逃生舱直接联动。

### v0.30 Wave C 节点插话修复、服务端权威待发队列与检查点回退/分叉（2026-12-19）
- **修复 `ut-node` 3 处会话中插话（interject）缺陷**：`LaneHandle` 透出 `steers_mid_turn()` 能力并在 `cmd_prompt(interject=true)` 先行守卫；`Lane::prompt` 对并发 `session/prompt` 等待短拒收窗口后再确认 `ack`，避免向 `claude-agent-acp` 等不支持插话的 agent 谎报 `applied: true` 导致输入静默丢失；批量插话对 `input.inputs` 全部条目回报 `InterjectResult`，消除后续条目停在 `interject_applied = 0` 被重复执行的问题。
- **服务端权威待发队列与 `SendMode`**：`ut.db` 迁移 19 新增 `inputs.sort_key`、`inputs.rewound_at`、`run_items.rewound_at` 与 `lanes.queue_paused`；`/api/v1` 纯加法扩展 `SendMode`（`auto | steer | queue | stop_and_run`）、`Query::{LaneInputs, LaneRuns}`、`Bootstrap.queued_inputs`、`InputView.{text, mode, attachments}` 与 `Command::{InputEdit, InputReorder, InputPromote, LaneQueueSetPaused}`；`ut-client` 移除纯内存 `prompt_queues` 改为直接投影服务端 `inputs` 队列，`RunStop` 自动暂停队列防意外级联执行。
- **`refs/ut/snap` 检查点回退（Rewind）与分叉（Fork）全链路接通**：`ut-node` 首轮前自动补拍 turn-0 基线快照，新增 `NodeCmd::RestoreSnapshot`（还原前自动拍 `pre-rewind` 备份快照保证可撤销）；`/api/v1` 新增 `RunView.{snapshot_ref, snapshot_commit}`、`Command::ThreadRewind`（非破坏性软隐藏回退点后条目并写 `lane_sessions.close_reason = 'rewound'` 阻断旧会话续接）与 `Command::ThreadFork`（按检查点摘要与可选独立 worktree 分叉新线程）；`ut-app` 在已结束轮次下方提供「回退到此轮（含文件）/ 仅回退对话 / 从此分叉 / 看 Diff」检查点条。

### v0.30 Wave B 主对话管家—子会话委派回流与联动闭环（2026-12-19）
- **子会话完成/失败/中断/等待审批的被动回流（不破坏主对话暖会话）**：`ut-hub` 在委派子线程 `end_run`（`Done | Failed | Interrupted`，非 requeue）与审批/外发卡片挂起（`card()`、`outbox::enqueue`）时，向 `parent_lane` 投递去重的 `passive: true` 摘要输入（`InputKind::TaskDone` / `InputKind::Approval`），不推进父线程 `last_item_at`、不唤醒 System 轮次拆掉主对话暖会话，在用户下一次与主对话互动时自动随上下文带入；同时终态触发 `PushCategory::OwnerTaskTerminal` 提醒。
- **主对话管家态势注入与 `thread_read` 进度**：`ut-hub` 强化 `console:main` 管家委派指引，并在父线程每轮上下文前缀注入紧凑的实时委派态势摘要（≤ 8 项 / ≤ 1200 B，按等待/中断/失败/运行/排队/近期完成排序并附最新 `progress`，经 `last_anchor_hash` 去重且严格不向工作域泄露 `self/`）；`thread_read` 同步返回子线程最新 `progress`。
- **客户端对话内子卡片、可点击回流横幅与 `主对话` 协作板**：`/api/v1` 纯加法为 `TimelineItem` 增加 `linked_lane` / `linked_status`；`ut-app` 在触发委派的助手轮次下方嵌入实时状态子卡片，在父线程时间流中将回流条目渲染为可一键「进入会话 →」的横幅；`main_chat_view` 补挂内联待确认条并在进入无项目子线程时显示子线程真实标题；右侧活页「协作」板对 `console:main` 展示直接委派子任务列表。

### v0.30 Wave A 底座流式、会话复用、活页 Diff 与客户端响应性能修复（2026-12-19）
- **实时流式 `Delta` 修复（含 `ThoughtChunk`）**：`ut-hub` 订阅连接改为默认推送实时 `Delta`（仅在客户端显式发送 `Expand { expanded: false }` 时折叠抑制），发送 `Delta` 前确保初始 `Durable(Item)` 先入线，断线 `Snapshot` 带上实时的未刷盘文本与 `chunk_seq`；`ThoughtChunk` 同步走实时 `Delta` 并显示思考流式指示；`ut-client` 防止周期性 SQLite 刷盘 `Durable` 倒卷超前的本地 `Delta`。
- **移除 UI 线程同步 `fsync` 与全窗口按键重算风暴**：`ut-client` 新增后台防抖合并写盘器 `AsyncCacheWriter`（`Beat` 心跳不再写盘，`unpair` 前先取消并排空后台写盘防竞态）；`ut-app` 拆分 `composer_rev` 信号使输入框按键不再触发侧栏与全量历史消息气泡重算，本地路径 `stat()` 加 2 s 缓存，工作区 `@` 文件扫描移入后台线程，事件泵提速至 16 ms。
- **暖会话切换模型/思考深度与非席位线程复用**：`/node/v1` 纯加法扩展 `LiveSession.agent` 与 `NodeCmd::Prompt.agent`；同 agent 切换 model/thinking 时原地复用暖会话并下发更新，换 agent 二进制时自动重开新会话；`ThreadKind::General` 非席位工作线程（如 `coder` / `research`）同步开启跨轮会话复用。
- **修复实时工具 Diff 与新增可选本机自检 IPC**：`ut-hub` `ToolUpdate` 保留 ≤ 16 KiB 内联 unified diff，`Query::Diff` 优先调用节点 `NodeCmd::GitDiff` 并在无在线节点或无改动时回退记录的工具 Diff；`ut-app` 新增默认关闭的可选本机 `0600` Unix 套接字控制口（`--ctl-socket` / `UT_CTL_SOCKET`）供端到端实机验证。

### v0.30 显式委派 lineage 与子任务汇总（2026-12-18）

新增 `thread_launch(delegate=true)`、lane/task parent lineage、服务端 `children_summary` 投影和 materialized task 状态，以及客户端父子导航。首条委派输入使用系统任务来源和窄权限，停止与中断可续接，取消不可恢复。客户端在主对话和项目线程中提供直接子项折叠、状态与已知 agent、进入子线程和返回父线程，项目折叠不会把隐藏父项的子项漏出。第一波不递归停止和不自动完成回告。

### v0.30 桌面端操作交互细节打磨（2026-12-18）
- §触6.1 借鉴 Mira 工作台的细节交互并在 Direction A v8 单色克制框架内落地。
- 会话待发队列、提示词历史召回、对话内查找、`⌘K` 线程检索排序、待处理卡片键盘连续操作与 `⌘/` 速查浮层均已接通。

### v0.30 今日页与早报职责收口（2026-12-18）
- `今日` 优先呈现实时待定夺事项、项目动态和未归类事件，页尾保留省心模式和折叠的记忆变化。早报是带生成时间的快照，移到 `主对话` 顶部按需展开，避免快照里的「需回复」数量与实时待办重复或不一致。
- 主对话展开早报时保留输入草稿，早报正文在独立滚动区域内查看。项目状态行优先显示最新巡检结论，长期项目定义作为没有巡检摘要时的回退。

### v0.30 原生 KB 项目首页内置本体视图与 Owner 人物沟通画像（2026-12-16）
- §读1.6 为 `ProjectView.views` 自动挂载内置 `kb-ontology` 项目视图，在 UnTread 客户端项目首页一键打开该项目的四泳道本体拓扑与原始资料（Artifacts）列表；强化人物归一化索引（支持中英文倒序、去空格/括号别名与 `ent:person:owner` 优先）。
- 新增 Owner-only `agent-home/self/people.yaml` 人物生日/八字/性格与沟通偏好画像（复用 `tyme4rs` 计算八字/日主），仅 `KbScope::Owner`（客户端与本人飞书私聊）在 `kb_entity` / `kb_people` 与客户端活页中附带 `private_profile`，`WorkOnly` / `NonSensitive` 硬隔离不返回。

### v0.30 原生 KB 完整本体引擎（schema v4：L2 全源回补 + L3 强核验语义提炼，2026-12-16）
- §读1.6 升级原生 KB 至 `schema_version = 4`，新增 `ontology_l3_runs` 与 `entity_merges` 表；扩展 L2 骨架提取覆盖飞书文档/Wiki、Git PR/Issue、项目事件干系人与仓库归属，并新增旧库 `graph_edges` 只读回补（`--backfill-legacy`）、泛词别名清理（`--clean-aliases`）与跨源实体安全归并。
- 新增 `ut_kb::ontology_l3` 上下文包切分器与强引文核验写入器（`evidence_artifact` + `evidence_quote` 原文核验门禁），以及 `ut-hub` 后台空闲增量 L3 刷新循环（经 `NodeHub::one_shot`，默认 15 分钟轮询、无活跃 run 时处理脏包）与 `ut kb ontology --export-packs / --apply-l3 / --stats` CLI。

### v0.30 原生 KB 本体底座与图查询（2026-12-16）
- §读1.6 落地原生 `ut-kb` 本体层（`schema_version = 3`）：`relations` 增加 `confidence`（`observed | inferred | confirmed`）、`evidence_artifact`、`evidence_version`（触发器绑定源版本）、`evidence_quote`、`meta_json`、`first_seen`、`last_seen`。修复旧库导入器在存在 `doc_relations` 时跳过 `graph_edges` 的问题，两表合并导入。
- 新增 `ut_kb::ontology` 确定性骨架物化器：零模型从非私密邮件头/企业域名、群聊活跃发言人与文档/仓库协作者构建 `belongs_to`、`participates_in`、`interacts_with` 边与 `<org>-<workstream>` 推断边，并提供泛技术词别名串台审计；支持 `human_overrides`（`rel:<src>|<rel>|<dst>`）确认或屏蔽，严格隔离 `private_self` 与私聊。
- `ut-hub` MCP 新增 `kb_entity`、`kb_graph`、`kb_people` 三个只读工具（与 `AccessScope` 强隔离，最短路径不经 `ent:person:owner` 中转且可信度取最弱一跳）；CLI 新增 `ut kb ontology --build | --entity | --people`；`ut-hub` 后台 KB 同步循环按指纹自动刷新本体骨架，无变更时仅只读校验不拿写锁。

### v0.30 证据、记忆与每日纠正治理（2026-12-16）
- §读1.4 记忆命中与片段同修订，改写校验原始正文哈希。原生 KB 核对证据源版本，原生和只读旧桥都支持按版本读取、人工裁决和累计检索预算。
- §进1、§进2.2 风格学习区分本人改稿与获批定稿。每日纠正卡至少两处出处，每天最多三条，收下才写入，未聊不追问。沿用 D 级边界。
- `ut.db` 迁移 14 与 `RuleCandidates`、`RuleDecision` 协议同步落地。候选决定、客户端回执和记忆索引同事务提交，Git 按写入日志恢复。

### v0.30 Wave 6 实时外部源：邮箱、Git 与只读 NDJSON 插件（2026-12-14）
更新 `tech/v030/ut-home.md`（新增 `sources.yaml` 行）、`tech/v030/README.md`，新增 `tech/v030/sources.example.yaml`。协议与 `ut.db` 表结构不变（状态用 `kv`）。
- **缘由**：工作信息散在邮箱、代码托管和各类内部系统里；收集优先，进知识库后才能被检索、上项目时间线、进早报。
- `UT_HOME/sources.yaml`（可省）：邮箱账号（`lark_cli` 已实现，`imap`/`gmail` 先占位报「未实现」）、`gh`/`glab`/本地 `git log`、通用只读插件（命令每行一个 JSON，`id`/`title` 必填，游标存 `kv`）。每个源各自间隔、超时，失败只记状态，不拖别的源、不挡启动。
- 统一写入口：artifact + chunks + FTS + events，幂等；工作条目按提示/标题/摘要唯一匹配在用项目（词边界），匹配上进 `work:project:<slug>`、挂 `ent:proj:<slug>`，邮件等标了的再进该项目 `project_events` 并推项目变更；匹配不上进 `work:main`。
- 底线：`personal` 条目一律 `personal:*` + `private_self`，不归项目、不上时间线，`WorkOnly` 看不到；外部源从不写知识库 `claims`（防记忆洗白）；子进程清空环境只给声明的变量，插件 `env` 的值不进日志和状态。

### v0.30 项目归属四级判定、`aliases`、`dirs[].branch` 与知识库别名回溯（2026-12-14）
更新 `tech/v030/README.md`「`ut-project.yaml` 要点」、`ut-project.schema.json` / 样例与协议快照（纯加法）。
- **缘由**：合同号常常事先不知道，内部项目代号和交付物编号通常知道；新建的飞书群没绑定、也不提已登记的代号时，分拣也应按对话内容归到对的项目；知识库里挂在泛实体或无实体下的历史事件应能出现在项目时间线上。
- `ProjectFile.aliases`、`DirSpec.branch` 新增可选字段；`ThreadCreate` 未给分支时继承匹配目录的 `branch`。
- 分拣归项按「群绑定 → 群名 → 唯一别名 → 模型按内容判断（同一次调用，不加调用）」四级；第四级只认 `work` 事件和在用项目的真实 id。项目时间线按别名匹配知识库实体，并在仍限 `work:*`、非 `private_self` 的范围里按独特别名匹配摘要。

### v0.30 修订 D24 与用户拍板开放 agent 制品能力（2026-12-12）
同步 `docs/tech/12-rust-migration.md` 的 D24 与 §9.3 第 8 步：切换期间保留只读 `LegacyKbBridge` 和独立 append-only `migration capture queue`。旧 `kb.sqlite` 与 Vault 不成为 Rust 的写入目标，桥接返回带 `source=legacy_ts`、新鲜度、更新时间、迁移 epoch、scope 等 provenance，后续 `ut-kb-*` 幂等导入并做双读 parity 验收。

- **用户明确拍板**：不通过沙箱化限制 agent 能力。桌面端 agent 产出的交互式 HTML 制品在无 preload、无 IPC、无密钥桥的 `<WebView>` 中保留完整交互与联网能力，不加限制性沙箱削弱能力。VPS/Mac 侧沿用 D18 用户确认的务实执行策略。
- 该拍板不改变外发审批、密钥只写不读和个人域隔离三条底线。

### v0.30 桌面端工作台形态定版（D26）：Direction A v8 原型归档、一键发件箱、右侧活页 WebView 与 S1/Phase 2 边界（2026-12-11）
更新 `docs/tech/12-rust-migration.md`（§0 新增 D26，同步 §5.1），归档已验收定版的 Direction A v8 交互原型至 `docs/brand/v030-prototypes/`（`index.html`、`dir-a.html`、`app.js`、`data.js`、`shared.css`）：
- **视觉与导航**：锁定 Direction A v8（单色石墨底盘、0.5px 细线、克制语义色；全站去掉「私域 / 仅本人可见 / 仅本机」胶囊标签，隐私策略继续由后台能力边界静默守护）；`今日`（纯定夺与跨项目总览板，无底部输入框）与 `主对话`（独立侧栏入口）彻底分离；左栏单树面向 12+ 项目高并发（分组折叠、关键词/人名/线程筛选、仅看活跃、顶部运行中/待复核快跳、多项目独立展开、超 4 线程折叠）。
- **发件箱**：取消滑动确认，改为一次点击即完成哈希锁（`outbox_preimage_v2`）与干跑预检并直接发出（失配或检出内部 ID 即阻断）；支持内联「让 AI 帮我改稿」（走 `draft` 角色原地 `draft_version + 1` 并记 `outbox_revisions`）与仅限飞书渠道的结构化卡片预览（卡片元数据锁入哈希）。
- **项目页与右侧 `活页`（修订 D3 / §5.1 看文件）**：项目页改为单列叙事档案（巡检现状判断 + 待批外发条 + 动作/派活开线程），所有证据、外发草稿、HTML 产物、图片与 Diff 统一在右侧按需展开的 `活页`（Inspector）中查看；桌面端右侧 `活页` 直接用 `nsh` 原生 `<WebView>`（`web_view_html`，无 JS 桥、无密钥访问）在应用内渲染 agent 产出的完整独立 HTML 产物，保留「在系统浏览器打开」按钮，UT 不向 agent 注入窄聊天小卡片提示词。
- **S1 / Phase 2（S2/S3）边界**：完整 `人 × 事` KB 拓扑图谱、跨项目 7 日结构化事件账本/Sparkline 与 `复盘 | 六爻 | 紫微 | 八字` 四视图原生 GUI 留在 S2/S3，不绑架 S1 首版交付；S1 保持复盘/卦象在 `主对话` 经 `lens_read` 对话交互。

### v0.30 第二轮：UT 不跑模型循环、主 agent 是节点上的 agy、底线靠拿走能力守、空库原地切换（2026-12-08）
重写 `tech/12-rust-migration.md`（替代 #332 的修订）；同步 `CLAUDE.md`、`99-appendix.md`、`tech/README.md`、`tech/log.md`，design 正文清理旧段落。
- **缘由**：两轮评审（拉远看、找矛盾、Neon）一致认为「干活差」的根因是主 agent 没有手：自写循环不挂原生工具，干活只能派出去等回告；Rust 旧稿把这套原样换了语言。
- **我定**（12 §0 D4–D16）：一个界面解决干活；UT 不做模型网关和多 Key 轮转，角色直接指定 agent；客户端自己用 nsh 写；主 agent 席位在节点（Mac 优先、VPS 兜底），默认 agy（合规 agy-acp），没容量时 Claude Code 接手、agy 回来复核；第一段桌面先行，安卓第二段先做派单交流；直接原地切换；`sbot` 全改 `ut`；飞书交互重做；切换只带文件、`ut.db` 空库起步；轻活模型在 init 时由 Opus 和 Neon 当裁判比性价比；开工前 Fable 终审。
- **推出来的**：底线改为拿走能力守（外发凭证只在主、`send` 不挂起任务、`self/` 只经 MCP、系统和他人 run 关原生工具），删任务默认 strict、命令正则守卫和 allow/ask/deny；长任务韧性（自动续跑、兜底与复核、规则单一真源、修复以我设备版本为准、上游锁版本）进第一段；13 crate 合成 6 个；知识库、作战室、任务依赖图等后置。
- **Fable 终审后补（我定）**：D18 节点不做账号隔离，兜底期 `self/` 和密钥靠模型自觉，知情接受；D19 Mac 离线时 VPS 也接正常干活（headless，代码从远端拉）；D20 S1 不拆，开发期间日常主力用 Antigravity，收回归样例。
- **D21（我定，同日）**：节点上的 agent 一律最宽模式（agy turbo + `--dangerously-skip-permissions`、Claude `bypassPermissions`、Codex 跳过审批和沙箱），权限询问自动允许不出卡；施工期 agent 也一样。
- **改正**：上一版推荐的 `lark-cli event consume` 在 `tech/log.md` 已实测不行，飞书长连接改为 Rust 自写。

### v0.30 方向与技术栈重构：全栈纯 Rust + `longbridge/nsh` 统一原生客户端、Calm ↔ ADE 双态精炼与十大工程护栏（2026-12-08）
更新 `DESIGN.md`、§办1.1（`01-do.md`）、§触6.1–6.3 / §触6.8–6.10（`08-client.md`）、§底1.3（`09-base.md`）、§附1 / §附4（`99-appendix.md`）、`tech/README.md`、`tech/log.md`、`CLAUDE.md`，并新增总规约 `docs/tech/12-rust-migration.md`（独立重构集成分支 `refactor/rust-v030`）：
- **同日补充（我定）**：① TS 基线冻结，Rust 侧重来不移植，只保数据兼容（`sbot.db` v9、`kb.db`、Pi JSONL、配置），不做 Rust↔TS 线协议互通，R7 设备重新配对一次；② 复用优先、我们写胶水，选型表见 `tech/12-rust-migration.md` §0.2（`genai`、`rmcp`、`agent-client-protocol`、`snow`、`lark-cli`、`xberg`、`keyring-core`、`object_store`、`tyme4rs`、浏览器 MCP 等）；③ 安全放宽再次确认，主壳远程图片与制品联网的外带风险知情接受。
- **缘由**：现网并存 Node/Electron/React/Expo/Python 多套运行时，桌面内存与多端维护成本高，模型对话层耦合 Anthropic 协议假设，且早期沿袭自公网 Web / Electron DOM 时代的双协议 XSS 暂存与外链强弹窗仪式限制了日常 ADE 协同灵活度。
- **全栈纯 Rust 13-Crate 拓扑与原地数据兼容**：
  - 根 `Cargo.toml` 统一纳管 `crates/ut-{protocol,relay,kb,hub-db,hub-runner,hub-feishu,hub-lens,hub,node,client-core,platform,app,interop-tests}`，由 Cargo 编译期硬约束依赖边界（`ut-hub` 仅经 `readonly` feature 访问 `ut-kb`）；原地打开现网 `sbot.db`（`PRAGMA user_version = 9`）与 `kb.db`，采用 **1 写线程 Actor（`BEGIN IMMEDIATE`）+ N 只读池（`query_only = ON`）** 防多线程 `SQLITE_BUSY` 死锁，零数据重建。
  - `ut-kb` 拔掉外部 `node .mjs` 与 `python3` 运行时尾巴（4 个内置在线源与 HTML/Office/PDF 提取全部纯 Rust 内置）；`ut-hub-lens` 以纯 Rust 生成确定性 SVG + `resvg` PNG 统一服务器飞书卡与多端命盘/五环渲染。
- **统一原生客户端（`longbridge/nsh` 纯 Rust 模式，零 QuickJS VM）与用户拍板精炼（D14 修订）**：
  - 一套纯 Rust 代码直出 macOS / Windows / Linux 原生窗口与 Android（`embed-android` 薄壳嵌 `nsh.aar`，保原 `applicationId` 与签名无缝覆盖升级，承接系统「分享到 UnTread」`ACTION_SEND`、FCM、Keystore、Health Connect 与 `onTrimMemory`）。
  - **Calm 陪伴态 ↔ ADE 工程态**（`⌘⇧A`）：基于 `<DockArea>` 自由分屏停靠主对话、`<Terminal>`、`<Editor>`、`<DiffView>`、知识库 3 栏工作台与 `<WebView>` 制品预览；`ut-platform` 以原生 `rfd` 选目录拿真实路径。
  - **我亲自拍板放开的旧包袱**：纯 Rust 主壳无 HTML DOM 与 JS 引擎，主壳 `<TextView>` 正常渲染富文本/图片/公式/代码块，制品统一在无密钥桥的 `<WebView>` 中预览（默认联网），撤除 `ut-artifact://` 双协议暂存、逐件切离线 CSP、27 样本 `--selftest` 及常规 `https://` 外链每次弹窗确认；Linux `sbot-w`/`bwrap`/`iptables` 退为纯可选运维项。**三条真底线（L2 外发审批卡、密钥只写不读与硬件/OS 密钥库、`self/` 与个人域严格隔离 §读5.1）丝毫不松**。
- **`ut-node` 双通道（否掉 `herdr-core` 硬依赖）与 Alma 实战吸收**：
  - 一手尽调确认 `herdr` 分裂为停更 TUI 与 `0.1.23` 早期 `herdr-core`（协议断代且含活跃掉端/句柄泄漏/屏抓误报缺陷），定由 `ut-node` 内置 **通道 A `ut-pty` 持久终端池（`portable-pty` + OSC 7501）** + **通道 B 结构化适配器（`agy acp` / Claude CLI或ACP / Codex / Pi / ACP）**。
  - 吸收 Alma 6 项核心能力（`Project→主线程→子任务` 折叠树、多目录 Workspace 与代码行号智能链接路由、MCP 三档压缩 + Active Image Manager 批量淘汰保 Prefix Cache、单端点多 Key 故障轮转、按 Tab 显式授权 Chrome Browser Relay、带溯源的 Skill 提炼）及 `INV-A1`–`INV-A6` 六条首日防坑不变量。
  - 线上部署禁止 VPS 现场编译 Rust，统一改为 CI 预编译签名单二进制 + `ut-deploy` 秒级原子切换与 15s 健康回滚；客户端按 `hub_id` 隔离本机/云端缓存防脑裂。

### 轻量 Project 容器模型与线程/任务自动继承（#307，PD-08 M1，2026-12-07）
更新 `docs/tech/04-schema.md`、协议层（`protocol/api/projects.ts`、纯加法扩展）与共享客户端层：
- **缘由**：自动分拣产生的零碎 `matters` 与用户长期经营的 Project 工作区职责冲突，导致多线程与多 Agent 后台任务找不到归属项目。
- **改动**：
  - 数据库升级至 `v8.sql`（不修改 `v1..v7`）：新增 `projects` 表（`STRICT`）及 `threads.project_id`、`tasks.project_id` 可空列与索引；存量 `matters` 零变动，继续留在「办事」收件箱。
  - 协议与 Hub 新增 `/api/v1/projects` CRUD（`GET`、`POST`、`PATCH /:id`、`POST /:id/archive`，全量接入 `client_ops` 与 `change_log` `entity='project'` 并纳入 `bootstrap` 快照）；扩展线程与任务读写接口支持 `project_id`。
  - 在绑定了 `project_id` 的线程中发起 `task_start` 或 `POST /api/v1/tasks` 时，自动继承 `project_id`，未显式指定时优雅回退项目的 `workspace_path`、`node_id` 与 `default_executor`，并将 `project_id` 自动写入 `kind='task'` 伴生线程。
  - 严守 §读5.1：`domain === 'personal'` 的 Project 禁止绑定 `feishu_chat_ids`，严禁暴露给飞书群（`feishu:wb:*`）或他人会话（`others`）；零 D 级权限/审批/沙箱放宽。
  - `clients/shared` 同步注册 `project` 实体同步与 `createProject / patchProject / archiveProject` 及线程/任务 `project_id` 动作。

### Node MCP 统一命名 `"untread"`、镜头工具去撞名 `lens_read` 与前端前缀统一清洗（Wave 0-A，2026-12-07）
更新 §办1.1、§办3.2（`docs/design/01-do.md`）、§参3（`docs/design/03-cross.md`）：
- **缘由**：Node 侧 5 处 MCP Server 仍遗留 `"sbot"`，且断网镜头材料读取工具 `kb_read` 与知识库工具家族撞名，前端仅剥离 `mcp_untread_`，导致界面直接暴露 `mcp_sbot_kb_read`。
- **改动**：
  - Node 侧 `mcp.ts`、`adapters/{acp,claude,codex,pi-ext}.ts` 全部统一为 `"untread"`（Claude `allowedTools` 同步切为 `mcp__untread__*`，Codex `mcp_servers.untread.*` 与 elicitation 自有判定同步收口，`sessions.ts` / `pi.ts` 发出 `UT_NODE_*`）；`childEnv`（`UT|SBOT`）与 6 个保留 MCP ID 双拦守卫及 `SBOT_NODE_*` 读回退全部完整保留，零权限放宽。
  - `hub/src/lens/runner.ts` 镜头只读工具由 `kb_read` 更名为 `lens_read`（同步更新提示词、任务 goal 与 `OFFLINE_DENY` 文案），不缓存其回答进 `kv`。
  - `clients/shared/src/chat/tool-names.ts` 统一剥离 6 种历史内置前缀（`mcp_sbot_`、`mcp_untread_`、`mcp__sbot__`、`mcp__untread__`、`mcp_ut_`、`mcp__ut__` 及 `-kb`/ACP/Codex 形态），同时保留外部 MCP 前缀；`lens_read` 与历史 `kb_read` 均映射为「读镜头材料」，`submit_reading` 映射为「提交镜头解读」，Web WorkLog、`TaskInspector` 与 App WorkLog/Timeline 共用同一实现。

### 镜头深度解读回退链（回环 Ollama / 脱敏云端 opt-in）、例行看法开箱可用、镜像口吻/功课与事项起局/事收接口（#282，2026-12-06）
更新 §参3（`docs/design/03-cross.md`）：
- **缘由**：没有本机断网执行器在线时，定时例行看法（`lens_day` / `lens_week` / `lens_month`）长期卡在 `queued`；同时希望在守住 §参3 / §读5.1 零静默放宽底线的前提下，支持本机回环 Ollama 深度解读，以及经用户明确二次确认后的脱敏抽象盘面主模型深度综合，并补齐初识镜像的口吻/功课建议与事项起局/事收闭环接口。
- **改动**：
  - **定时例行看法开箱可用**（`hub/src/lens/lens.ts`）：`queueHorizonReadings()` 改传 `mode: "auto"`，有深度执行器时走深度解读，否则立即由内置 `local_engine` 同步落账；保留 `requestReading()` 默认 `mode ?? "llm"` 不动。`LensAnswer` 扩展 `interpretation_mode?` 并在 `runOne` 透传落库。
  - **本机回环 Ollama 深度解读（`local_ollama`）**：`models.yaml` 新增 `local_lens: { enabled, base_url, model }`（默认关，schema + `form-specs.ts` 双向同步），运行期以 `assertLoopbackUrl` 强校验 `http://`、无 userinfo、`redirect: "error"` 与 `dns.lookup(..., { all: true })` 全部解析为 `127.x.x.x` / `::1`，零外网出站。
  - **显式 opt-in 脱敏盘面云端综合（`anonymized_llm`）**：`self.yaml` 顶层新增 `anonymized_cloud_deep_read`（**默认关闭**，在 `OWN_PAGE` + `profileSpec()` 中以中文警示标出），并在 `widening.ts` 中将 `false → true` 纳入权限放宽门禁（`PUT /api/v1/self/profile` 未带 `ack` 返回 `409 need_ack`，确认后发管理通知）。仅由 `anonymizeChartForCloud` 剥离全部生辰/日期/时间/城市/农历/性别/大运起年/起卦时间/年干支/姓名/`self/*` 与 `lens-notes.md` 后，将抽象结构与脱敏问题送主模型 `chat` 档。
  - **初识镜像口吻与月度功课建议**：`buildMirrorGuidance` 生成严格零盘面字眼（§寸7）的 `voice_suggestion`（对齐 `VOICE_PREFS`）与温和月度 `practice_suggestion`，结合 `self_items` 已有反馈校准并在 `GET /api/v1/lenses/mirror` 返回。
  - **事项起局与事收复盘接口**：`POST /api/v1/matters` 接收可选 `close_condition` / `intention`（写 `## 发心`）/ `direction`（写 `## 方向`）；新增 owner-only `POST /api/v1/matters/:id/review`，关闭/搁置事项并按需调用 `submitReview` 落档或 `queueMatterReview` 进对话深聊复盘。

### v0.27 方向修订：工作域多 Agent 作战室、应用内隔离 HTML/Widget 预览、看板与任务 DAG（2026-12-06）
更新 `DESIGN.md`、§办1.6、§办3.4、§触6.1、§触6.3、§触6.8、§触6.10（D14）、§附1、§附4、`tech/04-schema.md`：
- **缘由**：守住 §0 第一性原理（单一成长陪伴主 agent、`self/` 与个人域隐私隔离、L2 外发审批卡、密钥只写不读）的同时，v0.26 中几项早年收紧过窄的限制已影响日常工作协同与交互体验：多角色工作协同缺少共享空间与任务依赖编排、agent 生成的图表/交互原型只能跳系统浏览器查看、事项/任务/知识库主张缺少看板与依赖图视角、排障与迁移缺少开箱即用的工具与门禁。
- **工作域多 Agent 协同作战室 + 任务 DAG（§办1.6、§办3.4）**：
  - 新增仅限 `work` 域的 `rooms` / `room_participants` / `room_messages` 表与 `/api/v1/rooms/**` 协议（主 agent、专项幕僚、节点执行器同室协同，显式 `@mention` + `wake_budget` 防空转，支持 `queue` / `steer` 插话，严禁触碰 `self/` 与个人域）。
  - 扩展 `tasks` 与 `/api/v1/tasks/:id`（`PATCH`）/`watch`：新增 `parent_id`、`task_deps`（`depends_on`，支持 `require_done` 按完成或进入评审解锁）、`base_branch`、`room_id`、`review_state`、`watch_json`。
- **应用内隔离 HTML 制品与内嵌生成式组件（D14 修订，§触6.3、§触6.8）**：
  - 新增 `artifacts` 表与 `/api/v1/artifacts/**` 协议（`site` / `widget` / `file`，版本化落入 Hub blobs）。
  - Electron 以独立自定义协议 `ut-artifact://`（无 `preload`、无 `nodeIntegration`、无 `contextBridge`，永不命中 `fromApp()`）承载应用内 HTML 站点与对话内嵌生成式 Widget；默认开启外网（`allow_network: true`）以直接加载 CDN 图表/样式/图片/API，支持按件实时切换为严格离线 CSP（`allow_network: false`）。
  - 主壳 `ut-app://app/` 上的 Markdown、diff、消息、邮件与审批卡**照旧**严格禁用原始 HTML 与远程图片，`--selftest` 门禁与主壳 CSP 不放宽。
- **看板、Plan DAG、全局检索与运维排障（§触6.1、`v6.sql`、`migrate.ts`）**：
  - 事项扩展可选 `board_stage`（`triage|active|waiting|review|paused|done`，`PATCH /api/v1/matters/:id/stage`）；知识库新增 `kb_claim_governance` 与 `/api/v1/memory/kb-board` / `kb-claim-stage` 看板治理；新增 `/api/v1/search`、`/api/v1/workspace/{files,file}`、`/api/v1/diagnostics/{overview,logs,problems,bundle}`、`/api/v1/mcp/test` 及 `/api/v1/threads/:id/{context,compact}`。
  - 数据库升级至 `v6.sql`（全部 `STRICT`）；`migrate.ts` 在对已有文件库执行待跑迁移前自动尽力做 `VACUUM INTO` 快照（`pre-migrate-v<from>-<ts>.db`，保留最新 3 份）；新增 `scripts/check-migrations-frozen.sh` 并接入 `.github/workflows/check.yml` 防止已发版 SQL 迁移被篡改。

### 安卓上直接看截图、md、html 并批注；agent 的 HTML 改在 App 里开（D14 改，2026-12-06）
更新 §触6.3「agent 做的 HTML」、§触6.4（「不落盘」的例外，新增「看文件」）、§触6.8 XSS 一行、§触6.10 D14、「照旧」：
- **缘由**：我说「后面哪怕远程看，各种截图呀，md 文件呀，html 呀肯定是要可以在安卓上直接看和审阅的呀」。原来本机图片只有桌面能显示，md、txt 路径点不开，agent 做的 HTML 按 D14 只交给系统浏览器、安卓上还没接上。
- **改成**：主加只读 `GET /api/v1/local-file`（md、markdown、html、htm、txt 和图片；防线照 `local-image`，#240）；`clients/shared/src/files/` 认路径、按 sha 拉取与缓存、拼批注（#241）；安卓 App 加查看页 `/file`：图片全屏缩放，md 阅读页（相对图片照显、相对链接接着看），txt 分段，HTML 在 App 内 WebView 打开，「用浏览器打开」留作第二条路。回复里的本机图片出缩略图，路径、行内代码里的路径、工具调用的 `file_path` 都能点开。
- **D14 改了什么**：从「不在 App 里渲染」改为「不内嵌在回答里，安卓上单独一页用 WebView 开」。WebView 开 JS 和按文件隔离的 localStorage，不给 JS 桥、不许读 `file://` / `content://`、不许弹窗和混合内容；页面里的绝对 `https` 资源（CDN）照浏览器那样加载，跳出这一页经外链确认交给浏览器。这放宽了「agent 输出不加载远程资源」，只对我点开的 HTML 文件，是我这次明说的。桌面不变。
- **批注**：md、txt 点段落引用，图片点位置记相对坐标，HTML 整页；作为我的一条普通消息经插话 / 发消息发回来源任务或对话。不新增审批类型，不放宽闸门。
- **落盘**：看过的文件按 sha 存 App 私有缓存（14 天、200 MB），断线能开；`personal` 对话里的只放内存，硬规则不变。
- **没做**：任务跑在远端节点时那台机器上的文件读不到（节点 `fs/read` 本来就拒远端），页面写「文件在 <节点> 上，暂不能远程读」；超过上限的文件只说太大；HTML 的相对资源不加载。
- **设备权限**：App 新增原生依赖 `react-native-webview`、`expo-file-system`（不加新的系统权限）。

### 第二中继：主同时连本机回环中继和 VPS 中继，给手机用（S7-M2，2026-12-05）
更新 §触6.7、`tech/06-relay.md`「开关」：
- **`console.yaml` 加 `relay.remote { enabled, url }`**（`hub/src/config/{schemas,load,form-specs,widening}.ts`）：第二个中继，地址规则同 `relay.url`；默认关，打开或改地址算放宽。令牌单独一个 `RELAY_REMOTE_TOKEN`（`ut up` 每次重写 `RELAY_TOKEN`，不能共用），和 `RELAY_TOKEN` 一样客户端改不了、不给插件和 MCP（`own-secrets.ts`、`schemas.ts`、`secrets-edit.ts`）。
- **主开第二条 `RelayLink`**（`hub/src/main.ts` 中继启动段、`hub/src/link/{service,relay-link}.ts`）：独立的 WS、sid 表和会话；`online`、删设备、关机对两条都做。开关关着时不发起任何连接（`hub/test/link-remote-off.test.ts`）；两条同时在线时各自的设备互不影响、主不在远端中继上时手机收 4404（`hub/test/link-two-relays.test.ts`）。
- **配对码按设备类型带中继地址**：协议纯加法 `InviteReq.device?: "desktop" | "phone"`、`InviteRes.relay_kind?`、`StatusRes.relay.remote?`；`ut pair --phone`、飞书私聊 `/pair phone`。手机码优先带远端中继，没有就用不是回环的主中继，否则拒绝出码。
- **部署说明** `deploy/relay/remote-for-phone.md`：VPS 上起只转密文的中继、公网入口、本机打开开关、手机重新配对，全部由我手动做。
- 动到设备配对和公网入口；默认关，不放宽任何权限。客户端「加一台」还没有选「手机」的入口（`clients/` 另一条线在改），在那之前用 `ut pair --phone` 或 `/pair phone`。

### 设置 › 主节点 › 加一台：分电脑和手机，手机要远端中继（S5，2026-12-05）
更新 §触6.7「配对」：
- **缘由**：设置里只有 VPS 常驻时才有「邀请新设备」，出的码带桌面用的中继；主在 Mac 上时那是回环地址，手机连不上。S7-M2（#211）给主加了给手机用的远端中继，但旧主会把 `device` 字段静默丢掉，照样回一个带回环中继的码。
- **改成**：已配对时设置 › 主节点里有一节「加一台」（`views/settings/system/AddDeviceSection.tsx`），本机和 VPS 两种形态都有，取代 VPS 卡上的「邀请新设备」。选电脑照旧出码；手机只在 `GET /api/v1/status` 报出 `relay.remote.enabled` 时可选，否则置灰并说明「需开启远端中继」；远端中继开着没连上时出码并提示。手机码请求带 `device: "phone"`，回包没有 `relay_kind` 就当旧主处理，不显示码（`lib/add-device.ts`）。
- **没动协议**：#211 的 `InviteReq.device`、`InviteRes.relay_kind`、`StatusRes.relay.remote` 在客户端按可选字段读，#211 合入前后都能用；在它合入前手机一直是置灰。
- **限制**：主在 VPS 上、没配 `relay.remote` 时，主中继本来手机就够得着，但状态不报，手机仍置灰；这时用电脑那个码在手机上配即可。
- 验收：E2E `clients/e2e/tests/e5-add-phone.spec.ts`（测试台的 hub 不认识 `device`：没有远端中继时手机置灰；报出远端中继后能选手机，出的回环码不显示），单测 `clients/web/test/add-device.test.ts`。测试台加了 `GET /api/v1/status`、设备写入和 `relay_remote` 命令，虚构数据。
### 一批外发卡一句「已发 N，卡住 M」和「全部重试」（S3 客户端，2026-12-05）
更新 §底3.3（批次汇总一条下加「客户端」）：
- **缘由**：一次来多张外发卡，发不出去的要逐张点重试，也看不出这批整体怎样（4 天 9 张只发出 4 张）。hub 已有批次汇总和 `retry-stuck`（#213），客户端没接。
- **做法**（`clients/web/src/components/DeliveryBatchBar.tsx`，用在 `views/chat/PendingApprovalDock.tsx` 顶部条、`views/work/ApprovalsTab.tsx` 顶部）：批次取客户端见过的已批外发卡（去掉我收起的异常，最多 200），投递状态一变就读 `GET /api/v1/approvals/delivery?ids=…`；有卡住时显示「已发 N，卡住 M」、按原因分组和「全部重试」，按下调 `POST /api/v1/approvals/retry-stuck`（`clients/shared` `actions.retryStuck`，确认型写），回执写清重新排队和跳过的张数与原因，失败也显示。纯逻辑在 `lib/approvals.ts`（`deliveryBatchIds`、`deliveryBatchLine`、`retryStuckReceipt`）。
- 只有等授权的卡时，「等你」条用警示色而不是失败色。
- **不放宽审批**：待批卡不在批次里，「全部重试」只发 `ids`，从不调 `decide`；E3-2 断言重试后另一张待批卡仍待批、没有投递行。
- 验收：`clients/e2e/tests/e3-delivery-batch.spec.ts`（E3-2：3 张卡 2 张发送失败 →「已发 1，卡住 2」和原因 → 通道恢复后全部重试，有回执，3 张都发出）。

### 外发卡批准前说清发不发得出去，等授权不显示成失败（S3 客户端，2026-12-05）
更新 §底3.3（等授权一条下加「卡上的发送条件」）：
- **缘由**：hub 已把个人身份不可用时的外发卡留置为 `awaiting_auth` 并在授权后续发（#210），但卡上没有说明：批准前看不出发不出去，批准后等授权的卡只显示「已批准」。
- **批准前**（`clients/web/src/components/ApprovalCard.tsx`、`lib/approvals.ts` `knownSendAsMeBlock`）：以我名义经飞书发的待批卡，已知个人身份不可用时显示原因和「去授权（设置 › 外部连接）」，批准按钮下写「授权后自动发送」。已知只认别的卡正以个人身份类原因等授权，或连接状态 `lark_user_ready` 为假；读不到状态不拦。状态读取屏上共用，最短 15 秒一次（回到窗口 3 秒，有卡离开等授权时立刻）。
- **批准后**：`awaiting_auth` 的卡头是「等授权 · 授权后自动发出」（警示色，不是失败色），横幅写原因、去授权入口和「已授权，现在就发」（`retry`）；发送失败横幅在 `action_hint` 有值时也给去设置的入口。卡根节点带 `data-delivery`。
- **去授权入口**：卡发 `ut:open-settings` 窗口事件，`App.tsx` 按 `parseActionHint` 打开对应设置页，不经各视图层层传参。
- **测试台**（`scripts/clients-e2e-hub.ts` 文件末尾）：连接状态读的 lark-cli 换成一次性 home 里的替身脚本（只答 `--version` 和 `auth status`，测试台不再跑真 lark-cli），新命令 `feishu_user`、`feishu_flaky`、`delivery`；`clients/e2e/tests/e3-send-condition.spec.ts`（E3-1、E3-1b）。
- **不放宽审批**：仍一卡一批；提示只是说明，不改变批准本身。
### 设置：表单最多两层，搜索按字段名找到具体一项（S5，2026-12-05）
更新 §触5.6：
- **缘由**：设置页的搜索只匹配页面标题和关键词，知道字段名（「单次输出上限」「max_tokens」）也只能落到一整页再自己翻；`models.yaml` 的档位 › 价格、档位 › 备用模型 › 价格画成三到四层标题，越往里越难认。
- **改成**：组里的组不再单起一层，字段并进上一层，名字是「组 · 字段」（`lib/form-renderer.ts` `flattensGroup`）。搜索框加「配置项」结果：按各表单字段的中文名、YAML 键匹配（`lib/settings-search.ts`），点了打开「高级配置」对应文件、开高级字段、展开沿途的组、滚到并标出那一项。`self.yaml` 不取、不进索引。
- **限制**：列表和映射行里的字段不进索引；列表行展开后的内容不受两层限制（行本身就是一层）。读不到的表单在结果下方写明哪几个文件搜不到。
- 验收：E2E `E5-3`（`clients/e2e/tests/e5-3-settings-search.spec.ts`），单测 `clients/web/test/settings-search.test.ts`，虚构数据。

### 飞书紧急卡带「在 App 里打开」，默认关（S7-M3，2026-12-05）
更新 §触6.3 系统通知（同步 `tech/07-clients.md`）：
- **缘由**：手机通知第一步先不上 FCM。紧急类本来就推飞书，在飞书卡上给一个打开 App 对应那张卡的链接，零新外部服务。
- **做法**（`hub/src/channels/feishu/cards.ts`）：待批的审批卡（等你回 `ask`、外发和其余审批；卡上写着有效期）多一个 `open_url` 按钮，链接 `untread://item/<类型>:<编号>`。只认 App 打得开的类型（`approval`、`thread`、`task`）和纯编号，`oc_`、`ou_` 这类飞书 ID 一律不进链接；已处理的卡不带。卡片正文、`personal` 的一句话都不变。
- **开关**：`channels.yaml` `feishu.app_links`，默认关。理由：从飞书进 App 是新入口；第二中继（S7-M2）开之前手机连不上主；桌面只认配对链接；自定义 scheme 按钮还没在真飞书上验。
- **App**：`item/[ref]` 等 `boot()` 读完配对再决定，没配对转配对页，配好回到那张卡。
- **没做**：推队列发飞书的那一行文字（`push/queue.ts` 经 `toOutlet` 发纯文本）不带链接；分拣提醒卡（别人在飞书里等我回）不带，它在飞书里回就行，App 的等你页也不列它。
- 验收：`hub/test/s7-app-link.test.ts`（卡含链接、不含 `oc_` 和正文、默认关时没有），Maestro `E7-6-deeplink`（深链冷启动、后台唤起进对应卡，未配对落配对页），虚构数据。

### 「等你 N」只有一个数：待批、外发异常、任务等我、事等我回合并计数（S1，2026-12-05）
更新 §触6.1 第 4 条：
- **缘由**：要我动的事散在对话页顶部条、办事 › 等你点头、侧栏后台任务、在办的事、飞书提醒五处；侧栏和 Dock 角标只数待批审批，任务等回答、事等我回、外发卡等授权都不计数，几处数字对不上。
- **改成**：`clients/web/src/lib/waiting.ts` 把待批的卡、外发异常（发送失败、通道未接、等授权 `awaiting_auth`、回执不明；我收起的不算）、任务等我（中断、久无输出、卡不在手上的提问）、事等我回合成一个有序列表和一个数，顺序是外发异常 → 待批 → 任务 → 事，同类新的在前。任务有待批的卡、事有待批的卡或父事已在列时不重复计。已批准、正在发出的卡不计数。
- 接入：Electron Dock 角标；`awaiting_auth` 的卡和发送失败一样留在对话页和办事页可见（`lib/approvals.ts`）；对话页顶部条显示「等你 N」和按类的一句摘要，点开列出全部（原来只列 3 张、只含审批，且排除了时间线里已有的卡），可滚动；办事页「等你点头」标签和页头用同一个数，卡下面列出任务和事。侧栏角标由 S6 接入（导出 `useWaitingCount(store)`）。
- **键盘**（`components/ApprovalCard.tsx`）：选中卡片后 A 批准这一张（和按钮同一个决定，不批量、不放宽任何审批）、R 打开拒绝原因（回车确认、Esc 回到卡）、J / K 或 ↓ / ↑ 换张，批完焦点落到下一张；只在卡片本身有焦点时生效，焦点在输入框或按钮上不触发；按钮上和卡底有快捷键提示。E2E 测试台加了假飞书通道（`feishu_channel`，什么也不往外发），用来造发出去和等授权两种结果。

### 客户端改写成现状：桌面是 `clients/web`，手机是三屏伴侣，两端共用 `clients/shared`（S8，2026-12-05）
更新 §触6.2、§触6.3、§触6.9（同步 `tech/07-clients.md`、`README.md` 的 clients 一行）：
- **缘由**：§触6.2、§触6.3 还写「一套 RN 界面，桌面用 RN Web 构建」。实际桌面一直加载 `clients/web`（React DOM + Vite，`desktop:web` 拷 `web/dist`），约 3.5 万行、迭代很快；`clients/app` 约 8 千行，按一套界面把手机追平维护不了。
- **改成**：两套界面，共用 `clients/shared`（连接、store、写操作、markdown 和 diff 解析、链接判定、设备密钥接口）。手机只做主对话、等你、任务进度三屏，设置、知识库工作台、回看全量、复杂排障留在桌面；真机跑不通时的备选是保留 Expo 壳和原生件、对话时间线换成内嵌 web 渲染。
- **§触6.3 没选的**：手机用 WebView / Capacitor 壳装 `clients/web` 不选，真实理由是桌面三栏要整体改响应式、还要另写安卓 bridge；PWA 仍不选（浏览器里没有可用的密钥存储）。
- **§触6.9**：「追平」只指桌面；桌面验收场景在 `clients/e2e`（Playwright，跑 `web/dist`，真中继和主，虚构数据）。
- `tech/07-clients.md`：目录补 `shared/`、`web/`、`e2e/`，框架、Electron 产物来源、CI 步骤改成现状，记下 `app.info` bridge 与 `install-local.ts`；`style-src 'unsafe-inline'` 的原理由（RN Web）已不直接成立，能否收紧另测。

### 停机错过的定时推送恢复后补发一次（S4，2026-12-05）
更新 §底4.1（同步 `hub/seed/config/jobs.yaml` 注释）：
- **缘由**：晚到 15 分钟以上的 schedule 一律记 `missed` 不跑，合盖过夜后早上的日运推送连着两天没收到。
- **补发**（`hub/src/timers/schedule.ts`）：只看最近一个已到期的周期，到期不满 12 小时就在恢复后补发一次，文本开头写「【补发：本该 MM-DD HH:MM 发，当时不在线】」，`job.<name>.last` 记 `catchup: true`，代码任务同样补跑一次并记录。去重键仍是 `任务名:原到期时间`，同一周期不会发两次。
- **仍记 missed**：更早的周期、超过 12 小时的，以及补发时已进入夜间静默、原定时间又不在夜里的非 `urgent` 对话类任务。补发遇到活跃静默窗口照常顺延，顺延上限从补发时刻起算。
- 回归用例 `hub/test/s4-timer-catchup.test.ts`，虚构数据。

### 寒暄不再变成事：纯问好、道谢、表情的事件压到「知道就行」并算噪音（S4，2026-12-05）
更新 §读3.2：
- **缘由**：两个人在群里互相问好、道谢，模型把它记成「要你回 / 要盯」，事件一直开着，自动整理据此建了事。
- **判定**（`isSmallTalk`，`hub/src/ledgers/events.ts`）：去掉 @、表情和标点后只剩寒暄词（你好、在吗、哈哈、谢谢、好的、收到、早、晚安、辛苦了……）或只有表情，算寒暄；带别的内容的不算。
- **分拣**（`hub/src/triage/triage.ts`）：事件里的消息全是寒暄时，等级压到「知道就行」，不起草不上报；只有 @ 了我的那条仍提醒，其余归档。
- **整理**：`isBroadcastNoiseEvent` 把全是寒暄的事件当噪音，自动整理两层都跳过，`watch` 也不再默认开着。
- 回归用例 `hub/test/s4-smalltalk.test.ts`，虚构数据。

### 提醒不再出现群 ID：按名字称呼地方和人，说清要回什么、回完会怎样（S4，2026-12-05）
更新 §读2.4：
- **缘由**：bot 入驻群的消息经事件推送入库，原始记录里没有群名和发送人名。分拣提示词的头一行因此写成 `群：oc_…`，模型把 ID 抄进摘要；提醒卡片显示「群 · ?」，转交主 agent 和起草的提示词也退回群 ID。
- **取名**（`hub/src/triage/names.ts`）：群列表 → 同群别的消息 → 私聊对方；人名查同一发送人别的消息；查不到写「未命名群聊」/「私聊」。`scrubIds` 把文本里残留的 ID 换成名字（人取不到名写「某人」，消息与话题 ID 去掉）。
- **接入**：`triageUserText`、事件入账（place / actor / summary）、`buildNoticeBatch`、`noticeText`、`escalate`、起草提示词与审批卡标题（`hub/src/triage/{prompts,triage}.ts`），早报与工具读到的 `eventLine`（`hub/src/ledgers/events.ts`）；飞书卡片出卡前再过一遍（`hub/src/channels/feishu/cards.ts`）。发送目标仍用原 ID，不受影响。
- **卡片上下文**：开着的要你回 / 拍板单独一行「要你回：摘要」，下引原话；末尾一句回完会怎样。
- 回归用例 `hub/test/s4-notice-names.test.ts`，虚构数据。

### 已回过的不再提醒「要你回」：停机期间的本人回复、话题回复与私聊引用（S4，2026-12-05）
更新 §读2.5「怎么关」：
- **停机 / 合盖超过 6 小时**：观察器原来只回看 6 小时，期间我在飞书里回的话整段丢掉，问题第二天仍出现在早报的「等你回」。现在别人的旧消息照旧不补，我自己的话按发送人往回补到 72 小时，补进来照常 `markReplied`（`hub/src/channels/feishu/observer.ts`）。
- **话题回复**：飞书消息有人回复后才带话题号，先入库的问题原消息没有，我在话题里回复因此谁也关不掉。我在不认识的话题里说话时，观察器用 `+messages-mget` 把这处还开着的问题再取一次，带上该话题号的补上 `thread_id`，每个话题每个进程只查一次，查不到维持原样（`threadRootCandidates` / `setMessageThread`，`hub/src/ledgers/events.ts`）。
- **私聊**：引用对方一句不算事的话、或在私聊的另一个话题里说，按「私聊里说的话算回应最新的一件」处理；引用别的问题仍只算那件，群里规则不变（`answerKind`）。
- 回归用例 `hub/test/s4-replied-closes.test.ts`，虚构数据。

### 外发卡批次汇总与「全部重试」（S3，2026-12-05）
更新 §底3.3（同步 `tech/02-protocol.md`）：
- **协议纯加法**：`protocol/api/read.ts` 新增 `ApprovalsDeliveryQuery`、`DeliveryItem`、`DeliverySummary`、`ApprovalsDeliveryRes`；`protocol/api/write.ts` 新增 `ApprovalsRetryStuckReq`、`ApprovalsRetryStuckRes`，`WRITES` 登记 `POST /api/v1/approvals/retry-stuck`（`confirmed`）；`protocol/schemas.ts` 登记两条路由。
- **后端（`hub/src/approvals.ts`）**：`deliverySummary()` 按客户端给的 `ids`（或近 24 小时 / `since`）汇总已批 `send` 卡的已发、在路上、卡住、可重试数与分组原因；`retryStuck()` 逐张调 `retryApproval()`，只收 `failed` / `unrouted` / `awaiting_auth`，`unknown`、`expired` 进 `skipped`，待批卡不在批次里。路由接在 `hub/src/api/index.ts`（读）与 `hub/src/api/writes.ts`（写，`client_ops` 幂等）。
- **不放宽审批**：「全部重试」不批准任何卡，每张照旧过 `retryApproval` 的准入与正文快照核对。

### 外发卡等授权续发：个人身份不可用时不算失败，授权后自动发一次（S3，2026-12-05）
更新 §底3.3（同步 `tech/02-protocol.md`、`tech/03-hub.md`、`tech/04-schema.md`）：
- **缘由**：4 天里 9 张外发卡只发出 4 张，原因是飞书个人身份授权缺失或过期；批准后才失败、失败后要逐张重试。
- **等授权态（`hub/src/outbox.ts`、`hub/src/channels/feishu/{plugin,user}.ts`、`hub/src/channels/types.ts`）**：以我名义发送先过原有逐项核对（核对不过照旧 `failed`），再探 user 身份（`userSendBlocker`，10 秒缓存；探测失败不拦）或识别授权类发送错误（`userSendBlockOfError`）。不可用时 `SendResult` 加法字段 `await_auth`，outbox 把行标 `awaiting_auth`、不计尝试次数；每 30 秒原地复查（不改状态、不刷事件），授权恢复后原行原 `idem_key` 发出一次；过 `send_by` 作废并回执原文。
- **客户端可见（协议纯加法）**：`Delivery` 新增可选 `reason`、`reason_code`、`action_hint`、`retryable`（`hub/src/approvals.ts` `deliveryInfo`，`hub/src/api/views.ts` 填入）；`bootstrap()` 的留置列表纳入 `awaiting_auth`；`POST /api/v1/approvals/:id/retry` 也收 `awaiting_auth`（立刻再问一次）。
- **回执与提醒**：进入等授权时落一条本地 `run_items`（`name='approval_delivery_awaiting_auth'`）；用户本人飞书私聊 30 分钟内只提醒一次。
- **不放宽审批**：仍一卡一批；只续发已批准的卡，正文、目标与幂等键不变。

### 贯通任务实时分步骤清单：三大执行器统一翻译与轻量折叠步骤条（#195，2026-12-04）
更新 `tech/02-protocol.md`、`tech/04-schema.md`：
- **协议纯加法与统一规范化（`protocol/plan.ts`、`protocol/node/v1.ts`、`protocol/api/entities.ts`、`protocol/schemas.ts`）**：定义极简 `PlanStep = { title, status: "pending" | "in_progress" | "done" | "failed" | "skipped" }` 与纯函数 `normalizePlanSteps()`（兼容 `completed`/`complete`/`done`、`in_progress`/`inProgress`/`running`、`pending`/`todo`、`failed`/`error`、`skipped`/`cancelled`，清理空白、裁剪标题与步数上限、防脏数据崩溃）。`/node/v1` `AgentEvent` 纯加法新增 `{ k: "plan", steps }`，`/api/v1` `Task` 实体纯加法新增可选 `steps?: PlanStep[]`。
- **三大执行器统一翻译（`node/src/adapters/{acp,codex,claude}.ts` + `hub/src/runner/agy-acp.ts`）**：ACP（含 `agy acp`）监听 `sessionUpdate === "plan"` 翻译 `entries`；Codex 监听 `turn/plan/updated` 翻译 `plan` 数组；Claude Code 识别 `TodoWrite` 工具输入中的 `todos` 上报 `k: "plan"` 并抑制对应的 `tool_start`/`tool_end` 原始 JSON 噪音。
- **Hub 持久化与原地覆写推送（`hub/src/db/v5.sql`、`hub/src/tasks/engine-events.ts`、`hub/src/api/views.ts`、`hub/src/items.ts`、`hub/src/dispatch.ts`、`hub/src/api/pump.ts`）**：SQLite v5 迁移为 `tasks` 新增可选列 `steps_json`；后台任务收到 `k: "plan"` 时打码后整表覆写 `tasks.steps_json` 并 `emit("task", id)`（`lens` 私有任务跳过不落外显）；主对话 `agy-acp` 收到 `plan` 时经 `itemUpsertPlan()` 原地覆写同一 run 的单一 `kind = "plan"` 行并即时唤醒事件泵，刷新或重连不丢进度也不刷屏历史。
- **客户端轻量折叠步骤清单（`clients/web/src/lib/task-steps.ts`、`clients/web/src/components/TaskStepsCard.tsx`、`ChatTimeline.tsx`、`TaskStatusCapsule.tsx`、`TaskInspector.tsx`）**：新增无空占位组件 `TaskStepsCard`（单行折叠头 `步骤 2/5 · 正在核对协议变更 ▾`，展开呈现 `✓ / ● / ○ / ✕ / –` 轻清单）；在主对话时间线贴合 #194 无边框 WorkLog 风格置于对应轮次上方（不打断连续工具组），在 `TaskStatusCapsule` 副标题展示当前步骤摘要（如 `运行中 · 步骤 3/5：跑单测`），并在 `TaskInspector` 顶部展示完整实时步骤清单；移动端 `Timeline.tsx` 同步兼容 `kind = "plan"`。纯展示与进度同步，不触碰任何 D 级权限或审批闸门。

### 轻量配置驱动「专项幕僚」：大秘书点将与侧栏直连两用合一（#189 / PD-05，2026-12-04）
更新 §办1.5、§触6.5（同步更新 `tech/02-protocol.md`、`tech/04-schema.md`）：
- **声明式配置与安全放宽守卫（`config/specialists.yaml`）**：新增 `hub/src/config/specialists.ts` 与 `hub/seed/config/specialists.yaml`，接入 `SCHEMAS`、`FORM_SPECS`（支持 `optionsFrom: "mcp_servers"` 与 3 步向导，设置页开箱呈现图形表单）、`load.ts`、`seed.ts`（预建 `agent-home/specialists/`）与 `widening.ts`。角色支持 `id`、`name`、`description`、`instructions`（内联文本或 `agent-home/specialists/<id>.md` 单级相对路径，硬拦截 `..`、绝对路径、反斜杠、非 `.md` 与 symlink 逃逸，上限 64 KiB）、`domain`（默认 `work`）、`readonly`（默认 `true`）、可选 `agent` / `tier` / `mcp_servers`（默认 `[]`）/`enabled`（默认 `true`）。新增/修改/重启用角色时，凡将 `readonly` 设为 `false` 或将 `domain` 放宽为 `personal`，均触发 409 `need_ack` 二次确认与管理群通知。
- **两用合一运行时（零新 Agent Loop，AR-03/AR-04）**：
  - **大秘书点将**：`hub/src/runner/prompt.ts` `liveTasksSection` 注入已启用的专项幕僚清单（`others` 严格返回空串，`system` 或共享场所隐藏 `personal` 角色）；`hub/src/tools/tasks.ts` `task_start` 新增可选 `specialist` 参数，校验存在与启用、阻止共享场所点将 `personal` 角色或把 `work` 角色挂到私人事项、将 `instructions` 注入任务 `context`、对 `readonly: true` 强制锁死 `permission: "strict"` 并在节点工具层（`hub/src/tasks/tools.ts`）拦非只读工具、按 `mcp_servers` 白名单过滤外部 MCP（`hub/src/runner/mcp-inject.ts`，只读模式同步剔除 `write_capable` 服务），完工后复用 #186 闭环自动回告主对话。
  - **侧栏直连对话**：协议纯加法扩展 `Thread.specialist_id`、`ThreadCreateReq.specialist_id`、`OptionsFrom.mcp_servers` 及 SQLite v4 迁移（`ALTER TABLE threads ADD COLUMN specialist_id TEXT`）；`hub/src/api/writes.ts` 校验 `specialist_id` 并锁定 `domain`；`hub/src/api/auto-title.ts` 跳过专项线程防误改标题与域；`hub/src/dispatch.ts`、`hub/src/runner/prompt.ts`、`hub/src/tools/{registry,builtin,kb}.ts`、`hub/src/ledgers/tools.ts` 与 `hub/src/runner/agy-permission.ts` 协同实施角色指令注入、可选 `tier` 路由、缺失/禁用 fail-closed、`work` 域严格隔离 `self/practice.md` / `VOICE.md` / `USER.md` / `MEMORY.md` / 个人 `learned` / 个人知识库与时间线，以及 `readonly: true` 双层只读工具与 MCP 白名单约束。
- **客户端极轻呈现**：`clients/web/src/lib/sidebar-topology.ts`、`WorkbenchSidebar.tsx`、`App.tsx` 与 `ChatView.tsx` 复用 `GET /api/v1/config/specialists.yaml/form` 与 `onOpenSettings('config', { configFile: 'specialists.yaml' })`，在对话侧栏新增可折叠「专项幕僚」分区与安静的「+ 新建专项角色」入口（专项直连线程归入本分区、不混入「话题与主线」），会话顶栏显示角色徽标、只读/可写与工作域/私人域提示条，严守零原始 HTML 与 PD-02 称谓规范。
- **零默认放宽核对**：默认只读且工作域隔离，未放宽任何既有权限、L2 外发审批或密钥只写不读底线。

### 私聊自动起草回复与飞书 2.0 分拣提醒交互卡片（#164，2026-12-04）
更新 §读2.1、§读2.2、§读2.4：
- **放开飞书私聊（`feishu:p2p`）自动起草回复**：
  - `sources.yaml` 新增 `feishu.draft.{group, dm}` 配置开关（`schemas.ts` / `load.ts` / `form-specs.ts` / `seed`，默认均为 `true`，向下兼容）；`triage.ts` 解除 `feishu:p2p` 强降级为 `notify` 的硬编码，允许群聊与私聊按开关进入 `triage.draft()`，`source:*` 信息源继续保持仅 `notify` 不自动起草。
  - `prompts.ts` 的 `draftSystem`、`voiceFor` 与 `triage.ts` 起草上下文按 `surface` 区分私聊与群聊语境，并由 `dispatch.ts` 传递真实 `surface`（保持 `others` 列只读范围、`work_only` KB 边界与 L2 发送审批底线，必须用户点「发送」才经 `sendAsUser` 发出，绝不直发）。
- **分拣提醒升级为飞书 Card JSON 2.0 交互卡片**：
  - `prompts.ts` 新增 `buildNoticeBatch()`（遵守 §读5.1 过滤私人事项标题）保留 `noticeText()` 纯文本降级；`cards.ts` 新增 `triageNoticeCard()`（顶栏按最高优先级着色 `red`/`orange`/`blue`/`green`、`text_tag_list` 计数、按「事」分块、灰色元信息行、原话引用、`hr` 分割线与 `open_url` 原对话跳转）；`main.ts` `deliverTriageNotice()` 按出口分流（飞书走 JSON 2.0 卡片，客户端及其他非飞书通道走纯文本降级）。
  - `actions.ts` 与 `card-rows.ts` 新增 `k: "notice"` 回调路由（强制二次校验操作者为 `people.yaml` 本人，非本人硬拒）：支持「起草回复」（按需调 `triage.draft()` 出 L2 审批卡，含防并发与已有审批去重）、「已回复」（调 `eventAction(..., { state: "done" })` 写 `matter_ops` 审计并原地 `patchCard` 刷新）、「不是事 / 忽略」（调 `eventAction(..., { state: "dropped" })` + 复用 #161 `recordCorrection` 同步写入 `signals` / `eval_cases` / `learned_items` 学习闭环并原地刷新）。
- **起草审批卡同步美化**：`approvals.ts` `cardOf()` 纯加法附带 `send_meta`（保持既有 `lines`/`options` 完全兼容），`cards.ts` 新增 `renderSendApprovalCard()` 用分块/引用/`hr` 与折叠近期对话清晰区分对方原话与建议草稿，提供 `[发送]` `[改一改]` `[不用回]` `[打开原对话]` 按钮并保持 `{k:"appr", id, v, o}` 回调兼容。

### 主 Agent 升级为「大秘书 / Swarm 总控」：补齐 `task_*` 工具、实时态势与完工自动回告（#186 / PD-04，2026-12-04）
更新 §办1.2、§办1.3、§底3.1：
- **主 Agent 任务编排工具（`hub/src/tools/tasks.ts`，接入 `hub/src/main.ts`）**：
  - `task_start({ goal, context?, repo?, node?, agent?, matter_id?, permission? })`（L1，仅 `typed` 列可用）：自动绑定当前 `ctx.lane` 为 `origin_lane` 及 `origin_turn_json`，未显式传 `matter_id` 时自动继承当前 thread 的 `matter_id`（共享场所严禁绑定 `personal` 事项）；支持同轮并发多次调用、立刻返回 `task_id` 与节点/执行器不阻塞主对话；不主动放宽 worker 默认 `permission`。
  - `task_list({ status?, limit? })`（L0 只读，`typed` 与 `system` 可用，`others` 与 `triage-draft` 不可用）：查询运行中/等待中/近期完成后台任务、状态、节点/执行器、耗时、待处理审批卡、关联 PR 链接与交付摘要；排除内部 `lens` 任务，并在非私密轮次隐藏关联私人事项的任务。
  - `task_steer({ task_id, message })`、`task_stop({ task_id })`、`task_cancel({ task_id })`（L1，仅 `typed` 列可用）：复用 `TaskEngine.steer / stopTurn / cancel`；`task_steer` 传 `refuseWaiting: false`，严格遵循 §办3.3/§办3.4，绝不代答或拒掉用户的待处理权限/提问卡。
- **实时节点/任务态势与大秘书分工提示（`hub/src/runner/prompt.ts`、`hub/src/dispatch.ts`）**：
  - 新增 `liveTasksSection(db, nodes, col)`（对齐 `liveSourcesSection`，零秘密、`others` 严格返回空串）：列出在线节点与就绪执行器、运行中/等待用户处理的后台任务（ID、目标、状态、耗时、待处理卡片）。
  - 在 `col === "typed"` 系统提示词注入 PD-04 大秘书分工指引（轻活与只读核实直接做，耗时执行与并行多线活迅速 `task_start` 派后台 Worker，全量采用「用户/你」称谓，遵循 PD-02）。
- **Worker 完工 / 失败自动回告主 Agent（`hub/src/tasks/engine-finish.ts`、`hub/src/tasks/engine-session.ts`、`hub/src/tasks/engine.ts`）**：
  - 在 `handleTurnEnd()`（及非离线启动即失败路径）中，对非 `lens` profile 且带合法 `origin_lane`（排除 `task:*`、`draft:*`）的任务，当状态转为 `done` 或 `failed` 时，抽取交付摘要（优先 `result_json.summary`，回落最近 assistant 输出 / 错误摘要 + 关联 PR 链接），按幂等键 `task:<id>:attempt:<attempt>:turn:<turn>:<status>` 写入 `ingest(db, { lane: origin_lane, kind: "task", source: "task_done", source_msg_id })` 并 `kickInbox()` 自动唤醒原对话主 Agent（以 `system@task` / `system` 列执行，天然阻断递归派活死循环且精准回落原对话 `turn`）；用户主动 `task_stop` 不误报完工。
- **零放宽红线核对**：未放宽任何 D 级权限、worker 权限策略、密钥只写不读、L2 外发审批或 `self/` 隔离规则；相比旧 §底3.1 草表，将 `task_start / steer / stop / cancel` 从 `system` 列收紧为仅 `typed` 可用。

### 对话内纠错销单、纠错进学习，私聊连发漏关与闲聊误立事（#161，D 级：信号定义，2026-12-04）
更新 §读2.5、§读2.7、§进2.2：
- **主 agent 工具**（owner 会话）：`event_resolve`（`event_update` 的实现）、`matter_update`（close / merge / attach / detach / rename）、`op_undo`；都走 `matter_ops`，可撤销；不在我的私聊或客户端时不碰私事。
- **纠错进学习**（原 §读2.7「等我定」，这次按 #161 定）：对话里的纠正写 `signals(owner_correction)`、`eval_cases(kind=triage, src=owner@chat)`、`learned_items(kind=triage_rule)`；规则立即进分拣提示词，可否掉，撤销操作即撤回。回放里 `expected=ignore` 被提起算多。
- **`markReplied`**：私聊里引用回复一条，同一轮的兄弟一起关（同一人 ±3 分钟或同一件事、在回复之前、中间我没说话）；群里不变。
- **分拣**：输入带回复指向和非文本类型；提示词加吐槽 / 反问归 ignore、连发碎片合成一个事件。

### 对话自动取名覆盖飞书工作群话题，补齐存量（#170，2026-12-03）
更新 §触6.5：
- **auto-title 进 main**：hub 部分（`hub/src/api/auto-title.ts`、`Dispatcher` 的 `onRunDone`）随这次合入；客户端那半（`WorkbenchShell`）不在这次。
- **覆盖 `feishu:wb:*`**：工作群话题和 `console:t:*` 一样 run 结束后用 light 档取名。输入取 inbox 前两条非命令行，带上首帖 `root_context`；回复认 outbox 的 `text` 和流式卡片正文。材料包在 `<untrusted>` 里。GitHub Issue 同步帖起成「#编号 简短标题」。飞书镜像挂事项只写 `matter_id`，不改 `kind`、`domain`，候选里没有私事。
- **存量补齐**：`backfillUntitled(limit = 20)` 串行补 `open` 且标题为空的这两类 thread，`last_item_at` 倒序；主启动 8 秒后后台跑一次，关停时停下。
- 主线优先（#160）还没接到 auto-title 的候选里，另开。

### 主线作为 Project 管理（#160，2026-12-03）
更新 §读3.1、§读3.2（同步更新 `tech/02-protocol.md`）：
- **协议纯加法**：`PATCH /api/v1/threads/:id` 加 `matter_id`（null 解绑），只有 `console:t:*` 对话能改挂，工作对话挂私事 409；新增 `POST /api/v1/matters { title, parent_id?, domain?, why? }` 亲手开主线或子事（子事跟主线 domain、只一层），记 `matter_ops` kind `create`，可撤销。
- **工作台**：「在办的事」默认按主线分组（可切回按状态），主线卡片可折叠，显示子事数、对话数、最近动静；可移入 / 移出主线、建主线和子事、从主线或子事发起绑定的新对话。对话头可改挂主线 / 子事；侧栏按主线分组时标出对话挂的子事。
- **整理主线优先**：模型输入先列打开的主线和子事，`new_matters` 可带同 domain 的 `parent`；规则兜底按标题 / keys 找唯一明确的同 domain 主线挂成子事。签名前缀升为 `v3:auto_tidy`。auto-title 还不在 main 上，主线优先留到它合并时一起做。

### 三层权限切分：定时任务只读原生/MCP 放行与 triage-draft 修复（#162 / AR-07，D 级权限变更，2026-12-03）
更新 §办3.2、§底3.1、§底3.8（用户亲自拍板记录于 `AR-07`）：
- **`mcp.yaml` 新增 `allow_in_jobs`（默认 `false`）**：在 `schemas.ts` / `load.ts` / `form-specs.ts` / `widening.ts` / `hub/seed/config/mcp.yaml` 补齐 `allow_in_jobs` 布尔授权开关；`allow_in_jobs` 从 `false` 变为 `true`，或对已开启 `allow_in_jobs` 的服务改动 `command` / `url` / `args` / `headers` / `env` / 密钥引用 / `host_env_refs` / `write_capable` 均触发 409 `need_ack`。`mcp-inject.ts` 按三层列隔离编译：`typed` 维持现状；`system` 仅注入 `enabled && allow_in_jobs === true && !write_capable` 的只读外部 MCP（保留 `ownSecrets()` 与 6 个保留名硬拦截）；`others` 与 `offline: true` 始终 0 外部 MCP。
- **`agy-acp.ts` 非 `typed` 强制隔离本机定制与泳道重建**：启动 `agy acp` 时当 `col !== "typed"` 强制追加 `--include-default-customizations=false`（忽略全局 `include_default_customizations`），杜绝本机 `~/.gemini` 裸 `untread-kb` 或个人插件泄露给 `system` / `others` / `draft` 轮次；将 `col` 与实际生效的 `includeNative` 纳入 `declaredToolSig`，切换列时销毁旧暖进程防止串用定制或 `sessionAllow`；同步传递当前轮次允许的 `allowedSystemMcpIds` 至权限判别。
- **`agy-permission.ts` 拆出 `system` 只读层（fail-fast，绝不弹挂起审批卡）**：保留 `ownTool` 优先与 `others` 硬拒绝；`col === "system"` 先强制过 `guardNative`（硬红线、`self/`/`self.yaml`/`private/body` 隔离、Hub 内核状态目录均硬拒，绝不降级成审批卡），随后仅放行只读原生工具（`read`/`search`/`fetch`/`think`）、经 `guard.ts` `isReadOnlyCommand()` 校验且无危险命令/写重定向的只读 `execute` 命令，以及命中当前轮次 `allowedSystemMcpIds` 且 `!markedWrite && !MCP_WRITE.test(...)` 的只读外部 MCP；其余所有写/删/改/未授权操作一律 fail-fast 硬拒，引导改用 UnTread 草稿或审批卡工具。
- **修复 `triage-draft` 查工作背景（仅限 `draft:*` + 强制 `work_only`）**：`kbScopeFor(col, lane, db)` 仅对 `col === "others" && lane.startsWith("draft:")`（输出永不直发、必走 L2 发送审批卡）返回强制 `"work_only"`，真实外部聊天仍返回 `null` 硬拒绝；`registry.ts` 保持 `kb_*` 的 `cols.others === false`（`toolsFor("others")` 绝不暴露 `kb_*`），新增 `allowInDraft` 与 `toolsForDraft()` 专供 `dispatch.ts` `#draft()` 使用并补齐 `ctx.kbNodes` 透传，构成工具暴露 + `callTool` + `kbScopeFor` 三重防线。
- **四条硬底线完整保留 & 后续边界**：密钥只写不读、对外发消息必走 L2 审批卡、`self/` 与生辰不进群与定时任务、禁止未授权写入/删除四条底线丝毫不松；按 `people.yaml` 分人差异化权限留待后续迭代单独规划。

### Orca 式单一真相 MCP 清单跨引擎下发与本机存储分项观测/缓存清理（#145，2026-12-03）
更新 §办3.2、§底3.9（同步更新 `tech/02-protocol.md`）：
- **单一真相外部 MCP 清单（`mcp.yaml`）**：复现既有 `SCHEMAS` / `FORM_SPECS` / `widening()` 配置闭环，新增独立 D 级配置文件 `mcp.yaml`（`inject_untread`、`conflict_policy: untread|native`、`soft_tool_limit` 及 `servers` 列表），支持 `stdio` 与 streamable `http` 外部 MCP 服务、按引擎过滤、单轮工具数软提醒及 409 `need_ack` 放宽确认。凭证仅按名称引用 `secrets.env`（`secret_env`、`secret_env_map`、`bearer_secret`，仅限主进程同机使用）或节点本机环境变量名白名单（`host_env_refs`），Schema 与运行期统一复用 `ownSecrets()` / `isOwnSecret()` 硬拦截明文密钥、URL 内嵌密码、保留名（`untread`/`ut`/`sbot`/`untread-kb`/`ut-kb`/`sbot-kb`）及全部主进程自有密钥（含模型端点 `key_ref`、`FEISHU_*`、`FCM_*`、`RELAY_TOKEN`），并纳入 `secrets-edit.ts` `usedBy()` 追踪。
- **跨引擎自动下发与零落盘安全边界**：不在 Hub 内自建 MCP Client 执行栈、不新增 `ApprovalKind="tool_exec"`。新建 `hub/src/runner/mcp-inject.ts` 与 `node/src/adapters/mcp-translate.ts`：主对话 `agy-acp` 仅在 `col === "typed"` 下发外部 MCP 并纳入无密钥热重载签名；节点任务 `TaskEngine` 在 `#open()` / `#turn()` 仅传静态非密 `env` + `host_env_refs` 键名列表（Hub `secrets.env` 永不跨网传远端节点），Node 侧每次启动/`#revive()` 实时从节点自身 `childEnv()` 解析 `host_env_refs`（`sessions.json` 只落规范绝不落解析值），断网镜头（`offline: true`）若收到非空 `mcp_servers` 直接 422 拒绝。四类适配器按原生协议翻译并保留本机原装 MCP（按同名去重）：ACP/Agy 走 `mcpServers`；Claude 走 `0600` 临时 `--mcp-config` 文件且具四重清理（不入 `allowedTools`）；Codex 走强正则校验后的 `params.config`；Pi 走 `UT_NODE_PI_EXTRA_MCP` 扩展注册。外部前缀工具在 `agy-acp` 与 `acp.ts` 中严禁落入裸名匹配绕过审批，严守 `PD-01`。
- **本机存储分项观测与 Hub 侧白名单缓存清理**：`protocol/api/status.ts` 纯加法新增 `StorageRes` / `StoragePruneRes` 及 `GET /api/v1/system/storage`、`POST /api/v1/system/storage/prune`（`confirmed` + `client_ops` 幂等）。新建 `hub/src/storage.ts` 实现防 symlink 环有界目录扫描与 `assertPrunableTarget` 双重红线守卫，清晰区分「主权核心（迁 VPS 必带）」（`ut.db`、`agent-home/`、`config/`、活跃 `blobs/`）、「本机加密备份」（`backup-staging/` 有效 `.tar.age`/`.sha256`）与「本机可重建索引/缓存」（`kb.sqlite` 仅只读统计、孤儿载荷、临时残片、旧日志与会话附件）。严守 AR-02 物理双库只读边界：Hub 永不以可写模式打开 `kb.sqlite`，`pruneStorage` 仅回收 Hub 侧白名单缓存（>24h 孤儿 blob、>24h `.collect-*`/`*.tmp-*` 残片、>7d 轮转旧日志且硬排除 `hub.log`/`relay.log`、>24h 会话附件副本及 `cleanupHourly`/`cleanupDaily` 历史行），100% 不触碰任何主权数据、有效加密备份与 `kb.sqlite`。桌面端 `StatusPane.tsx` 新增紧凑「本机存储与缓存清理」卡片与释放字节回显（零原始 HTML、不改 4 主分区导航）。未放宽任何既有外部发送闸门或四条硬底线。

### Markdown 受控渲染本机绝对路径图片（#143，2026-12-03）
更新 `tech/02-protocol.md`、`tech/07-clients.md`：
- **协议纯加法与 512 KiB 分片契约**：新增 `protocol/api/local-image.ts`（`LocalImageQuery`、`LocalImageRes`、`LOCAL_IMAGE_MAX_BYTES = 10 MiB`、`LOCAL_SVG_MAX_BYTES = 1 MiB`），在 `protocol/schemas.ts` 注册 `GET /api/v1/local-image`（`BLOB_CHUNK = 512 KiB` 分片 + 弱 `etag`/`if_match`，确保单帧 JSON 稳低于 Noise `FRAME_MAX` 1 MiB）。
- **Hub 7 步纵深防御只读代理**：新增 `hub/src/api/local-image.ts` 并挂载至 `/api/v1`。每次分片请求无状态复核：`client` 角色与生产态 `devices` 存活校验（`node`/未配对/已移除设备一律 403）、扩展名白名单与词法根目录/敏感目录前置拦截（消除 403/404 存在性探测侧信道）、`realpathSync.native` 符号链接解析与大小写不敏感黑名单二次校验（硬拒 `~/.ssh`、`~/.gnupg`、`~/.aws`、`~/.kube`、`~/.lark-cli`、`~/.feishu`、`~/.config/lark*`、`~/.config/gh`、`~/.config/{ut,sbot}/keys`、`~/Library/Application Support/UnTread`、Hub `keys/`、`secrets.env`、`config/`、`db/`、`blobs/`、`agent-home/{self,body,private}/` 及任意 `.env`）、`lstat` + `O_NOFOLLOW | O_NONBLOCK` + `fstat` dev/ino 防 TOCTOU 与 FIFO 阻塞、光栅魔数强校验及 SVG 四重 Fail-Closed 静态审计（零 `<script>`、零事件属性、零 `<!DOCTYPE>/<!ENTITY>`、零外部 URL 与 `<?xml-stylesheet?>`）。
- **Web/桌面端受控内联渲染与 Electron 同源 `blob:` 放行**：新增纯 TS `clients/web/src/lib/local-image.ts`（路径/本地 `file://` 解析与单次 percent-decoding、分片拉取、并发去重、引用计数与空闲 LRU `revokeObjectURL` 缓存池）及 `clients/web/src/components/LocalMarkdownImage.tsx`（仅渲染 `startsWith('blob:')` 图片，流式未闭合时等待，失败展示纯 React 占位卡片、原路径与重试按钮；远程 `http(s)`、`//`、`data:` 图片继续 100% 保持静态占位零外部请求）。Electron `clients/desktop/protocol.ts` 将 CSP `img-src` 扩充为 `'self' data: blob:`，`clients/desktop/main.ts` `webRequest` 仅放行同源 `blob:ut-app://app/`，保持 `--selftest` `external: []`、`cspErrors: []`。

### 需要跟进事项的自动整理重构与「等你 / 等对方」活状态追踪（#136，2026-12-03）
更新 §读2.5、§读3.2（同步更新 `tech/02-protocol.md`）：
- **打破 0 事项冷启动死锁与两层协同自动整理**：拆除 `hub/src/ledgers/tidy.ts` `if (!matters.size) return 0` 短路并升级签名版本前缀 `v2:auto_tidy`，落地「Layer 1 确定性轻量规则 + Layer 2 模型语义聚类」两层协同引擎与模块级单飞防重入锁。支持 1 次高信号待办或 2 次同话头讨论自动成事、精确/高相似自动归入已有事项及绑定独立桌面话题线程（`console:t:*`，绝不触碰 `console:main` / `feishu:dm:owner` / `task:*`）；自动建事严守只写客观标题、`## 关键人`、`## 事实盘点`，`close_condition` 保持 `null`、`## 发心` 与 `## 方向` 100% 留空；跨已有主线合并与归属歧义仍留 `matter_reviews` 轻问。接入 Hub 启动 6s 存量补跑、Triage 高信号防抖/冷却触发、定时 `matter_review` 与客户端 `POST /api/v1/tidy/run` 四路触发，全链路写入 `action_traces`（`category='triage'`，模型失败降级时终态为 `done` 不误亮红灯）。
- **播报噪音过滤与 100% 可撤销 / 放下防复活闭环**：`hub/src/ledgers/events.ts` 新增确定性播报噪音识别（`isBroadcastNoiseEvent`、`autoTidyFingerprints`、`isMutedByDismissal`），在入库、`topicCandidates` 与自动整理三处共同拦截机器播报与定时统计日报；`hub/src/ledgers/matter-ops.ts` 新增可逆 `autoCreateMatter` / `autoAttachToMatter`，撤销 `auto_tidy` 操作或将事项标为 `dropped`（放下）时收口挂靠 `open` 事件并写入 `dismissals(kind='auto_tidy')` 杜绝重建，撤销放下或恢复后自动 `lifted`。
- **`watch` 不沉底与「等你 / 等对方」精确追踪**：非噪音 `watch` 事件入库默认 `state='open'`，`needsHim` 保持仅限 `reply|decide` 不造成提醒轰炸；`markReplied` 仅关闭 `reply|decide` 防止本人回「好的」误关 `watch`；新增 `settleProgressedWatches` 在对方推进新 `reply/decide/decision` 时自动收口旧 `watch` 并写可撤销 `matter_ops`；事件状态变化通过 `touchEventMatters` 实时发出 `matter` 流帧；`matter-timeline.ts` 的 `waiting` 纳入 `open watch`。
- **协议纯加法与桌面端克制呈现**：`Matter` 新增 7 个可选跟进与自动整理字段，`protocol/api/ledgers.ts` 新增 `TidyRunReq`/`TidyRunRes` 并注册 `POST /api/v1/tidy/run`（`confirmed`）；`clients/web` 在「在办的事」落地「等你处理 / 等对方 / 进行中 / 先搁着」四档分组卡片流、顶栏「立即整理」按钮与结果提示条、卡片一键「撤销 / 放下」及收件角标去噪；`MatterDetailView` 保持「发心」留白，右栏新增「等你 / 等对方」明细与一键收口、`放下此事`、`撤销自动整理`。未修改 SQLite 表结构，未放宽任何外部发送闸门或 D 级红线。

### 桌面端三段式审批卡与外发失败留置/救急回执（#125，2026-12-03）
更新 §底3.3（同步更新 `tech/02-protocol.md`）：
- **协议与受控重试接口（严格加法）**：`protocol/api/write.ts` 新增 `ApprovalRetryReq` 并在 `WRITES` 注册 `POST /api/v1/approvals/:id/retry`（`confirmed + locked`），同步登记至 `protocol/schemas.ts`。后端 `hub/src/approvals.ts` 实现 `retryApproval`，仅本人客户端可调用，对已批 `send` 卡在 `outbox.status ∈ {failed, unrouted}` 时原地 `UPDATE` 原 `outbox` 行重入队（保留原 `id` 与 `idem_key`，绝不插入第二行、绝不篡改已批准正文与目标，必要时同步续期 `send_by` / `expires_at`），写入 `action_traces` 留痕并通过 `triggerOutbox()` 即时唤醒投递；对 `unknown`、`sent`、`queued`、`sending`、`streaming`、`expired` 及非 `approved` / 非 `send` 卡按状态准入矩阵硬拒（409/410/400/404/403），严守 §底3.3。
- **终态失败主动回执与四重防死循环**：`hub/src/main.ts` 挂载 `outbox.onSettled` 到 `handleApprovalDeliverySettled`。已批 `send` 结算为 `failed` / `unrouted` / `unknown` 时，直接落盘本地 `run_items`（`kind='notice', name='approval_delivery_failed'`，仅投递原客户端安全线程或回退 `console:main`，绝不发进外部群）并在飞书通道健康且存在用户本人私聊时补发带直白失败原因与已批准原文的私聊通知；以源头隔离锁、单周期 `cycle_ts` 幂等锁、本地零网络落盘与故障通道短路四重守卫杜绝死循环与刷屏。
- **后端留置与事件收口守卫**：`hub/src/api/index.ts` `bootstrap()` 纳入近 7 天内未送达的已批 `send` 卡；`hub/src/ledgers/events.ts` `settleFromApprovals()` 收紧为无关联 `outbox` 行或已 `sent` 才关闭待回事件，避免投递失败时静默关单。
- **桌面端三段式审批卡与五态留置救急**：新增纯逻辑层 `clients/web/src/lib/approvals.ts` 与 `clients/app/src/conn/actions.ts` `retryApproval`；改造 `ApprovalCard.tsx` 为外发卡提供「背景上下文（含 `LinkGate` 原消息跳转、原话、可展开近期语境）/ 准备发给谁与原文（身份胶囊、单键复制原文、承诺检测提醒）/ 批准或不批的后续」三段结构与五种投递态救急横幅（`failed`/`unrouted` 高亮红条 + 重试发送 + 一键复制 + 手动收起；`unknown` 琥珀警告条严禁重试按钮）；在 `WorkView.tsx` 与 `ChatView.tsx` 最小侵入接入留置态过滤、签名级收起（`localStorage` 失败显式告警）、异常红标与对话流失败回执复制按钮。不放宽任何 L2 外发闸门与权限。

### 胶水层行为全过程可审计与可视化（#117，2026-12-03）
更新 §底3.9（同步更新 `tech/03-hub.md`、`tech/04-schema.md`）：
- **统一只追加行为审计账本**：新增 `hub/src/db/v3.sql`（`action_traces` STRICT 表及 4 个查询索引，纳入 `cleanupDaily` 30 天滚动清理）与 `hub/src/audit/traces.ts`（`recordTrace` 防抛错、自动过滤密钥/敏感字段、对 `queued`/`blocked`/`failed` 强制保证非空可读 `blocker_reason`、规范化 `trace_id` 避免路由特殊字符，提供按 `trace_id` 聚合查询 `listTraceGroups`、时间线下钻 `getTraceTimeline` 与阻塞计数 `countActiveBlockers`）。
- **6 类胶水链路全过程留痕**：覆盖 `triage`（飞书观察器授权/群审/跳过/reaction 自动关闭与分拣定级、入账、起草/升级耗时与原因）、`push`（推送队列入队/夜间或省心延后/配额/投递、发件箱路由/缺 `admin_chat` 或插件阻塞/重试失败、`chat:admin` 回退用户私聊、定时器 `quiet_defer` 顺延与收口）、`approval`（起草、不可用草稿降级校验、决定越权拦截、批准/拒绝/作废/过期与回执）、`lens`（入队、执行器就绪检查未就绪时写 `blocked` + `action_hint=settings:models`、选中执行器、耗时与成功/失败落账，不落生辰或解读全文）、`task`（派发、422 不可用执行器阻塞、`waiting_node` 离线等待、权限门禁卡、工具错误/CI 门禁、终态耗时与 PR 引用）、`guard`（工具列拒绝、`selfGuard`、`commandGuard` 及原生 `agy-permission` 放行/拦截/审批卡结果，不落原始命令或私密正文）。
- **协议与只读 API（严格加法）**：`protocol/api/traces.ts` 新增 `ActionTraceStep`、`ActionTraceSummary`、`TracesRes`、`TraceDetailRes` 并注册到 `protocol/schemas.ts`；`hub/src/api/index.ts` 新增 `GET /api/v1/traces` 与 `GET /api/v1/traces/:traceId`（只读，`node` 角色 403），`GET /api/v1/status` 可选增量附带 `trace_summary`。
- **桌面端克制审阅入口**：保持 4 主分区不变；新增 `clients/web/src/components/ActionTracePanel.tsx` 与 `InspectorPane` `trace` 下钻时间线，默认高亮 `blocked`/`failed` 并附一键跳转配置入口，已完成步骤默认折叠收纳；接入 `WorkView` 顶部运行状态胶囊（`work-trace-pill`）与 `设置 › 状态`（`StatusPane`）区块。未放宽任何权限、审批、守卫或 D 级红线。

### 解耦镜头（Lens）与 Worker 执行器绑定，接入一等 `agy` 节点适配器（#116，2026-12-03）
更新 §办1.1、§办3.1、§办3.2 与 §参3：
- **协议只增不减**：`protocol/node/hello.ts` 新增 `AgentProbe`，在 `Hello` 增加可选 `agent_probes`、在 `AgentInfo` 增加可选 `offline`；`protocol/api/entities.ts` `Node` 透出可选 `agent_probes`；`protocol/api/itself.ts` `ModelsRes` 增加可选 `executors`；`protocol/api/ledgers.ts` `LensesRes` 增加可选 `executor` 实时状态。
- **节点层一等 `agy` 与全量探测**：`node/src/adapters/index.ts` 查找裸命令时自动补齐 `~/.local/bin`、`/opt/homebrew/bin`、`/usr/local/bin`、`~/.npm-global/bin` 并解析绝对路径；接入一等 `agy` 适配器（`agy acp --stdio`，加入 `OFFLINE` 集合），断网镜头模式自动追加 `--include-default-customizations=false`，且在 `session/request_permission` 仅放行本次 `kb_read` / `submit_reading`（扩展匹配 `sbot:` / `ut:` / `mcp__sbot__` / `mcp_sbot_` / `Run MCP tool` 及 session 工具名，且阻止原生写/执行工具伪装），其余一律 `reject_once` 硬拒不发审批卡；修复 `claude` 未显式配 `bin` 时漏查本机 CLI 的探测缺陷，找到 CLI 但缺 `@anthropic-ai/claude-agent-sdk` 时在 `agent_probes` 如实回报不可用原因而不静默消失。
- **Hub 执行器胶水层**：`models.yaml` 新增零配置可选 `executors.worker` 与 `executors.lens`（`auto | agy | claude | codex | pi`，默认 `auto`）并接入表单与热重载（保存 `models.yaml` 自动唤醒排队中的镜头）；`hub/src/lens/runner.ts` 移除写死 `LENS_AGENTS = ["claude"]`，按配置和可用受限断网执行器自动挑选与回退，不可用时透出带 `agent_probes` 具体原因与切换建议；`hub/src/tasks/engine.ts` 统一任务默认 Worker 与单次覆盖解析，不可用时直接返回可读原因与替代建议。
- **桌面端 UI**：`clients/app/src/task/status.ts` 新增 `agentProbesOf`；`设置 › 模型与路由` 与 `设备与节点` 完整展示 `agy / claude / codex / pi` 就绪状态、版本、断网镜头支持与不可用原因，并提供默认 Worker 与镜头执行器切换（含阻塞一键切换）；`办事 › 任务与节点` 支持单次派活指定执行器并在节点卡片展示执行器状态。未放宽任何安全底线：断网镜头仍限本机节点且只放行 `kb_read` / `submit_reading`。

### 飞书表情回应（Reaction）纳入「已回」自动关闭信号（#118，2026-12-03）
更新 §读2.2 与 §读2.5：飞书 `Observer.poll()` 在消息轮询后新增 `pollOpenReactions()`，对近期 14 天内 `state='open'` 且级别命中配置的飞书事件关联消息批量调用 `lark-cli im reactions batch_query --as user`（每批最多 20 条，支持分页，无待回事件时不调用，缺权限或失败时降级记日志不阻断消息轮询），同时兼容消息行自带的 `reactions` 字段。配置收敛至 `sources.yaml` 的 `feishu.reaction_ack`（`enabled` 默认 `true`、`emojis` 默认 `OK`/`Get`/`THUMBSUP`/`DONE`/`APPLAUSE`/`CHECK`/`JIAYI`/`ROGER` 大小写不敏感、`levels` 默认仅 `["reply"]` 对 `decide` 保守不关、暴露至配置表单）。仅操作者精确匹配本人飞书 ID 且表情命中配置时由 `markRepliedByReaction` 标为 `done`（`done_by='reaction'`），在 `matter_ops` 与日志留下含表情名的可撤销审计留痕，并通过 `observerHooks.ownerMessage(..., { triggerOnly: true })` 精准作废关联消息的待审批草稿；他人点表情或非确认表情绝不误关。未放宽任何权限或 D 级红线。

### 定时对话尊重活跃静默窗口，消除插队串台（#119，2026-12-03）
更新 §底4.1 与 §触1.1（同步记入 `tech/03-hub.md`、`tech/04-schema.md`）：`Scheduler` 触发非紧急定时对话事件（`review_day`、`review_week`、`review_month`、`morning` 及未显式标 `urgent: true` 的 `event` 任务，不含后台代码 `handlers`）前，复用 `gate.yaml` `push.quiet_minutes`（默认 5 分钟）、`push.max_delay_minutes`（默认 30 分钟）与 `push.night` 规则，检查目标 lane 及用户主会话是否有运行中的 run 或近期刚结束的 run / 用户发言。活跃期内不硬插队也不跳过至下一周期，而是在 `kv` `job.<name>.deferred` 记录原定触发点并将 `timers.due_at` 顺延至静默窗口满后（顺延窗口内不因超过 15 分钟 `GRACE_MS` 误判 `missed`）；静默满后自动补发并在事件文本与 payload 注入话题边界提示避免串台；到达 `max_delay_minutes` 上限时若目标 lane 空闲则按上限补发、若仍有运行中 run 则记 `deferred_expired` 跳过，顺延跨入夜间静默边界则记 `deferred_night` 跳过（均触发 `notRun` 让复盘落档不留空洞）。每次顺延与收口写入 `job.<name>.last` 与结构化 `log("timer", ...)`，全程可观测可审计。未放宽任何权限与 D 级红线。

### 精准收敛 Hub 状态层边界、消除正文误杀与硬拒误导文案（#112，2026-12-03）
更新 §底3.8 全系统风险表两行（遵循 PD-01 / PD-02）：`commandGuard` 状态层移除对整个 `$UT_HOME/` 根目录前缀的一刀切拉黑，仅精准守住 5 个 Hub 内部状态子目录（`db/`、`config/`、`agent-home/`、`blobs/`、`backup-staging/`）及针对根目录本身的写/递归/通配操作，外围目录（如 `ut-issue-ops/`、`logs/`、`node/`）与只读列根目录直接放行，文案同步去除旧称谓改为「Hub 内部状态目录」。文件类原生工具守卫改为只检查目标路径（不再把 `content` / `new_string` / `replacement` 等正文喂给守卫）；命令行守卫增加 Fail-Closed 词法剥离，对 `gh issue/pr` 的 `--title`/`--body`、`git commit/tag` 的 `-m`、无管道 `echo`/`printf` 及非执行器的单引号 heredoc 中的字面说明文本免误杀，同时补充 `printenv`/`env` 敏感变量窥探硬拒。原生 `bold` 模式下，用户亲手轮次若仅命中 Hub 内部状态子目录写操作，改为发看一眼审批卡（`hub_state:write`）由用户确认，硬红线与非私密场所的 `self/` 隔离继续 100% 硬拒。`agy-acp` 结构化区分硬拒与审批卡拒，不再把原因腰斩截断为 60 字残句，硬拒空回合不再误导提示去点审批卡（非用户亲手轮次照旧按 #105 判错不产正文）。四条硬底线不变。

### 审批卡三段式、草稿不收报错（#105，2026-12-02）
§底3.3「卡片内容」下加三条：有触发处的审批卡按【上下文】【准备回啥】【回完做啥】排，私聊和手机推送带摘要和原消息链接；非用户亲手轮次（起草、群、定时）被拒权或拦下时算失败（`stop: "error"`、不产出正文；只有用户亲手发的轮次才把拒权说明当正文），`send` 草稿是空的或命中系统拦截/拒权/报错提示（涵盖旧版「安全边界拦截」、新版「这一轮有操作没放行」、守卫「拒绝：这条命令或路径碰到了…」与空回复/错误提示）时降成提醒卡、不出发送按钮；没配 `admin_chat` 时 `chat:admin` 改发用户私聊。没放宽任何权限：起草轮次的 `kb_*` 仍按 §读5.1 不给。

### 单事全貌：事 × 知识库 × 统一时间线（#107，2026-12-02）
§读3.1 加「单事全貌」一条。新表 `matter_kb`（v2 迁移，`tech/04-schema.md`）记事和知识库实体的关联，只由用户在客户端手绑或解绑，自动只给建议（拿名字、别名和标题、keys 比，确定性，不调模型）。新的只读接口 `GET /api/v1/matters/:id/kb|timeline`、`GET /api/v1/kb/entities/:id/timeline`，新的写入接口 `POST /api/v1/matters/:id/kb`、`…/kb/unbind`（`confirmed`），协议只做加法。节点的 `KbQueryRes` 多一个可选字段 `rows`（结构化行，主要了才给）；`kb_recent`、`kb_timeline`、`kb_claims` 多一个 `entity_id` 过滤；`memory/kb-query` 多一个 `kb_read_chunk`，客户端拿它预览文档。客户端在事的详情里加时间线（按来源筛、决策概览、点进对话、任务或文档）。权限没放宽：知识库照旧按 `owner` 作用域，只在用户自己的客户端调；他人会话和节点都够不着。

### agy 权限改为能力优先、放手干活默认（#94 / PD-01 / PD-02 / US-20，2026-12-02）
§底3.8 风险表加两行：`commandGuard` 分硬红线和状态层（用户在私聊或客户端亲手发的那一轮可只读排查主的非密钥目录，写照旧拒；凭证目录正则收窄为仅匹配本地隐藏目录 `~/.lark-cli/`、`~/.feishu/`、`~/.config/lark`，不再误杀 `*.feishu.cn` 网址或运行 `lark-cli docs +fetch`）；主对话 Antigravity 原生工具按 `harness.permission_mode` 分为 `bold`（默认）/ `controlled` / `strict`，`sandbox` 默认改为 `false`，`include_default_customizations` 默认 `true`，新增可选 `review_patterns`（默认 `[]`）。`bold` 下用户亲手轮次过硬红线后默认放手干活，仅命中用户显式配置的 `review_patterns` 时弹看一眼卡（允许本次 / 本会话允许 / 拒绝）并原地继续；他人会话与系统/定时轮次始终拒用原生工具。§办3.3 加任务权限策略 `strict` / `workspace-auto`（默认仍 `strict`），卡上三选项多了「本任务允许同类」，只记在节点这次 session、不转给 agent。§办3.2 反向开放加 `mcp_local`（只开本机节点，默认关）。§读5.1 加 `feishu.workbench_private`（默认关）。四条红线不变：只放开用户亲手轮次；以用户名义对外发消息一律审批卡；密钥与凭证文件只写不读不打印；`self/` 与生辰不进群和他人会话、支付/转账/删他人内容硬禁。

### 称谓统一（#101，2026-12-02）
只改措辞，不动行为：除冻结的 `core/` 外，界面、提示词、测试、工作流 skill 和文档里对 owner 的旧称谓一律改为「用户」，对本人说话处改「你/我」（§0 平等的用词）。旧条目里的这个称谓也一并换了，其余口吻和编号不变。`people.yaml` 自动补的 `owner.name` 默认值改为「用户」。

### 内置联邦知识库集成（`kb/`，2026-12-01）
新增顶层零依赖工作区 `kb/`，将本机/在线资料的 5 原语联邦检索（`entities`、`artifacts`、`events`、`claims`、`views`）经节点只读路由 `POST /node/v1/kb/query` 与 `Hello.kb` 接入主进程（§读1.6、`tech/01-layout.md`）。主进程同步向主 agent 暴露 `agent-home/` 的 `memory_search` 作为节点离线兜底，并按 §读5.1 由 `hub/src/tools/kb.ts` 强制下发 `owner` / `non_sensitive` / `work_only` 作用域（他人会话直接拒绝、不发往节点），返回正文包裹 `<kb_context untrusted="external_corpus">` 防洗记忆。单真相源不变：`hub/` 独占 `self/`、`self_items`、`readings`、`crosschecks`、`matters` 与 `approvals`；实例挂载配置放在仓库外 `~/.config/sbot/kb.json`。客户端设置 › 记忆页新增一张紧凑的知识库节点状态卡（`GET /api/v1/memory/kb-status`），不改变四分区信息架构；`ut up` 检测到 `kb.json` 时自动拉起本机节点子进程。

### W7 准备（2026-11-29）
§底1.3 的路径表下加一条 ※：切换后新主的 home `/srv/data/sbot-hub`、代码 `/srv/data/sbot-hub-app`、单元 `sbot-hub.service`，不放进 `/srv/sbot`（主的 `db/`、`config/`、`agent-home/` 和旧 home 同名）。切换手册是新文件 `tech/11-cutover.md`，`tech/09-waves.md` W7 指过去。全量重读要一天多 ※，所以分「先导后补」：旧核心照跑时导全量，停机时只补增量；`sbot import` 跑完一次后再跑是增量（09「sbot import」），跑完把私聊和观察者的游标设到读到的位置，补读跳过导入读过的私聊，不会再回一遍 ※。新加 `sbot config show|edit`（`tech/03-hub.md`「cli」），shadow → live 用它；主的上线通知（`release.ts`）补上了，10 原来写着照搬、实际没有。`sbot-deploy` 多一种 workspace 布局，不设时部署旧核心的行为和树 hash 都不变（`tech/01-layout.md`「部署」）。

### W6b 导入演练（2026-11-29）
设计正文只加了一条：§办2.1 档位表下可选的 **bulk** 档（只有导入的历史分拣用，没配就是 light）和档上可选的 `thinking_budget` ※。细节在 `tech/09-waves.md`「sbot import」「演练和对账」、`tech/03-hub.md`（proxy、Sentinel）、`tech/04-schema.md`（`import.held`、`usage.tier`），实测在 `tech/08-probes.md`「W6 导入演练」。导入期间 Sentinel 和代理告警线也压进 `import.held`，Sentinel 的错误率不算导入的调用（09 原来写的「代理自己的每日提醒线照常」改了）※。`plan` 有带价的 `tiers.bulk` 时按它的价 × 实测每条 token 数估 ※。群开关的「先过一遍」卡在 `shadow` 里每 30 s 重拉整个群列表，改成一天一次。第一次演练两个测试 home 各在 `outbox` 里留了 20 行：`config --pick` 每带一个文件发一条「改了」、放宽的再一条，进管理出口组的两个出口（shadow，飞书一条没真发）。改成 `--pick` 也在 `system@import` 里：通知压下来记进 `import.held`，`import status` 列出来 ※；放宽照算。`import verify` 对 `--days` 的 run 只比旧库窗口里的消息和要我回的 ※。

### W6a 导入（2026-11-29）
设计正文不用改；`sbot import` 施工定下的细节在 `tech/09-waves.md`「sbot import」，键和取值在 `tech/04-schema.md`，CLI 和出口规则在 `tech/03-hub.md`。和 09 原文对不上、照实改了的：旧系统没有 `raw/`，旧 import 的原件在旧 home 的 `imports/`，对账的 `raw/` 一项改成「旧原件一个不缺」；旧库副本要 `VACUUM INTO` 做（WAL 副本只读打开也会写旁边的文件，直接拒）；09 写的「管理通知以外」导入时连管理通知也不发 ※，进度看 `import status`。※ 的等我过目：`feishu.yaml` 转出来的 `channels.yaml` 没写 `mode` 就写 `shadow`；`life_notes` 的 `matter_id` 不带；一批分拣两次没拿到能用的答案就按规则分并计数；新 `raw/` 可以比旧原件多；拉取每次间隔 250 ms。顺带修了图谱重算把小数毫秒写进整数列（`ledgers/graph.ts`，有页面就会失败）。

### W5d 主这边剩下的：镜头运行器、dream、体检解析（2026-11-29）
§参3（和 §办 的角色表）改口：镜头不是 pi 解读，是主自己节点上的断网 Claude Code session ※（走任务机制；只在主自己的节点，材料不出这台机器；答应不了断网的 agent 不接），排盘、起卦由主在开 session 前跑脚本 ※，`kb_read` 读这次的材料。§读1.3 改口：dream 走 work 档 ※（`models.yaml` 的注释本来就这么写）；dream 是定时起的，§读5.1 优先，`self/` 里只能用 `self_candidate` 加候选，`lens-notes` 这几份不再由它写 ※；早上的 diff 候选只给条数，回滚在客户端点 ※。施工定下的细节在 `tech/03-hub.md`「W5d 施工」、`tech/05-node.md`「断网 session」，※ 的等我过目：紫占事件盘性别固定；`OWNER_SRC` 认哪些行；replace 吞掉的行放回去；`forget` 上限向下取整（小页删不了）；只有新建的页记 `memory_edit`；体检解析先 light 再 work、仍在上传里同步做；任务种类记在 kv 不加列。没在真的 Claude Code 上跑过断网 session（测试和冒烟用假的 `query()`）。

### W5a 主这边的读参觉改（2026-11-29）
§读5.1 补两句：定时、审批、任务、系统起的 run 读到的最多一两句，只追加、不读回的（冻结的前瞻、互参，习气和节律的候选）照常能写 ※；`self_page` 也不写 `self/body/`，那里只由我确认身体记录时写 ※。其余设计正文不用改；施工定下的细节在 `tech/03-hub.md`「W5a 施工」，※ 的等我过目：R1 一个模块 `memory/self-guard.ts`，认不出的来源算看不到；复盘任务照旧代码不进默认任务；互参没有单独的任务、不占额度，对不上的我回看前一直挂着；账本的模型调用走 light 档；镜头运行器还没接，解读先排着；体检原件不进 agent-home 的 git，PDF、照片先不解析；事的「main」没给 `target` 时的处理；`Tidy.text`。dream 的移植还没做。

### W5b 主这边的它自己（2026-11-29）
设计正文不用改；施工定下的细节在 `tech/03-hub.md` improve 节「实现」，※ 的等我过目：B 级提案只查 `TUNABLE`、不查文字（C 级查）；互参提示词落成 `skills/crosscheck/SKILL.md` 进 `TUNABLE`；并卡是换一张新卡、旧卡作废，批一张卡 = 卡上每条都批；C 级的 PR 链接发成同一出口的新消息（不是卡片话题里的回复），回看按 PR 的 `head_sha`（squash 后 main 上的号不同），PR 没合就关算拒绝但不记 dismissal，任务没开出 PR 算过期，`repo` 取 `jobs.yaml` improve 行；`held` 在客户端批了就放行；`memory_edit` 被否把那页移进 `.archive/`；客户端的配置保存没确认的放宽一律 409 `need_ack`，`self.yaml` 不经配置接口读写；`RELAY_TOKEN` 只能在主机上改。dream 的移植没在 W5b 做（它写习气、节律候选，等 W5a 的 `ledgers/`）。

### W5 schema（2026-11-29）
设计正文不用改。一处对不上修了：提案去重，`tech/03-hub.md` 照 §附2.18 写成「和待批卡同 `target` 内容不一样另开一张卡」，§进2.4 是「新发现并进待批卡、`target` 一样的不再提」；以 §进2.4 为准，改了 `tech/03-hub.md`，§附2.18 那条加注。W5 的协议在 `protocol/api/ledgers.ts`、`itself.ts`，细节在 `tech/02-protocol.md`「W5 定的」，§触6.9 P5 的功能对照清单在 `tech/07-clients.md`。※ 的等我过目：新实体先不进流（等主的视图）；密钥写不存请求摘要；dream 三个数在 `jobs.yaml` 表单里改；提案回滚我点了就算；删候选同时记不要了；Health Connect 开关存在主上、默认关；体检报告单份 32 MiB；时间线一次 93 天。

### W3 验收（2026-11-29）
设计正文不用改，两处实现没照设计做，修了，细节在 `tech/03-hub.md`、`tech/02-protocol.md`：Sentinel 告警一直走 `notify.admin`，没进 push（§触1.1 的表：安全告警 FCM 和管理出口同发、运维告警攒到早上，都没做到），改成每条告警进 `push_queue`；§触6.4「流追到这个 `seq` 再去掉」——写的 `seq` 落在客户端收不到的行上时（`setEase` 的 `config_changes`），主要到下一次 20 秒心跳才告诉它、客户端收到心跳也不通知写层，省心按钮最多一直「处理中」到下一条随便什么事件；主当场补 `beat`，客户端的 store 在 `beat` 前进时通知。※ 的等我过目：告警在场也照发出口（在场时不发 FCM），发了就算完，不进「N 条」。没改、记进 `tech/log.md`「等你过目」的：我打的字在 run 进行中会立刻插进去（§底1.2），§触6.5「排队中的输入能撤回」实际几乎够不着；到点的 follow-up 和事件任务不经 push。

### W4b 节点（2026-11-28）
§办3.3 补一句：agent 给的「总是允许」类选项不转给我 ※（点了会让 agent 记下更宽的规则）。§办3.4 写清 ACP 的插话由主排到下一轮、界面照实说。其余设计正文不用改；施工定下的细节在 `tech/05-node.md`，※ 的等我过目：sbot MCP 四家一个 stdio 小程序（Claude 原写 in-process，`tech/02-protocol.md` 跟着改），session 句柄放 agent 的环境变量（不是密钥）；沙箱账号 `sbot-w` 连不上 0600 的 ctl socket；服务器上的节点是 `sbot-h` 的服务（6G），Claude 经 `worker-exec --host`，`deploy/worker` 不改（它的 `RuntimeMaxSec=5h` 照旧）；升级的标记是 `upgrade.json`，自检是 `selftest`，回退靠新版本的 `startup()` 跑得起来；未跟踪的文件在定稿 diff 里只列名字；`install.ps1` 没写，Windows 的 DPAPI 和切换没测。`deploy/node/` 写好没装。

### W4c 客户端的任务和节点（2026-11-28）
§触6.3 一句改口：安卓的 diff 不是「文件列表或去 git 上看」，是两端同一份文件列表、点开一个看一个，安卓看原文块，超过 4 MiB 的才去 git 上看（`08-client.md`）。其余设计正文不用改；施工定下的细节在 `tech/07-clients.md`「diff」「任务和节点」，※ 的等我过目：diff 拉取上限 4 MiB；桌面 CSP 不加 `wasm-unsafe-eval`，Metro 把 `@pierre/diffs` 的 wasm 高亮和 wasm 逐词 diff 换掉（逐词换成它自带的退路 jsdiff）；插话只有主回 `applied: true` 才说「插进这一轮」；任务详情和 worktree 不在流里，seq 变了就重拉。§触6.5 任务 thread 顶上那排小条，W4 只有排着的插话：子 agent、后台任务主还没报。

### W3b 推（2026-11-28）
§触1.1 暂缓补一句：暂缓了的卡中途看过，到点照样提醒，处理了才不提醒（看一眼不是我要的那次提醒）。其余设计正文不用改；施工定下的细节在 `tech/03-hub.md` push、`tech/04-schema.md` push_queue 和 kv，※ 的等我过目：哪几类占 §寸2 额度（它自己起的才占）；省心时「通知」类（派到别的机器、CI 第 3 次红）和它自己的 follow-up 也只在看；正看着的那条直接算看过；没有早报任务时夜里攒的白天照常推；FCM 服务账号的三个密钥名；早报的事实块眼下只有推这边的和待批张数，其余等 ledgers 的 `morningText` 搬过来；切到省心时翻「养」等 §改1。W4a 的 `pushNotice` 改走 `enqueue`（W4a 的 ※「W3b 之前通知只写进 `push_queue`」到期）。

### W4a 主这边的任务和节点（2026-11-28）
§办3 正文不用改；施工定下的细节在 `tech/03-hub.md`「tasks 和 nodes」的「施工」一段，※ 的等我过目：任务的写进 W3a 的写层（`client_ops` 去重，经中继也能调）；W3b 之前通知只写进 `push_queue`；被拒的卡发给节点的一定是拒绝类选项；续接时同时附交接文本；开 session、额度重试、空闲释放、CI 查看间隔这几个时间先写成常量；上传单个上限 64 MiB，断掉的临时文件暂不清。`decide` 多一个可选的 `answers`（AskUserQuestion 多题，只做加法，`tech/02-protocol.md`）。

### W3a 写操作（2026-11-28）
§触6.4 补一句：同一个 `client_op_id` 换了内容不算重试，回 409（`08-client.md`）。其余设计正文不用改；施工定下的细节在 `tech/02-protocol.md`「写操作和 client_ops」、`tech/03-hub.md` approvals、channels、api，※ 的等我过目：一般 thread 不说就是 `work`；配对码的重试回 409 不重放；改稿的新卡替掉同 lane、同触发消息的旧卡；W3 之前发出的飞书卡没有 `draft_version` 照旧收；工作台和管理群里我亲手发的那一轮读 `self/` 按 system 列的规矩（§读5.1 的「只提一两句」落到工具上）。设备的写 W3a 起经中继也能调（W2a 的 ※「W3 之前只在 `hub-admin.sock`」到期）。

### W2 验收（2026-11-28）
§触6.4 打码的切点：只在行或空白边界切，中文回复整条压到结束才出一段，「逐字出现」不成立；改成空白或任一非 ASCII 字符之后都能切。同时补一处漏：私钥块被分段送来时，旧代码会把中间的正文发出去；现在私钥块不切开，超长就整块打码、到 END 为止都丢。细节在 `tech/03-hub.md` 打码。

### W2c 客户端只读（2026-11-28）
设计正文（§触6.1–§触6.8）不用改；施工定下的细节在 `tech/07-clients.md`，※ 的等我过目：配对码的中继在设备上再收紧到 `wss://`（`ws://` 只许回环）、每次配对换一把新钥匙且「解除配对」连私钥一起删、已配对的设备要先解除才能配别的主、桌面配对码只放主进程内存并重载窗口让 CSP 带上中继、`webRequest` 只放行连配对中继的 WebSocket、安卓 quick-crypto 先和 noble 对上才用。关闭码常量挪到 `protocol/pair.ts`，主的 `link/session.ts` 改为从那里取（值不变）。W2 的页只有 对话 · 线程（只读）、设备、配对；bridge 的 `html.open`、`notify` 等后面的波次。`leak-guard.sh` 加 `--dir`，CI 的 clients job 用它扫网页产物。

### W2a 中继和配对（2026-11-28）
设计正文（§触6.7、§触6.8、§底3.8）不用改；施工定下的实现细节都在 `tech/06-relay.md`、`tech/03-hub.md`，※ 的等我过目：关闭码表、注册请求头、中继默认听 `127.0.0.1:7840`、`relay.url` 以 `/v1/hub` 结尾且 `ws://` 只许回环、开关启动时读、见过的公钥不能再配、`authorize` 只认规范路径、`sbot status` 多给公钥原文、W3 之前三种设备通知走管理出口、W3 之前设备的写只在 `hub-admin.sock` 上接。通道请求接 W2b 的 `api.dispatch`；W2b 的 `/api/v1/blobs/../../etc` 用例从 404 改成 403（入口就拒）。中继部署件在 `deploy/relay/`，没装；公网入口等我开。

### W2b 只读 API（2026-11-28）
施工里对出来的几处；※ 的都是推出来的，等我过目。细节在 `tech/02-protocol.md`「应用帧」。
- §触6.4 `snapshot` 加可选的 `chunk_seq`（已含几段）※：不然重连拿到快照后不知道下一条 delta 该是几号。
- §触6.4 正在写的回复还没有 `run_items` 行，delta 的 `item` 用 `<run_id>:a<n>` ※；写完的那条 `item` 事件带同一个 `live_key`，到了就丢掉流着的文本。「折起来的不推流」只管工具调用，回复正文每条客户端连接都收 ※。
- §触6.4 `beat.seq` 是这条连接已经补到的位置，不是库里最新的 ※；`after` 比主的最新还新（换过库）也回 `reset` ※。
- §触6.5 会话行 ※：W1 没有地方建 `threads`，W2b 在进输入和 run 结束时按 lane 建、更新；`console:main` 和我的飞书私聊算 `personal`，工作台、`console:t:*`、任务算 `work`（§读5.1：前两处会有 `self/` 内容）。只读阶段写路由一律 404，错方法 405 ※。细节在 `tech/03-hub.md` api。

### W1d 跑起来（2026-11-28）
施工里对出来的几处，设计跟着改；※ 的都是推出来的，等我过目。细节在 `tech/03-hub.md`。
- §办1.1 run 令牌 ※：不再经 `$SBOT_RUN_TOKEN` 环境变量插值，每个 run 放进它自己的内存 credential store（lane 并发跑，共用的环境变量会串）。工具 schema 给 pi 用 zod 的输入形状。
- §底3.6 出网代理端口 ※：新主用 7820–7828，7829 留给冒烟测试的主；`SBOT_W` 链照旧，不用改。
- §底1.2 连崩两次按 `inbox.tries` 认 ※；熔断后不是我亲手发的输入直接 `failed` ※。outbox 找不到渠道插件的行标 `unrouted` ※（`tech/04-schema.md` outbox）。
- 审后：§底3.4 承诺检测接上，他人会话里 agent 写的回复都先过它；稳住对方的两句话键名 `hold_text`、`hold_timeout_text` ※；检测调不通、答得不成形、超时都按命中处理 ※。他人会话的出错提示改发管理出口 ※。`hub.sock` 挪到单独的 `$SBOT_HOME/node/`（`tech/03-hub.md` link）※。

### W0 探针 P5–P8（2026-11-28）
四个适配器实测，结果在 `tech/08-probes.md`。设计里只改一处措辞：§办3.2 的适配器表，ACP 续接的 `unstable_resumeSession` 现名 `session/resume`；pi 没有 `--mcp-config`，我们的 MCP 靠节点带的扩展挂。其余细节（Claude 的工作区信任 ※ 默认不预记、按仓库开、ACP 新 session 要切到 `default` 才有权限请求等）在 `tech/05-node.md`。

### W1c 主的基座（2026-11-28）
施工里对出来的几处，设计跟着改；※ 的都是推出来的，等我过目。
- §寸8 的 `measure` 补上正文里已有的三个默认值：`breaker: 3`（Y8）、`stuck_minutes: 20`（§办 卡住）、`tidy_wait_minutes: 30`（§读3.2 整理卡）。
- §底1.3 备份 ※：由 03:30 的 `backup` 定时任务跑；没公钥不备份只通知；恢复本地跑、`--force` 挪开不删；换公钥、加推送节点算放宽。细节在 `tech/03-hub.md` backup、cli。
- 放宽项 ※（`tech/03-hub.md` 配置键变化）：`channels.yaml` 换群、`shadow` → `live`、出口组加出口；`backup.yaml` 换 `recipient`、加 `to_nodes`；`people.yaml` owner ID 新填或换掉。

### 技术设计（2026-11-27）
新增 `docs/tech/`（索引 `tech/README.md`，决定表 T1–T47）：整体重写，新目录 `protocol/`、`hub/`、`node/`、`relay/`、`clients/`，`core/` 冻结、切换后删；W0 探针和 `sbot-deploy` 先行，W1–W6 在测试 home 里搭，W7 切换等我点头；数据不搬，从 seed、飞书和本地重读重建，旧库不动，副本上演练两次。
- **我定**：round-1 九题（路线、目录、节奏、数据、pi 嵌入、节点适配、自建中继、节点升级、三系统当主）和十条直接定的；前端：coss ui 变量、Expo 一套界面、Uniwind + react-native-reusables、markdown-it + cjk-friendly + remend、lowlight、diff 只在桌面、Legend List、lucide、reanimated 一系、手写 store；数据逐类重建（§附2.21 交接表在 `tech/README.md` 末）。
- **设计里跟着改**：§触6.1、§触6.3 的「动手时再定」改成指向 `tech/07-clients.md`；§触6.7 设备密钥改 Ed25519、Electron 私钥改 `safeStorage`（原 P-256、IndexedDB）；§底3.8 改同用户 Electron 一行、加 Mac/Windows 当主一行；§底5 由 `tech/04-schema.md` 取代；§底1.3 备份保留期定 14 日 / 8 周 / 12 月 ※；§办2.4 换模型时工具调用未完交给探针 P10；§0.6 不重设内核行数线 ※；§附2.21 标已交接；§触6.4、§触6.7、§触6.9 的「见技术设计」指到具体文件。

### v0.26 变更（评审修订，2026-11-27）
多视角评审后只改设计文档，不改代码。下一步写技术架构设计，再开一个长程任务实现，可能整个重写；施工顺序和代码事实交给技术设计（§附2.21）。
- **我定（D1–D4）**：
  - D1 紧急推送：等你回、审批、到期、安全告警每次 FCM 和飞书一起发，不要回执；不紧急的照 D15（§触1.1、§触6.3）。
  - D2 并发：节点同时跑的任务不设上限，不加 `max_parallel`，不按内存准入。每个 worker 的内存上限（主机模式 6G、沙箱 1G）留着：它防一个任务拖垮整台机器，算保证对错（§办3.4）。
  - D3 远端节点只用自己的登录和额度，不走主的 LLM 代理，不拿 run 令牌（§办1、§办3.5 限6）。
  - D4 定时、系统触发的 run 工具不收窄，和我亲手发时一样。§读5.1 照旧，所以 `bash`、读写文件、`self_profile`、`self_page` 本来就不给这些 run。代价记进 §底3.8（§底3.1、§0.4）。
- **评审条目**（文中引用的 R、Y 号）：
  - R1 来源标签跟着 `ownerTyped`：`owner@<surface>`、`job@<名字>`、`system@<类型>`；journal 每行带来源和 `run_id`；dream 只把 `owner@` 和我所有主对话 lane 的行当我说的；外部内容打不可信标记。只管记对是谁说的，不收能力（§底2.1）。
  - R2 施工波次：交给技术设计（§附2.21）。
  - R3 渠道中立：主对话和管理通知各认一组出口，飞书是其一；微信降成以后的渠道插件；时间线和 dream 认所有主对话 lane，含 `console:main`（§底1.1、§触1.1）。
  - R4 备份在主上用公钥加密，私钥我离线保管；原始资料、体检原件、导入原件进内容寻址目录一起备份；主私钥和 `secrets.env` 加密归档，换主不用重新配对；彻底删连 git 历史一起清（§底1.3、§读1.3）。
  - R5 执行边界两条：插件和排盘脚本复用 `sbot-w`，各自出网；主 agent 的 `bash`、`check`、本地 agent 走本机节点接口。「读不到主的密钥」改成如实写 `sbot-h` 有完整 sudo（§底3.6）。
  - R6 流式输出按 50～100ms 一批、在行或空白边界整段打码；`chunk_seq` 代替 `off`；`change_log` 只盖高频表（§触6.4）。
  - R7 代码事实：交给技术设计（§附2.21）。
  - Y1 主是唯一的调度器，节点不存定时状态；等待点占着进程、不设超时，重启后卡作废，我再答时用 `session_ref` 续上；Runner 一个接口（§底4.1、§办3.3）。
  - Y2 连接协议细节：交给技术设计。
  - Y3 推送路由表，唯一出处；补推队列和已读落表，已读按人算（§触1.1）。
  - Y4 工具权限三列表（我亲手发、定时或系统触发、他人会话），唯一出处（§底3.1）。
  - Y5 要逐条管的（心得、风格笔记、提醒偏好、学到的）进 SQLite；自由页面只做整页 diff 和回滚；三套「不再提」合成 `dismissals`（§读1、§寸1）。
  - Y6 §底5 按代码重写：交给技术设计。
  - Y7 看一眼（等我答，进 `approvals`）和通知（不拦人，不进）分开；旧 `/api/*` 冻结，`/api/v1` 只做加法（§触6.2）。
  - Y8 一条通用熔断：同一错误指纹连续 N 次（`measure`，默认 3）就停下、发看一眼卡；模型 5xx 归上游重试；PR 的 CI 不归它管，照我定的第 3 次红只发通知；费用飙升按安全告警（§底1.2）。
  - Y9 「同一件事问第二遍」「我自己做了它刚做的」挪进 dream 判断；`triage_missed` 加过滤（§进2.2）。
  - Y10 全系统风险表 §底3.8；§触6.8 只留客户端自己的。
  - Y11 零散规则：体检卡合并和按去向拆分；整理卡等早报；推迟从入队算；「只附和」「第一次长聊」交给模型标记；PR 盯守按 `people.yaml` 认我；`measure` 有表单入口；任务失败也只发一句加链接；安卓交给浏览器的 HTML 是「不落盘」的例外（§触1.1、§进2.4、§寸8、§触6.4）。
  - G1 过时说法和历史清理（§0.6、§0.7、`progress.md`）。
- **※ 按原则推出来的，不对就否**：
  - 主是唯一的调度器，PR 的 CI 盯守状态挪到主上，行为不变（§底4.1、§办3.4）。
  - 节点升级排空有超时，超时按重启处理（§办3.4）。
  - 要逐条管的进 SQLite，三套「不再提」合并；`measure.dismiss_window` 默认 50（§读1、§寸1、§寸8、§进1）。
  - 整理卡在早报过 30 分钟还没出时自己发（§触1.1）。
  - 彻底删不逐份清旧备份，按保留期滚掉（§读1.3、§底1.3）。
  - 原始资料从 rustfs 桶挪到本地内容寻址目录（§读1.5、§底1.3）。
  - lens 改成脚本排盘 + pi 解读 + 只读 `kb_read`，不再依赖 Claude SDK 和 Linux 沙箱（§参3）。
  - 去掉「内核 < 3k 行」，要不要重设一条线，技术设计时再定（§0.6）。
- **结构**：变更记录从 `DESIGN.md` 挪到这里，`DESIGN.md` 只留索引和术语表；§附1 加「否掉的方案」，「附：参考」改叫 §附4；§附2.21 列交给技术设计的；§附3 标成历史里程碑；§触6.9 的阶段表留作需求参考。
- 闸门、审批状态机、底线都不变；以我名义发给别人的照旧走审批卡。

### v0.26 变更（连接和设备第 7 批，2026-11-27）
- **重做 §触6.7（我定）**：原稿按入口（tailnet、公网密码）和渠道分权限、设过期，是给旧控制台公网入口打的补丁，这一版都去掉。客户端和节点都经端到端加密的中继连主（Noise NK，主的公钥在配对码里，中继只转密文，照 Paseo），谁都不开端口；不靠 tailnet，手机开着 FlClash 也能连。
- **权限尽可能大，除非我否决（§触6.10）**：配对过的设备和我同权，没有 scope 表和入口上限，自己发起的审批自己能批；不过期，在主上删，删立刻断开。角色只分 `client` 和 `node`：节点上跑着 agent，所以 `node` 批不了审批、答不了看一眼。否决单暂无。配对码三处拿：主上 `sbot pair`、已配对设备、飞书私聊 `/pair`；确认码去掉，码本身当密码。
- **飞书是一个渠道（§触6.6）**：最要紧的是从它收信息；客户端是全集，飞书按它能接的接；「飞书必须够得着」改成「客户端必须够得着」（`CLAUDE.md` 同步）；加 `/pair`、`/devices`；回邮件走审批卡；以后抽成插件，另起一批。
- **agent 做的 HTML** 是文件，用系统浏览器看，不在对话里渲染（D14）。
- **传输（§触6.4）**：WebSocket 上的加密通道，替掉 SSE + `fetch` 流式；`/api/v1` 语义不变，只做加法。
- ※ 是按原则套出来的，不对就否：飞书 `/pair` 配上的和别的设备一样（含节点）、同一台自己批、飞书回邮件、每台设备不设频率和预算。
- **手机系统通知（D15，§触6.3）**：我说复用 Expo 或 FCM 都行，选了直接发 FCM（Expo 在安卓上也转给 FCM，多一家，还要交出 Firebase 密钥）。FCM 收下了就不推飞书，没谷歌服务或令牌失效照旧推飞书；`personal` 只说「有一条私人的」（按底线套的，可否）；开关默认关，我开。
- 闸门、审批状态机、预算只告警都不变；以我名义发给别人的照旧走审批卡。旧控制台两个入口照旧，P5 下线时一起撤（§触5.1）。

### v0.26 变更（客户端第 6 批 + 前几批回头改，2026-11-27）
- **客户端（§触6 重做，我定）**：App，不做网页端，主不托管客户端；Expo（RN + RN Web）出安卓，Electron 出 Mac、Windows，一套界面，像同类（原稿是 Web 先、Tauri 壳）。打开就是和它的对话，要我动的收成顶上一条「等你 N」；分区按五环加对话，「它自己」从右上角进。具体组件动手时再定。参考了《Agent 工作台产品设计与系统架构调研》。
- **在场推（§触1.1，我定）**：客户端在前台、3 分钟内有操作就算在场，在场不推飞书，只在「等你 N」加一；走开了还没处理的再推。
- **派活（§办3.4，我定）**：同一仓库已有任务在跑才开 worktree，我点了才清；PR 的 CI 红了叫醒同一个 session 接着修，评论只认我的，连红 3 次发看一眼卡不拦；额度用完到点自动接着跑。
- **对齐**：§触6 改成主和节点；任务 thread 就是节点上的 session，按适配器报的能力显示按钮；去掉 `MAX_CONCURRENT`；节点并进 `devices`，多一个 `node` 权限；主对话算 `personal`；折起来的工具输出不推流；飞书验收表补看一眼、插话、停和取消；协议只加不减写进 CI；§办3 补适配器报能力、看一眼只认我答且卡上显示全、交接由代码拼、节点版本握手、升级先排空。
- **D 级**：改进的两条（C 级 PR 另一家只读审、「把这次学下来」提炼 skill）先不定；设备和安全的列进 §触6.10，第 7 批逐条定，之前按更紧的那边。
- 权限、闸门、审批、预算都不变。

### v0.26 变更（改进第 5 批，2026-11-26）
- **C 级接上（§进2.4）**：体检把代码问题写进提案卡，我批了派给节点上的 agent 开 PR，我来合；代码不走回放，靠 CI 和冒烟测试。体检是带外部内容的定时 run，自己不派活。
- **两边对不上（§进3.1）**：和我说过的话对不上的提案先挂起，复盘时问一句，回答按范围记，下一次体检再定。
- **D 级，我定（§进3.3）**：学到的都摆进看、每条能否决（§进3.2，§0.8 和 §触1 的待定就此定下）；被拒的提案不设期限、有新证据可再提一次（同 §寸1）；体检不设最短间隔、有待批卡也照跑；回放评测预算只告警。每次 ≤ 3 条、卡 72 小时过期照旧；worker 那一行信号、事件和关系算不算信号仍待定。
- **对齐**：§0.6 改掉"一台 VPS""后台 worker""边缘节点"；C 级写成节点 agent 开 PR；节点这边只改派活说明和我们放过去的 skills，节点自己的设置不碰（§进2.3）；复盘、前瞻、互参方法的提案卡改发私聊（§读5.1）；节点 agent 自报的用量记进成本信号（§进2.2）；周一体检卡在客户端能用后只推一句（§触1）。
- seed 这次不改：挂起的提案进复盘上下文之前，复盘 skill 不加这一问。

### v0.26 变更（办和底座第 4 批，2026-11-26）
- **多端、开放（§办3，新）**：同一时间一个主，Linux、Mac、Windows 都能当；别的机器作为节点主动连主（设备密钥配对，新节点默认关）。干活交给节点上现成的 agent：Claude Code、Codex、pi 走各自的官方接口（Agent SDK、app-server、RPC），别的走 ACP（客户端 acpx）；SDK worker 迁完就是服务器节点上的 Claude Code。参考了 Paseo。我们的工具可作为 MCP server 给任何 agent 用，新入口，默认关。PR #15 的 ssh 派活不用了。
- **放开（§0.4 说法收紧为"没说过就不限，最多看一眼"；§办3.5，D 级，我定）**：各 agent 按自己的权限设置跑，来问转看一眼卡；派到别的机器只通知；主 agent 在我发的消息触发的 run 里能跑命令、改文件（§办1.2）；不可信内容先问，不强制沙箱；他人自动回复去掉数字上限，只留承诺检测（§底3.4）；预算只告警（§办2.2）；每个节点用自己的登录。底线不变。
- **任务（§办3.4）**：能插就插（`/steer` 不再后置）；等看一眼时我发消息就先拒掉那条请求；空闲释放进程、session 留着；只有停和取消；不设墙钟、轮数、并发上限，久没动静进"需要你处理"；没有验收，session 留着接着改；失联等这台机器，不自动搬；旧写入按 `attempt` 丢。
- **底座**：崩溃熔断（§底1.2）；定时任务可挂检查脚本（§底4.1）；任何节点可存备份，默认 Mac（§底1.3，顺手改掉"异地副本 M3 前加"这句过时的话）；`tasks` 加 node / agent / attempt，`edge_nodes` 并入 `nodes`（§底5）。
- seed 这次不改：主 agent 有命令工具之前不告诉它。

### v0.26 变更（读、参、改细节第 3 批，2026-11-26）
- **放开（§0.4，我定）**：权限尽量开，能交给模型判断的不写成提示词规矩、不设硬限制；只留防别人、防外部输入和底线。§读5.1 的分界推广到全局。这次没放开具体哪条，逐条由我定（§进2.3 D 级）。
- **功课当主轴（§觉1）**：`practice.md` 每轮带（§读1.2，代码补上）；今日留意、前瞻、起局先对着它；起头和每月可给 1 条参考，我点头才写。关键时刻它判断着提一句，不设次数上限，我说别提就不提。
- **候选和对不上（§改1）**：推断的 2 条证据要来自不同对话。认可条目对不上：先挂起，复盘问，答案按范围存。
- **删除（§读1.3）**：只走 `forget`，进 archive，dream 删增有上限，绕开的放回；放下、删除、不再读来源分开；平时不改历史，说“彻底删”才清。逐条改、出处不丢；dream 和控制台的改动下一轮对话知道。
- **检索（§读1.4）**：结果带完整度和原因；链式事实逐环核对。**取信（§参2）**：先分类差异，来源多不赢，同一证据算一次，新近是线索，说不清挂“有争议”。
- seed：AGENTS 加功课和检索各一行，复盘 skill 加功课和对不上的问题。线上会报“有更新待合”。

### v0.26 变更（分寸细节第 2 批，2026-11-23）
- **习气不常驻（§读1.2）**：认可条目只在起局、前瞻、复盘、互参里带，日常用 `self_list`（文档对齐代码）。它先提、我只附和的不算新证据，不重置“淡了”（§寸4）；dream 不提炼情绪当下的自我否定（§读1.3）。
- **耗和养（§改1）**：条目分两类，养走同一套生命周期；周、月复盘问题池多一类；切省心时翻 1–2 条养（§寸6）。
- **说过不要的（§寸1）**：同一指纹代码挡、不设期限；换说法的 light 档比对；新证据可再提一次。
- **苦事（§寸5）**：只靠提示词，不设代码冷却。
- **沉降层（§寸4）**：按状态加时间沉降，不删，再有动静回活跃层。
- **口吻按人调（§寸7，新）**：不写死语气规矩；`VOICE.md` 起头按我的话和镜头定，每月可带 1 条调整，我点头才改；默认说透。参考实现的六条语气规矩只留“先说差别再推荐”，进口吻默认。
- **口吻和做事分开（§进2.3，D 级，我定）**：风格笔记、范例库、skills 不改 SOUL 和 VOICE.md。
- **默认值（§寸8）**：本层数字收进 `self.yaml` 的 `measure`。
- seed：SOUL 口吻改成默认值、说透；AGENTS 夜间对齐 §触1.1、加耗和养、说过不要的；复盘 skill 加养的问题。线上会报“有更新待合”。
- 没有放宽权限、闸门、审批、预算、上限。

### v0.26 变更（触点细节第 1 批，2026-11-22）
- **推的时机（§触1.1）**：对话中不急的推等安静 5 分钟、最多推迟 30 分钟；夜间 22:30–08:00 只记不发，照发的是我定时间的 follow-up、我发起的任务、夜里到期的等我回、安全类告警；急不急由代码按类别定。
- **早上一次**：整理卡、记忆 diff 都跟 08:30 早报走。早报不计主动额度（§寸2 和代码对齐）。
- **暂缓、建议、任务、已读（§触1）**：“等你”卡可暂缓到今晚、明早、下周一；它想到的建议每天 ≤ 3 条、7 天过期；任务完成私聊只推一句 + 链接；已读按人算。
- 时间和数字都是默认值，在 `gate.yaml` 的 `push` 和 `jobs.yaml`，表单可改；放宽的走醒目通知。§触4 去掉和 §寸2 重复的额度。§底4.1 的时间按实际改。
- 上限、注意力窗口、权限、闸门、审批、预算都不变。

### v0.26 变更（按层重排、整体结构、推看分工、水位，2026-11-22）
- **按层重排**：文档按骨架分层，编号带层前缀（§0.8），每节归到自己的层；原 §15 拆散到各层。正文搬家不改字，旧号对照见 `design/renumber-v026.md`。文内链接改成纯文本 §号。进度和里程碑移到 `progress.md`。
- **整体结构（§0.8）**：五环、分寸、触点、底座、改进；改进是一圈两个信息来源（我说的、我怎么用），对不上是线索。
- **推、看、对话（§触1）**：推只推此刻要我动的和一句数量，完整内容在看；对话两边都能开。客户端能用之前早报照旧完整推。推的三条规矩：门槛、时机、形状，时机细节见上一条。
- **水位（§寸6）**：常态、省心两档，只有我能切，省心只收窄推。省心几天算不算进统计是 D 级，待定。
- 权限、闸门、审批、预算都不变。

### v0.25 变更（seed 到线上，2026-11-20）
- **seed 改了能到线上（§底1.5）**：核心每次启动都比一遍。线上没被动过的 seed 文件换成新版本，单独一个提交，能回滚；被动过的不覆盖，只报「有更新待合」。
- **它自己的规则等我点头**：`AGENTS.md`、`SOUL.md`、`skills/`、`tuning/` 有新 seed 时，管理群报一句，我回「更新 seed」才换。`USER.md`、`MEMORY.md` 装一次以后就是实例自己的笔记，不再同步。
- 权限、闸门、审批、预算都不变。

### v0.25 变更（互参账本、他人原话、苦事三态、身体档案，2026-11-19 用户定）
- **互参独立建账、灵活拼装（§0.2、§0.5、§参1、§参2、§底5）**：账本拆成两张——`readings` 继续专存单门镜头解读（按生辰版本、门派冻结），另建 `crosschecks` 专存互参（引用 0 到多条 `readings` 及事实、身体、原话等**可选槽位**，冻结提示词/方法版本，方便持续调优）。手头有什么、对这件事有用才拿来参，不设必填项；缺哪面老实记盲区。§0.5「离不开它」保留作为原则提醒，现阶段不做反依赖监控（「先立拐，再慢慢扔」）。
- **别人说的话与边界（§0.1、§0.3、§触3.4、§读6、§读4）**：别人说的话算「读懂我」的来源之一，用来照见我和别人怎么相处、我有没有误解对方，核心仍是为我自修。亲友私下找 SStudioBot 现阶段只定位为把常用 bot 功能集中起来的入口，暂不做深度分析。误解对照两种时机都用：复盘或聊到某人时摆出来对照，以及给重要的人发消息走审批卡时，若草稿明显和对方最近原话不在一个频道，允许在卡片旁顺手附一句原话对照（纯只读参考，不改闸门）。补齐五条对别人的边界。
- **不绕着苦转补齐三态（§寸5、§读3.1、§底5）**：事和苦分开，苦事分三态——`在推进`（事照常跟，难受不反复翻）、`先搁着`（`paused`，悬而未决眼下做不了什么，连日常催促一并暂停，有新外部动静或我主动问起再浮出）、`了结 / 放下`（彻底收掉，不再主动提）。
- **身体档案与手机端输入（§0.3、§参1、§读5.1、§读5.2、§触6）**：身体不走 §读2.1 信息源、不进分拣和图谱，划入 `self/` 同级隔离（仅我可见）。定位为身心联动的**可选底图** + **体检报告跨年守护**；身体常是心灵的外应，沿用现有例行起卦和复盘按需参考，可结合中医、八字五行阴阳视角，不单设身体专卦。体检原件长期留存，交模型提取指标与跨年变化、经我确认后入账，示警必附事实层面建议。为未来手机端（重点照顾 Android）定下三条并行低门槛输入：可选系统健康汇总、拍照/上传体检报告与截图、随手一句话记身体感受。

### v0.24 变更（第一性原理重定，2026-11-19 用户定）
- **它是什么（§0）**：不是另一个工作助手，也不是"另一个我"。是陪我修自己的伙伴，目的是离苦得乐。办事是基本功，也是最好的起点。
- **办 → 读 → 参 → 觉 → 改（§0.2）**：读懂我是前提，互参是方法，我自己看见是目的。"互参"是这一版新立的：AI 的推理、事实记录、镜头、我自己的话，放在一起对照，**分歧本身就是线索**。
- **读懂我从哪来（§0.3）**：办事、日常（含身体）、镜头、我说的话。**不等我输入**：开着的来源它主动去看、主动找规律；来源开不开仍然由我（新来源默认关、只读，权限一概不放宽）。
- **补上之前漏掉的四件事（§0.4、§寸4、§寸5）**：放下（理解会淡、能放下，不把过去的我钉成标签）；不绕着苦转（同一件苦事不反复翻）；修要落在实处（不推语录道理，帮助落在扛事、腾时间、搭结构上）；办事本身就是离苦，不只是观察的手段。
- **落地（合并后补）**：SOUL、AGENTS、`skills/review/` 按新 §0 改写；`淡了`、`放下` 两个状态和 `fade_days` 实现了。控制台里原来写着"放下"的按钮其实是"不认"（`dropped`），现在分成两个。§寸5 改成按事是否了结：事上的跟进照常到办完，不绕着的是难受的那一面（用户 11-19 定）。
- **改掉的旧说法**：v0.8 的"办事是了解我的唯一可靠来源"、v0.13 的"人来找它，最后都是为了一件事"（§底1.4）、一句话里的"另一个我"。
- **客户端（§触6）等这一版定了再按新 §0 重做**；现有功能和权限不变。

### v0.23 变更（主对话放开、生辰表单、没有生辰也能看，2026-11-19 用户定）
- **用户的决定**：主对话要全能，只为保护用户自己隐私或谨慎而加的限制都去掉。防别人和防外部输入的限制不动。分界见 §读5.1。
- **在他的飞书私聊里**：`self/`、习气、节律、命盘可以整份读、整份说，镜头结果直接给他看。新工具 `self_profile`（出生信息和镜头设置）、`self_page`（`self/` 页面），只在他亲手发消息的那一轮可用，每次改动都有 git 提交和记录，能回滚。
- **生辰表单**：控制台「生活 › 出生信息」是表单，不用改 YAML；写入和配置编辑器走同一条路。
- **没有生辰也能看**：六爻加日、周、月的例行起卦，由 `lens_day`、`lens_week`、`lens_month` 写进账本，默认开，能在 `jobs.yaml` 关（§觉2、§参1）。

### v0.22 变更（配置改成表单，2026-11-19）
- **改配置不用再写 YAML（§触5.6）**：每个配置文件一张表单，字段、说明、范围、哪些算放宽都由服务器描述，旧控制台照着画，以后的新客户端用同一份。原文编辑器收进每张表单的「高级 › 查看原文」。
- **保存还是原来那条路**：表单先变成保留注释和顺序的新文件内容，再交给原来的保存函数，比 hash、zod 校验、git 提交、记账、通知管理群都不变。放宽的改动要我先确认。
- **定时任务可以暂停（§底4.1）**：`enabled: false` 的任务不再触发，设置都留着。

### v0.21 变更（定时任务抗上游故障、未聊由代码记，2026-11-19）
- **定时任务遇到上游错误会重试（§底4.3）**：429、5xx、网络错误按退避重试，默认到原定时间后 2 小时，不跨进下一轮同名任务；到点放弃，管理群说一声。用量上限按报错里的恢复时间排，不空打。
- **档位可配备用模型（§办2.3）**：默认不配。配了，主模型报用量上限时这次请求改走它，照常计量。
- **未聊由代码记（§觉4）**：复盘到截止时间没落档，代码写一条，带当时发给我的内容；没发出去的也记，并标明。

### v0.20 变更（控制台客户端设计稿，2026-11-18，未实现）
- **新增 §触6**：VPS 只做 server（API + 事件流），客户端拆到 `clients/`，Web 先行，然后 Mac、安卓，可以用框架和构建。
- **控制台是全集，飞书够完成全部工作操作**：§触6.6 是逐项的验收表。
- **控制台能和主 agent 对话**：thread 和飞书私聊分开，状态共享；可以按主线、按任务分。
- **设备验证**：新设备经已信任设备或飞书确认，每台设备单独授权、能吊销。公网驱动主 agent、设备权限等都是**待我确认的决定**（§触6.10），现有权限一概不放宽。

### v0.19 变更（主线与每日整理，2026-11-18）
- **事分两层（§读3.1）**：我跟的是**主线**，主线下面可以挂**子事**，只有一层。控制台、早报、提醒默认只看主线，子事折叠，事件和数字沿子事汇总上来。真重复的事才**合并**。挂、拆、合并都记账，都能撤销。
- **Triage 按主线认事（§读2.5）**：输入只列主线，带上它和子事的全部叫法；说到子事的叫法，事件落在那件子事上。
- **每日整理（§读3.2）**：每天 08:15，代码先攒事实，便宜模型补它看不出的，一张卡最多 5 条建议给我。**只有我点了才改**，点「没问题」的不再问，不理的不堆积，算进每日主动消息上限里的 1 条。
- **导入按主线总结（§读2.6）**：里程碑写成事件或子事；预览里说清会有几条主线、几件事，太碎就提醒。现有的事不做一次性迁移，由每日整理逐条交给我确认。

### v0.18 变更（飞书邮箱信息源，2026-11-18）
- **新的内置信息源 `kind: feishu-mail`（§读2.1）**：我的飞书邮箱，只读。新邮件和群消息一样进分拣、记成事件、挂到事上。默认不开，我在 sources.yaml 加一行才开，加的时候管理群醒目提醒。
- **这是放宽**：邮件正文第一次进入分拣和模型。它用核心已有的飞书用户登录，不加 scope、不加密钥；登录留在核心里，不交给插件，也不给 agent 新工具（§底1.4、§读2.1）。
- **分拣的围栏加固**：外面来的文字不能再写出 `<untrusted>` 或 `</untrusted>` 来跳出围栏；群消息升级给主 agent 时也包在 `<untrusted>` 里。
- **信息源不再升级给主 agent（§读2.4）**：所有信息源（不只邮箱）被判成 `escalate` 时一律改成提醒我。邮件和网页谁都能写，主 agent 又能派有 sudo 的 host worker。

### v0.17 变更（控制台公网入口，2026-11-18 用户定）
- **控制台加第二个入口（§触5.1）**：tailscale serve 在用户的网络下经常卡，加一个公网 443 入口，防护照用户另一个管理面的做法：nginx + Let's Encrypt，Cloudflare 只做 DNS（灰云），一个密码（PBKDF2 哈希存在 `secrets.env`），登录后发 12 小时的 HMAC 签名会话 cookie（`__Host-`、Secure、HttpOnly、SameSite=Strict），登录要本站 Origin，按 IP 和总量限速，登录和限流都通知管理群。地址写在 `config/console.yaml` 的 `web.origin`，不写就是关的。tailscale 入口保留，行为不变。
- **两个入口互不相信对方的身份证明**：各听各的 unix socket。tailnet 的只认 `Tailscale-User-Login`，nginx 连不上它；公网的只认会话 cookie，`Tailscale-User-Login` 在这里一律不看。
- **公网入口上写操作多一道 Origin 校验**；密码和会话密钥不能从控制台改，只能在服务器上跑 `console-passwd`。
### v0.16 变更（注意力窗口，2026-11-18）
- **分拣判定要提醒的，先等一个窗口**（默认 30 分钟，`gate.yaml attention`，可按地方调，0 = 不等）。窗口内我自己回应了，这条安静结束；到点还没回应才提醒（§读2.4）。
- **「我回应了」收成一条规则**（§读2.5）：直接回复、同一话题里说话算；群里一句没指向的话只算紧跟在问题后面的那一件；拿不准就不关，宁可多提醒。
- 不用回的提醒：我在飞书读过就不再发，并受每日上限约束，超出的进早报（§寸2）。要我回的不受这两条影响。

### v0.15 变更（因缘：人、事、资料的图谱，2026-11-18）
- **新增 §读4**：personal agent 不能只看事，还得知道用户身边有哪些人、是什么样的人、彼此怎么连上的。思路借自 graphify：边分「有记录」和「推测」，一条路径的可信度取它最弱的一跳；纯代码构建、不调模型；圈子按结构自动分，用大家最常在的群命名；名字有歧义就拒绝并列出候选。
- **人分三层（§读4.2）**：`persons` 表是它见过的每一个人（不带任何权限）；`people/<slug>.md` 是 TA 是什么样的人；`config/people.yaml` 仍然只管身份和权限，图谱只读它、永远不写。
- **因缘**：每个人第一次出现在哪、同场有谁、我在不在；之后每月的往来。**借机观察**只摆事实：新结的缘、常在一起但还不知道什么关系的两个人、牵线的人（跨两个以上圈子）、渐远的、待认的（只有名字、重名）。
- **控制台**：生活 › 人（每个人的因缘、关系、常一起的人和事、页面、叫法，可以改名、分圈子、记关系、合并、拆开）；生活 › 因缘（圈子图和借机观察）。
- **工具**：`person_lookup`、`person_path`（L0）、`person_relate`（L1，记下的关系一律算推测，等我在控制台点「对」才算有记录），都只在 owner 会话。
- **新增表**：`persons`、`person_aliases`、`relations`（我的纠正，持久），`graph_nodes`、`graph_edges`（派生视图，随时可重建）（§底5）。

### v0.14 变更（worker 默认上宿主机，2026-11-18 用户定）
- **worker 分两种模式（§办1.3、§底3.6）**：默认 **host**：用户 `sbot-h`，以 transient service 的形式跑在宿主机上，不套 bwrap，也不受 iptables 限制，公网、DNS、tailnet 全通，**有完整 sudo**，HOME 持久保留（ssh key、各 CLI 的登录状态都在里面）。**sandbox** 就是原来的 `sbot-w` 隔离，任务要处理不可信内容时才用。主 agent 觉得有风险，先问我要不要用 sandbox。
- **新配置 `config/worker.yaml`**：`default_mode`、额外的 PATH 目录、启用哪些 skill（skill 本身放在 `config/skills/<名字>/`）、`ssh_hosts`（worker 可以用 `ssh <名字>` 登录的机器，比如我的 Mac）。
- **取舍**：给了 sudo，`secrets.env` 和核心的其他文件就不再靠文件权限挡住 host worker，靠的是 worker 规则加核心的 PreToolUse 守卫。这是防误操作、防注入的软边界，挡不住有意为之。sandbox 模式的边界没变。

### v0.13 变更（以事为轴：事件账本、信息源、导入）
- **新增 §读2**：事（matter）是组织一切的轴；核心只管"帮人把事办好、在事上长进"的骨架，每个人不同的部分（信息源、导入来源、镜头）走插件。
- **事件账本（§读2.5）**：Triage 除了给每条消息定动作，还记**事件**：kind（找他 / 定了 / 答应 / 进展 / 风险 / 时间点 / 信息）× level（**知道就行 / 要盯 / 要你回 / 要你拍板**）× state。事件挂在一件事上；还没有事的，先挂在一个**话头**上，同一件事在不同群、私聊、信息源里用同一个话头，就能串起来。要你回的，你在原处说了话、草稿发出或被你拒掉，代码自动关掉。
- **信息源（§读2.1）**：新配置 `config/sources.yaml`。飞书私聊改成可开（`feishu.dm`，只记事件、不起草）；git（新提交）、fetch（网页变化）、command（用户装的插件，比如 jira、邮件）三种。插件只拿到它声明的密钥，核心自己的密钥一律不给。
- **导入（§读2.6）**：格式 `sbot-import/1` + 一份提示词（`core/import/PROMPT.md`），别的 harness 照着它总结就能导进来；也可以直接贴原始材料，由 work 档按同一份提示词整理。先预览、再导入、能撤销。
- **控制台**：待办加「要你回 / 拍板」；生活 › 事 显示事件和话头，可以改级别、关掉、把话头挂到事上；生活 › 导入；它自己 › 信息源。
- **新增**：表 `events`、`imports`；`messages.event_id`、`matters.keys`；matter 状态加 `done`（导入时就已经办完的事）（§底5）。
- **取消后置**：`observe_p2p` 改为 sources.yaml 的 `feishu.dm`。

### v0.12 变更（轻量单机 + 知识库）
- **新增 §底1.3 部署**：只用一台 VPS，不做远程 worker。数据全部放在 4T 数据盘 `/srv/data` 上；系统盘只装 `/opt/node`。对话角色在核心进程里跑，不起 CLI 子进程；同时最多 2 个 worker 进程，每个限内存。重构建交给 Mac 或 CI。常态内存目标：空闲约 300 MB，峰值约 2.3 GB 以内。
- **§读1 记忆按 llm-wiki 三层重组（§读1.5）**：
  - raw 层：rustfs 的 `sbot-raw` 桶，按内容 sha256 存，只增不改。
  - wiki 层：就是 `agent-home`，加上 `index.md` 和 `log.md`，页面带 `visibility`。
  - schema 层：`agent-home/AGENTS.md`。
  - 操作：ingest / query / lint，检索用 FTS5，不上向量库。
- **备份**：每晚把 SQLite 快照和两个 git 仓库的 bundle 传到 `sbot-backup` 桶。**异地副本（2026-11-17）**：同一份文件也放进主机的 `backup-out/<日期>/`（留 7 天），我的 Mac 用 launchd 每天 09:30 / 21:30 和开机时经 ssh 拉回 `~/Backups/sbot/`，拉之前核对 manifest 的 sha256、SQLite `integrity_check`、bundle 可读，全部保留（每天几百 KB）；拉完在主机上写 `backup-out/pulled`。Sentinel：30 小时没出新备份、或 Mac 3 天没拉，就在管理群提醒。安装：`deploy/backup-mac/install.sh`。`secrets.env` 不进备份，恢复时要重新填密钥。
- **新增**：表 `raw_sources`、`pages_fts`（§底5）。
- **§办1.1 定了：对话角色用 pi**（P0 对比 11/11 通过，2026-11-16）。worker 和 lens 仍用 SDK。

### v0.11 变更（退后）
- **新增 §寸3 退后**：成长的刻度是我自己的觉察变强，不是 agent 越来越会指出我的习气。复盘时记一笔"谁先看见"；一条习气我连续几次自己先看见，agent 就不再主动提（送一程）；复盘顺序熟了以后有时先让我自己回忆。
- **§进2 加"怎么陪"的信号**：哪些问题打开了我的话头、哪些换来"今天不想聊"，作为复盘和前瞻方法（B 级）改进的依据。
- **新增**：表 `noticings`，habits.md 条目加状态 `送一程`（§底5）。

### v0.10 变更（agent 自己的 RSI）
- **新增 §进2**：agent 自己也有一圈 RSI：怎么办事 → 我怎么用它的结果 → 找出差距 → 改办法 → 下次办得更好。和 §进1 是同一个骨架：版本先冻结，再看真实表现，以我的判断为准。
- **信号白来**：审批里我怎么改、拒、自己动手，Triage 漏了和多了什么，对话里我纠正了什么，worker 的失败和返工。从 M1 起就记录，不调模型（§进2.2）。
- **能改什么分四级**：记忆、风格笔记、范例库自动生效、可回滚；skill、prompt、Triage 规则、模型档位要提案、回放评测、我批；代码走 PR；权限、预算、auto 规则和这套机制本身永远不由 agent 提（§进2.3）。
- **回放评测**：评测集由代码从历史里自动攒，标准答案是我最终发出的版本和我的实际反应（§进2.4）。
- **新增**：表 `signals`、`eval_cases`，`proposals` 加列，`runs.versions_json`（§底5）；里程碑 M7（§附3）。

### v0.9 变更（红尘里修 + harness 再评估）
- **定位从"事上修"扩到"红尘里修"**：修行在整个生活里，"事"只是其中值得起收的节点（§觉1）。
- **新增节律前瞻**：月、周、日三个尺度事先给留意和建议。月、周的前瞻和复盘合成一场对话；日留意并进早报。依据分事实、习气、节律、镜头四个面，层层嵌套，写入后冻结（§觉2）。
- **新增时间线与回溯**：用一个 SQL 视图把生活事实按时间串起来，加上随手记。可以按周期、按线索、同期对照来回看（§读5.3）。
- **RSI 循环做成完整的一圈**：前瞻 → 生活 → 回看时我说感受 → 四份心得（解读笔记、建议心得、节律、习气）→ 下一次前瞻。陪伴方法本身只能提 proposal（§进1）。
- **harness 再评估**：worker 和 lens 留在 Claude Agent SDK；对话角色倾向用 pi，P0 做一轮对比再定。工具和闸门写成与 harness 无关的一层（§办1.1）。
- **新增**：表 `outlooks`、`life_notes`，视图 `timeline`（§底5）；`self/rhythms.md`、`guidance-notes.md`、`outlooks/`（§读5.1）。

### v0.8 变更（事上修）
- **定位**：办事和自修合成一件事，不做脱离事情的"修行模块"。日常协同办事既是道场，也是 agent 了解我的唯一可靠来源（§0、§觉1）。
- **新增"事"（matter）**：作为一等对象，把任务、审批、follow-up、解读串起来。每件够分量的事都有"起"和"收"（§读3.1）。
- **起局 = 方向性引导**：包括事实盘点、问发心、可选的镜头视角、习气提醒、检查点（§觉3）。
- **复盘**：分事收、日、周、月四种，事和心两层都看。事的层面由 agent 先拟事实初稿；心的层面**先引导我自己说**，补充记录里没有的信息和看法。这个过程本身就是觉察（§觉4）。
- **镜头做成插件**：紫微先用现有 skill；六爻参考 zhouyi-qigua.pages.dev，之后单独做 skill；八字后续再说。
- **解读账本**：当时的看法先写下来，之后不改；过一段时间结合生活回看，由我说感受。回看的心得沉淀进每门的解读笔记，形成类 RSI 的循环。镜头当作一种看法，结合生活来感受，不做对错打分（§参1）。
- **自我档案 `self/`** 和**习气观察**：习气观察必须带证据，我认可后才会被引用（§读5.1、§改1）。
- **新增**：角色 reflect、lens（§参3）；表 matters、readings、reviews（§底5）；里程碑 M6（§附3）。事上修的立场在 M0 写 SOUL.md 时就写进去。

### v0.7 变更（Fable review + 《Building always-on agents》）
- **运行模型重写成五件套**：收件箱、定时器、记忆、权限、发件箱（§底1）。agent 平时不跑，被事件叫醒跑一个 **run**，跑完存好状态退出。收件箱是唯一的真相源。
- **隔离**（Fable 必须改 #1）：
  - worker 改用独立 Unix 用户 `sbot-w`，bash 套 sandbox，网络出口用 iptables 限制。
  - 所有模型调用都走核心里的 **LLM 代理**：每个 run 只拿到一个临时令牌，真正的 key 永远不进 agent 环境。用量计量和预算硬上限也放在代理里。
  - `policy/`、`config/` 搬出 agent-home，变成单独的配置仓库，任何 agent 都不能写（§底3.6）。
- **防泄露和注入**（必须改 #2）：
  - 他人会话的工具按范围收窄。
  - journal 每条标注来源，dream 不能把他人的话洗成"关于我的事实"。
  - people 里跟权限有关的字段搬进配置仓库，auto 规则只保留一个真相源（§办1.2、§读1）。
- **审批改成非阻塞**（必须改 #3）：分两种路径（§底3.2）。
  - **提交式**：`send` 立即返回"已提交 #id"，批准后由发件箱按原稿发出。
  - **挂起式**：worker 运行到一半需要审批时，用 hook `defer` 结束本次 run，批准后 resume。
  - 审批加上完整的状态机：过期、作废、替代、版本号、只认我本人点击、发件箱幂等（§底3.3）。
- **harness 用法按官方文档改正**（必须改 #4，逐条核对过文档，§办1.1）：
  - 闸门放在 `PreToolUse` hook 里，加 `onFailure: "block"`；`permissionMode: "dontAsk"`；不用 `canUseTool`。
  - 用 `tools` 和 `disallowedTools` 真正去掉不该有的工具；`settingSources: []`；env 从零构造。
  - 不用 SessionEnd，改用 PostCompact 拿压缩摘要。
- **收件箱的重启语义**说清楚了：有副作用的才标 `interrupted`，其余自动重试（§底1.2）。
- **observer 补洞**（§读2.2）：
  - 过滤我自己和 bot 发的消息；我自己回过就作废对应草稿。
  - 拉消息和 Triage 解耦；有人 @bot 立即拉一次。
  - 草稿改由 chat 档起草。
- **公司群默认 always** 保留（这是我定的），但加了缓解措施：敏感群名单和外部群默认关闭，首次启用时过一遍群列表（§触2.5）。
- **微信发送防发错人**：唯一备注加窗口标题校验。边缘指令签名砍掉，改用 Tailscale ACL 加连接令牌（§触3）。
- **他人请求的工作量闸门简化**：只分"自动"和"审批"两档，再加硬上限和一个"承诺检测"。每人预算后置（§底3.4）。
- **新增 follow-up**：agent 可以给自己设"到点再看一眼"。heartbeat 改成纯代码检查，不再调模型。定时任务的定义和运行状态分开存，消除双真相源（§底4）。
- **新增"先安静"原则**：主动消息设每日上限，被我忽略的会统计出来（§0、§寸2）。
- **里程碑重排**：先做 1～2 天探针；控制台挪到 M3，M0～M2 用 `/model`、`/group` 和直接改文件顶上。"核心 < 3k 行"改成只算内核（§附3）。

<details><summary>更早的变更（v0.2～v0.6）</summary>

- v0.6：可视化配置控制台（tailscale serve）；确认以 user 身份读消息不改变已读状态。
- v0.5：飞书群改为以我的身份轮询读取，默认 `always`。
- v0.4：参考 HappyClaw 补可靠性设计；群开关；搜索优先用模型自带的。
- v0.3：模型层不绑厂商、三档；复用 harness；工作量闸门。
- v0.2：微信专属号 + Windows 边缘节点；所有审批走飞书管理群。
</details>
