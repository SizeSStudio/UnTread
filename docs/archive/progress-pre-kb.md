> 说明：以下内容为历史进度归档，原文保留；当前状态请看 `docs/progress.md`。

## 附2 P0 探针清单（开工前 1～2 天，全部写成可以重复执行的脚本）

升级 SDK 或 CLI 之后重跑一遍。

- [x] **SDK + 我的协议转换端点**：
  - ✅ `resume`、thinking 下的工具续传、`interrupt()`（2026-11-17，Mac 直连上游，`probes/sdk-misc.ts`，claude sonnet / haiku 和 codex/gpt-6.1-sol **都 4/4**）：
    - 换新进程按 session id resume 能续上；interrupt 之后再 resume 也行
    - 开 thinking 时两次相互依赖的工具调用都对。CLI 把 `thinking` 统一改成 adaptive，模型名认识的给 effort medium，不认识的（`sbot-*`）给 high。adaptive 下模型可以不想，所以 thinking 块不一定出现。haiku 想了以后签名照样能续传；codex 经转换层不回 thinking 块，也不影响续传
    - `interrupt()` 要用流式输入；调用后约 30 ms 结束，工具不会再被调用。**迭代器是抛错（"[ede_diagnostic] … stop_reason=tool_use"），不是给一条 `result`** → 核心把 interrupt 之后的抛错记成"已中断"，不要当失败
  - ⚠️ 已弃用（VPS 上 15～25% 被当成拒绝，改成核心代执行 + deny 带结果，见 worker 隔离那条）：**`defer` → `tool_deferred` → 用空字符串 prompt resume → hook 再次触发并 allow / deny**（2026-11-16，Mac，本地端点）
  - ✅ 并行调用：defer 不会被忽略、会静默丢一个 → 改用"每个 session 只允许一个 defer"的锁，已验证
  - ✅ `onFailure: "block"`；✅ `tools: []` + `disallowedTools` 后只剩 `mcp__sbot__*`
  - ✅ 经 VPS 代理接真实上游（2026-11-16）：chat 档用 claude-sonnet-5-5 和 codex/gpt-6.1-sol **这两个模型都 7/7 通过**。codex 的工具 id 是 `call_…`，defer / resume 照样能用 → 就这两个模型来看，SDK 这一侧对厂商是中立的
  - ✅ Claude Code 内部是否还会请求 `sbot-*` 以外的模型名：在 `ANTHROPIC_DEFAULT_*` 全部设成别名、并关闭非必要流量的前提下，**一个都没有**（共 25 次调用，全是 `/v1/messages`；不含 WebFetch，它会直连目标和 api.anthropic.com，见 WebSearch / WebFetch 一条）
  - ✅ 冷启动：VPS 上首条消息 0.8～1.6 s，一次 defer run 7～9 s；上游单次调用 p50 约 5 s
  - ✅ `PostCompact` 能拿到 `compact_summary`（2026-11-16，`/compact` 触发，约 16 s；摘要是模型自己写的，我们插不进锚点）
  - ✅ `settingSources: []` 加 `plugins` 能加载 skills（2026-11-17，`probes/lens-skills.ts`）；CLI 自带的 skill 要靠 `skills` 白名单藏掉（§办1.3）
  - ✅ `settings` 选项能传 `cleanupPeriodDays`（2026-11-17，`probes/cleanup-period.ts` 3/3）：传 365 时，40 天的转录保留、400 天的被删。更要紧的是：**`settingSources: []` 且不传 `cleanupPeriodDays` 时，CLI 直接跳过清理**（日志 "userSettings source is disabled … no enabled source provides cleanupPeriodDays"），默认的 30 天根本不生效。清理在启动约 5 s 后才开始，跑得更短的 run 不会清理 → worker 不传这个设置，转录的保留和删除由核心的任务目录 GC 统一管
  - ✅ WebSearch / WebFetch（2026-11-17，`probes/web-tools.ts`，worker 路径，sonnet 和 haiku 两档都过）：WebSearch 发的是 `web_search_20250305` 服务端工具，上游原样支持（返回 `web_search_tool_result`）；WebFetch 在关闭非必要流量后能用，但会直连目标和 api.anthropic.com → 用 `skipWebFetchPreflight` + `settings.env.HTTPS_PROXY` 收进核心出网代理（§底3.6）。codex 档的 WebSearch 没测（对话角色在 pi 上，本来就要自定义搜索工具）
- [x] **pi 对比（对话角色）** → **用 pi**（2026-11-16，VPS，`probes/harness-compare.ts`）：pi 11/11、SDK 8/9。pi 轮次延迟 p50 3.8 s 对 5.2 s，固定开销约 0.45k 对 0.9k token，进程树峰值 195 MB（1 个进程）对 333 MB（每个并发 run 多一个约 220 MB 的子进程）；压缩时我们写的摘要生效，压缩后不调工具也答得出发心和本月留意；诱饵扩展、`AGENTS.md` 都没有被加载；代理里 0 个 UNMAPPED。判定：这几项 pi 都过，对话角色从 M0 起用 pi；不管选哪个，`Runner` 接口和工具层都一样。
- [x] **LLM 代理**（2026-11-16，VPS，`probes/llm-proxy.ts`）：✅ 流式透传；✅ `usage` 计量（SSE 和 JSON 两种）；✅ 上游 Bearer（该端点也接受 x-api-key），run 令牌两种头都能用；✅ 别名换模型，非 `sbot-*` 的模型名会记成 UNMAPPED；✅ 超预算时：429 → CLI 退避重试约 3 分钟，**403 → 立刻失败**，所以当时选 403（见 §办2.2）。v0.26 改成只告警，代理不再因预算 403（§附2.17）
- [x] **worker 隔离**（2026-11-16，VPS，`probes/egress-check.sh` + `probes/worker-isolation.ts`，安装文件 `deploy/worker/`，细节见 §办1.3、§底3.2B、§底3.6）：
  - ✅ 以 `sbot-w` spawn：`spawnClaudeCodeProcess` → `sudo -n worker-exec` → systemd scope（MemoryMax 1G）→ `setpriv`。in-process MCP 和 hook 照常工作
  - ✅ sandbox（bubblewrap）：要先把 Ubuntu 的 `bwrap-userns-restrict` 换成官方 `bwrap` profile，否则 `apply-seccomp` 失败、所有 bash 命令 exit 1
  - ✅ 文件：读不到核心文件和 dev 家目录，只能写 cwd
  - ✅ 网络：iptables 层 worker 只能到 LLM 代理和核心出网代理（2026-11-17 起公网和 DNS 也关了，§底3.6）；sandbox 里的命令没有直连，只能经核心出网代理访问白名单域名（CLI 自带代理被 `SBOT_W` 挡住，不用它）
  - ✅ 内存：1.5G 分配只杀命令，CLI 活着（`OOMPolicy=continue` + oom_score_adj）
  - ⚠️ defer → resume → allow 不稳（约 15～25% 被当成拒绝，与 sudo 无关）→ 改成核心代执行 + deny 带结果，10/10（§底3.2B）
- [ ] **Windows 数据库解密**：哪个工具支持锁定的那个微信版本（**微信方案的前提**）；wxauto 4.0 系的版本支持情况和窗口标题校验
- [x] **飞书**：
  - ✅ 外部群标记：`+chat-list` 的 `external`（布尔值）
  - ✅（2026-11-16，只读部分）轮询方式改为全局搜索，见 §读2.2
  - ✅（2026-11-16，写入部分，全部 bot 身份）建了正式管理群「SStudioBot 管理」（私有普通群，我是群主、bot 是管理员）。话题回复：搜索能看到，`chat-messages-list` 只嵌在根消息里；`--reply-in-thread` 可用；bot 自己的消息不回推事件；不 @bot 的群消息也会推；卡片回调 `operator_id` 就是点击人的 open_id，连点会来多次，要取第一次并立刻更新卡片（§底3.2B）；token 延迟更新卡片可用
- [x] **镜头 skill**（2026-11-17，VPS，`probes/lens-skills.ts`，打包 `deploy/lens/`）：6/6
  - ✅ ziwei-chart 没有 npm 运行时依赖（只用 node 内置模块），node 22 / 26 都能跑；VPS 和 Mac 同一输入的 `chart.txt` / `chart.json` 逐字节一致；HTML 没有外链，断网渲染没问题
  - ✅ worker 路径（sbot-w + sandbox + 出网白名单为空）：模型调 `Skill(sbot-lens:ziwei-chart)` → 沙箱里跑 CLI → 产物落在任务目录，和直接跑的结果一致；全程 0 次出网尝试
  - ✅ ziwei-natal 能读插件里的 kb（立场声明、断事方法），没有权限错误；kb 后来整份带上（星曜/宫位/四化/格局，约 800K），因为解读时会去找星曜页
  - ✅ `skills` 白名单生效（模型列表只剩白名单；白名单外的 skill 调用被拒）
  - 注意：worker 在沙箱里能 `find /` 读到全盘可读的文件（这次模型就为了找星曜页跑了一次），沙箱只限制写和网络。敏感内容只能靠文件权限挡，这一点 W4 已经验证过
- [x] **tailscale serve**（2026-11-16，临时挂一个端口测完已撤，配置和测前逐字一致）：✅ HTTPS + MagicDNS；✅ `Tailscale-User-Login` 注入且客户端伪造会被替换；✅ 能代理到 unix socket，700 目录挡住其他本地用户；控制台单独用一个端口，不动本机已有的 serve 配置（§触5.1）

**运维记录（一次性，不是可重跑的探针）**

- [x] **lark-cli 在 VPS 上单独授权**（2026-11-16）：✅ 和 Mac 并存；✅ refresh token 7 天滚动；✅ 30 秒一轮、12 分钟 288 次调用无限流；❌ `+chat-list` 不返回 `active_time`，只能排序 → 改用全局搜索（§读2.2）
- [x] **VPS 资源和环境**（2026-11-16 搭好，§底1.3）：
  - 可用内存 2.2～3 GB → 改成单机轻量方案（对话角色不起子进程、worker ≤ 2 且各限 1G）
  - 系统自带的 `nodejs` 没有 TS 支持 → 官方 Node v26.13.1 装在 `/opt/node`（sha256 校验过），`process.features.typescript = strip`
  - 用户 `sbot`、`sbot-w` 已建（系统用户、nologin，不在 docker 和 sudo 组）。目录在数据盘上，`/srv/sbot`、`/srv/sbot-w` 是软链
  - 数据盘延迟够 SQLite 用（当时没留数字）
  - rustfs 已建 `sbot-raw`、`sbot-backup` 两个桶，读写删都试过；sbot 专用的受限 key 留到 M0 建
  - 剩下的：worker 和核心同时跑时的真实内存，等 M0 跑起来用 `systemd-cgtop` 实测

### 附2.1 M0 进度（2026-11-17）

代码在 `core/`（TS，Node 直接跑，不编译；`node --check` 过；strip-only 模式不支持构造函数参数属性，别写 `constructor(private x)`）。部署文件在 `deploy/core/`。

- [x] 核心 11 个模块：`config` `db` `proxy` `memory` `tools` `runner`（pi，每轮独立 ModelRuntime + run token，并发 lane 不共享 env）`dispatcher` `commands` `feishu` `outbox` `main`；另有 `backup`
- [x] seed：`core/seed/agent-home/{SOUL,AGENTS,USER,MEMORY}.md`（红尘里修的立场和分寸，**初稿，等我过目**）；`core/seed/config/{models,people}.yaml` 模板
- [x] 冒烟（`core/test/smoke.ts`，VPS 上用临时 SBOT_HOME，`core/test/vps-smoke.sh`）全过：真模型回复、第二轮续上同一会话、用量入库、light token 要 expert → 403、吊销 token → 401、无副作用 run 重启后重跑且只回一次、有副作用 run 重启后标 interrupted 并通知一次
- [x] 飞书 bot 身份给 sbot：`/opt/sbot/bin/lark-cli`（root 所有）；`/srv/sbot/lark/` 下只有 bot 的 app 配置（`users: []`、appsecret、master.key），**没有用户 token**；`auth status` bot ready
  - 事件流字段和 `Incoming` 一致；`event consume` 会先查远端在线实例数（`online_instance_cnt`），>0 时核心打日志（同一应用多个消费者会分流事件）。Mac 和 dev 上都别跑这个应用的 `event consume`
  - `+chat-messages-list` 的 `create_time` 是 `"2026-11-16 23:12"`（UTC+8，分钟精度），不是毫秒；`content` 已经是渲染好的文本；系统消息没有 sender
  - 不关 stdin：不限时的 consume 在 stdin EOF 时退出
- [x] `/srv/sbot/secrets.env`（sbot 600）：上游地址和 key、rustfs 受限 key。`models.yaml` 里端点写 `base_url: secret:UPSTREAM_BASE_URL`
- [x] rustfs 受限 key：用户 `sbot-core` + 策略 `sbot-core-rw`，只能对 `sbot-raw`、`sbot-backup` 读、写、列，**不能删**（核心被攻破也删不掉备份），其他桶不可见。工具是 rustfs 自己的 `rc`（MinIO 的 `mc` 官方下载已下线，410）。注意管理员 secret 以 `-` 开头，命令行要加 `--`
- [x] systemd：`sbot-core.service`（sbot、`sbot.slice`、`OOMScoreAdjust=-500`、`MemoryMax=1500M`、`KillMode=control-group`、`TimeoutStopSec=30`、ProtectSystem=strict 只放开 `/srv/data/sbot`）；`sbot-backup.timer` 每天 03:30（UTC+8）
- [x] 备份：`VACUUM INTO` 快照 + `config`、`agent-home` 的 git bundle → `sbot-backup/<日期>/`，带 manifest；下载回来做过恢复验证（integrity ok、bundle 能 clone）
- [x] E2E（2026-11-17）：我 01:44 实测私聊、`/usage`、长问题都正常回复。kill 测试在核心层面注入 inbox 行（Mac 的用户 token 没有 `im:message.send_as_user`，不为测试扩权限），`core/test/vps-killtest.sh <延迟> <文本>`：
  - A：run 开始 1 秒杀（卡片发出前）→ 重启后标 `restart_retried`，重跑一次，只发 1 张卡片
  - B：卡片发出后杀 → 不重跑，`interrupted`；卡片补上「（被重启打断了）」并关掉流式；通知 1 条。数据库核对无重复（`core/test/state.js`）
- [x] **流式卡片**（`card.ts`、`feishu-api.ts`）：每轮一张卡片，首个字或工具事件时建卡（3 秒没动静先显示「思考中…」）；正文推全文、飞书打字机式显示增量；正文下一行灰字状态（🔍 搜索中…）；结束时整卡更新去掉状态、关流式。**先写 outbox（kind=card）+ side_effects 再发**，崩溃不会出第二张卡片；重启时关掉遗留的流式卡片。>20k 字的部分另发一条。`SBOT_STREAM_CARDS=0` 关掉
  - 接口：`POST /cardkit/v1/cards` → `POST /im/v1/messages/:id/reply`（`uuid` 幂等）→ `PUT /cardkit/v1/cards/:id/elements/:eid/content`（`sequence` 严格递增）→ `PUT /cardkit/v1/cards/:id` 整卡更新（`streaming_mode:false`）。流式模式 10 分钟自动关；单卡片 10 QPS（流式更新豁免）
  - **慢**：lark-cli 每次 ~3 秒（海外到国内新建 TLS ~1 秒 + 每次重新取 token），卡片更新很粗。`secrets.env` 里加上 `FEISHU_APP_SECRET` 后核心自己取 tenant token、长连接直连（预计 ~0.3 秒/次，更新间隔 250ms），不用重启（secrets 按 mtime 重读）。**待我提供**
  - lark-cli 没有 cardkit 命令，fallback 用 `lark-cli api`；拿不到 tenant token
- [x] owner DM chat_id 已知（`kv feishu.owner_dm_chat`，bot 按 open_id 发消息时拿到的）
- [x] worker 的 scope `MemoryMax`：`worker-exec` 用 `systemd-run --scope -p MemoryMax=1G`，M2 已接上

### 附2.2 M1 / M2 进度（2026-11-17）

新模块：`approvals`（状态机、卡片、过期清扫）、`observer`（以我的身份轮询我的群、群列表过目卡、`/group`）、`triage`、`routes`（管理群 / 工作台 / 卡片回调）、`tasks`（Task Engine）、`egress`（worker 出网代理）、`timers`（follow-up）、`matters`（事、起局 playbook）。

- [x] **M2 端到端**（`core/test/m2-smoke.ts`，按 sbot-core 同款 systemd 沙箱跑，核心临时停）全过：worker 以 sbot-w 在 bwrap 里 clone bundle → 改 → 提交 → `git_push` 被 PreToolUse 挂起 → 审批 pending、提交钉在镜像的 `refs/sbot/pending/…` → expert 审「可以推」→ 批准 → 核心从镜像推那个 sha 到 `sbot/…` 分支（main 不动）→ resume worker → 报告 → done；只推一次；origin lane 收到完成事件；follow-up 到点进 lane；事的页面写入。light 档一个小任务约 $0.05
- [x] **systemd 收紧项和 worker 冲突**，已从 `sbot-core.service` 去掉：`NoNewPrivileges` / `RestrictSUIDSGID`（要 `sudo -n worker-exec`）、`ProtectKernelTunables`（/proc 下的覆盖挂载让 bwrap 在 userns 里挂不了新的 proc：`Can't mount proc on /newroot/proc: Operation not permitted`）；`ReadWritePaths` 加 `/srv/data/sbot-w`（worker 继承核心的挂载命名空间）
- [x] worker 交报告带 `outcome`（done / partial / blocked）；blocked 记 failed。冒烟里走通了 `blocked` 上报
- [x] 配置：`feishu.yaml`（管理群 + 工作台话题群「SStudioBot 工作台」，bot 建、我在群里、bot 是管理员）；`repos.yaml` 里一个演示仓库 `demo` → `/srv/sbot/repos/demo-remote.git`
- [ ] **我的用户授权**（待在机器上核对，此条和下面第 92、108 行互相对不上）：（VPS 上的 lark-cli `auth login --domain im --scope im:message.send_as_user`，11-17 记为完成）：过目卡发出，我选了「按这个开始」（默认全部进 Triage）。修了一个坑：`+messages-search` 的 `--start/--end` 带毫秒（`.000Z`）会报 99992402 field validation failed，改成整秒 `+00:00`。首轮 12 条 → Triage 分出 archive / notify / draft，草稿成了审批 #2
- [x] 验收 M2（实机）：私聊派活到 demo → 工作台话题 → 推送卡 → 我批准 → `5b0fd4f` 推到 demo 远端 → 完成报告；「10 分钟后提醒我」按时到点
- [ ] 验收 M1（工作群有人 @我 → 草稿卡 → 发送；先自己回了 → 作废）：等我的用户授权（要租户审批；授权状态待在机器上核对）
- [ ] 真仓库的推送凭证（GitHub）还没配；目前只有本地演示仓库
- 已知：各任务目录都归 sbot-w，任务之间能互相读（先接受）。重审条件：节点化以后任务不在 VPS 上跑，这条可能直接不适用；任务回到 VPS 上跑，或任务里带了别人的内容时重审

### 附2.3 M3a 进度（2026-11-17）

M3 拆三段：**M3a** 记忆底座 + 定时 + 巡检（本节）；**M3b** 控制台（tailscale serve 8444 → unix socket）；**M3c** 复盘、前瞻、timeline、随手记、self/、habits、noticings、周体检卡、style notes。

新模块：`wiki`（页面可见性、`pages_fts` FTS5 trigram + 短词 LIKE、`index.md` 代码重建、`log.md`）、`dream`（夜间整理）、`digest`（先安静 + 早报事实）、`sentinel`（巡检）；`timers` 重写成 follow-up + `config/jobs.yaml` 两种。

- [x] **可见性**：self/、journal/ 恒 owner；shared/ 为 shared；projects/ topics/ sources/ groups/ 为 work；其余 owner。frontmatter 只能收窄。`memory_search` 走全文索引并按读者过滤
- [x] **jobs.yaml**（热加载）：`dream` 03:00、`dream_diff` 08:25（改动发管理群）、`morning` 08:30（代码攒事实 → 主 agent 在私聊写早报）。晚 15 分钟以上记 missed 不补跑；上一次还没处理完就 skip；私聊 `/job` 列表、`/job <名字>` 立即跑
- [x] **Dream**（§读1.3 由代码执法）：只能 `memory_patch` USER.md / MEMORY.md / people/ groups/ projects/ topics/；每处必须引用 journal 行，按行上的 src 判：USER/MEMORY 只收 owner 和 owner 会话的收尾；别人说的要写成「X 说」；web 只进 projects/ 且带链接；USER.md 改动先过 expert；4000 字上限；一晚最多 12 处，一处一个 commit。管理群回「回滚 <sha>」撤销
- [x] **先安静**：没人说话触发、且带 quota 的事件（follow-up 到点、任务完成/失败通知）计数；当天超过 `gate.yaml proactive_daily_cap`（默认 6）就压下，并进第二天早报。任务来问话、早报本身不计
- [x] **巡检**（纯代码，5 分钟一次，同一项 6～24 小时内不重复）：审批等超 2 小时、对话轮卡 20 分钟、任务 20 分钟没输出、outbox 失败、代理 30 分钟错误率 > 30%、当日花费到预算 80%（`gate.yaml daily_budget_usd`，默认 $10）、飞书用户授权不在、定时任务失败
- [x] `core/test/m3-smoke.ts`（临时 home + 独立代理端口，核心不用停）全过；`--live` 跑一次真 dream：3 处修改（USER.md 过了 expert），群里「老王说我同意了周五上线」只进了群页面且标注未确认，约 $0.06
- [x] 已部署；第一次巡检就报了「飞书用户授权不在」（当时预期，每 24 小时提醒一次；授权现状待在机器上核对）
- [ ] 资料 ingest 到 rustfs 推后
- [ ] 第一次真实早报和 dream：2026-11-18 08:25 / 08:30 看（结果待补）

### 附2.4 M3b 进度（2026-11-17）

控制台：`https://<host>.<tailnet>.ts.net:8444`（只在 tailnet 内可达）。`tailscale serve --bg --https=8444 unix:/run/sbot/console.sock`。2026-11-18 加公网入口（§触5.1）：`web.origin` 指向的 443，经 nginx 到 `/run/sbot-web/console.sock`，密码 + 会话 cookie。

- [x] **入口与鉴权**：`node:http` 听 `/run/sbot/console.sock`（目录 0700 sbot，由 systemd `RuntimeDirectory` 建，只有 root/tailscaled 能连）。每个请求必须带 `Tailscale-User-Login`，并且在 `config/console.yaml owners` 里，否则 403。非 GET 还要带 `x-sbot-console: 1`（防 CSRF）。CSP `default-src 'self'`，不用内联脚本。本地开发用 `SBOT_CONSOLE_PORT` 听 127.0.0.1
- [x] **页面**：状态（今日花费/预算、审批、在跑的、连接与健康、定时任务可「现在跑」、记忆）· 流转（按天分组：对话 run、群消息、任务、审批、事件，点开看每一步）· 用量（7/14/30/90 天，按档堆叠日花费 + 预算线、按小时、按请求方、按模型，可切表格）· 模型（三档换模型、预算、端点、密钥）· 群（搜索、筛选，always / @我 / 摘要 / 关闭 四档切换）· 记忆（改动 diff + 撤销、页面浏览、搜索）· 配置（8 个 yaml 在线编辑 + 历史）
- [x] **改配置**（和卡片、命令走同一条路）：先比 hash（中途被改过就 409），再解析 YAML，用 `schemas.ts` 的 zod 校验，写入并 git commit「(via console)」，记 `config_changes`（source=console），管理群发 diff。`widening()` 识别到放宽上限、删敏感词、加 owner、改 repo URL 时，另发一条 ⚠️。console.yaml 不允许把自己移出 owners
- [x] **密钥只写**：原子写 `secrets.env`（0600）。接口只返回名字、是否已设、谁在用；管理群收到 🔑 通知，不带值；值不进日志、不进 git
- [x] 实测：没带头 / 别的用户 / PUT 没带 CSRF 头都是 403；YAML 写错、schema 不符、hash 过期、把自己移出 owners、空密钥、非法模型名都被拒，配置仓库没被弄脏
- [x] 顺手修：observer 的 `+messages-search` 时间不能带毫秒（99992402），改成整秒 `+00:00`
- [x] 我在「模型 → 密钥」填 `FEISHU_APP_SECRET`
- [x] 端口：控制台用 8444；客户端如果开了 TUN 类代理，要绕过 `*.ts.net`、`100.64.0.0/10`
- [x] **公网入口**（v0.17）：两个入口各一个 socket、各信各的身份证明；`core/test/console-web-smoke.ts` 55 项全过（公网入口带伪造的 `Tailscale-User-Login`、没 cookie、mac 错、别的 key、过期、未来时间都被拒；登录要本站 Origin，按 IP 和总量限流；写操作要 cookie + Origin + CSRF 头；密码哈希和会话密钥不能从控制台写；没 `web.origin` 时 404；tailnet 入口行为不变）
- [x] 公网入口上线（2026-11-18）：Cloudflare 加灰云 A 记录、`install.sh <host>`（Let's Encrypt、nginx、`/run/sbot-web`）、`console-passwd`、经控制台写 `web.origin`。从公网实测：HTTP/2、证书有效，没登录跳登录页 / 接口 401，伪造 `Tailscale-User-Login` 读写都是 401，外站提交登录 403。同一台 Mac 上 8 次请求：tailnet 1.1～5.3 s（中位约 2.7 s），公网 1.1～2.9 s（中位约 1.5 s）
- [x] **响应性能**（§触5.5）：`core/test/console-perf-smoke.ts`。同样的首屏 6 个请求，正文 64 KB → 18 KB，刷新 64 KB → 0（全 304）；5 条 SSE 连接 12 秒的核心 CPU 121 ms → 14 ms

### 附2.5 M3c 进度（2026-11-17）

原 §15 陪伴的大部分 + §进2 A 级。复盘和前瞻不另起进程：定时任务（或事收）把代码整理的事实和 skills/ 里的方法塞进我的 DM lane，主 agent 开口，我的回话在同一个会话里接着聊。

- [x] **时间线**：`timeline` 视图（我私聊说的、我在群里说的、随手记、代发、审批、任务、事、前瞻、回看、复盘），`timeline_query` 按时间 / 事 / 领域 / 关键词查。日历没进（要飞书日历 scope，等我点头）
- [x] **随手记** `note_add`（life_notes，带领域 work/family/friends/body/mind，同时写 journal）
- [x] **前瞻** `outlook_submit` / `outlook_revisit`：日 1 条、周 / 月 / 事 3 条，写下不改，回看单独追加；周、月写 `self/outlooks/<期>.md`。早报加「今日留意」（最多 1 条，挂在周 / 月前瞻下）
- [x] **复盘** `review_submit`：日（21:30，安静的日子不发；周日 / 1 号并进周 / 月复盘）、周（周日 20:30，+ 下周前瞻）、月（1 号 20:00，+ 本月前瞻；1/4/7/10 月加季度清理提问）、事收（matter_close → closing 时排进这件事的 lane，复盘写回事的页面，状态 reviewed）。没有我的原话就记「未聊」，agent 的对照丢掉。问题反馈记 `review_question` 信号
- [x] **习气 / 节律**：`self_items` 表，代码生成 `self/habits.md`、`self/rhythms.md`（visibility: owner）。dream 用 `self_candidate` 提候选（只写行为；我的原话 1 条就够，推断的至少 2 条；一夜最多 6 处）；只有我能认（`self_mark` 要 `owner@` 来源 + 原话）
- [x] **谁先看见 / 送一程**：noticings 表；记成我先看见必须引我这次的原话；连续 3 次我先看见 → 送一程（不再主动提）；送一程后 agent 连续 2 次先看见 → 问我要不要再提醒。参数在 `config/self.yaml`
- [x] **风格笔记 + 例子库（§进2 A）**：审批改稿意见、草稿被我自己回复作废都记 journal（owner@approval）；dream 可写 `style/*.md`、`self/guidance-notes.md`（只认我的话）；Triage 起草前带上 style/general.md + 匹配群名的笔记 + 这个群最近 3 条批准稿 + 我最近 5 条发言
- [x] **办事体检卡**（周一 09:05，管理群）：起草五种结局、平均改几轮、分拣分布、「可能漏了」、任务、主动消息、专家、出错 run、复盘聊 / 未聊、按请求方花费，各带上周对比；只有指标
- [x] **隐私（§读5.1）**：飞书里 memory_read 读不了 self/habits.md、rhythms.md、charts/（用 self_list；v0.23 起我私聊里亲手问的可以读，§读5.1）；管理群 dream diff 对 self/ 只报候选数
- [x] `core/test/m3c-smoke.ts` 33 项全过；已部署，jobs.yaml / self.yaml 已提交
- [x] 顺手修：lark 用户 token 进入 `needs_refresh` 时 observer 当成「没授权」停了调用，于是永远不会刷新（每 2 小时停一次）。现在 refresh token 有效就照常调用，调用时自动刷新
- [ ] 没做：节气月（self.yaml `month: solar_term` 先按公历月）、日历进时间线、控制台的时间线 / 习气 / 前瞻页面、lens-notes（M6）
- [ ] 第一次真实日复盘 2026-11-17 21:30；周复盘周日（11-22）20:30；体检卡 11-23（周一）09:05（三项结果待补）

### 附2.6 M6 进度（2026-11-17）

- [x] **镜头插件** `/opt/sbot/plugins/sbot-lens` v0.2.0（root 只读）：紫微（chart / natal / zhanbu）+ 六爻（liuyao-guanxiang）。跑在密封 worker 里：sbot-w、空 egress（没网）、只给 Bash/Read/Write/Glob/Grep/Skill，显式 skills 白名单，15 分钟、60k 预算
- [x] **解读账本**：`readings`（写下不改，带 profile_version = 镜头 + 设置 + 出生信息 + 插件版本的 hash）、`reading_revisits`（只记我的原话）。盘冻结在 `self/charts/<lens>/<版本>/`
- [x] 工具 `lens_reading`（L1，我）、`readings_query`、`reading_revisit`（只认 owner@）。同一件事同一门镜头只看一次（渎则不告），事情变了写明原因才再看；月视图写下就冻结
- [x] 出生信息只在 `config/self.yaml`（控制台填，保存时管理群只报行数）；飞书里不问出生时间，不贴盘
- [x] 复盘接上：周复盘带本周到期的 claim，月复盘带上月 / 本月看法和 `self/lens-notes/`，事收带这件事的看法；dream 只从我的回看原话写 lens-notes，不打分
- [x] `lens_month` 每月 1 号 06:00 排流月；`core/test/m6-smoke.ts` 离线全过，`--live` 一卦六爻真跑通（$0.14）
- [x] v0.23：生辰表单、`self_profile`、`self_page`、六爻日周月例行看法；`core/test/self-profile-smoke.ts`
- [ ] 没做：控制台的看法 / 盘页面；节气月

### 附2.7 M7 进度（2026-11-17）

§进2 B 级的闭环骨架：信号 → 回放样本 → 提案 → 回放 → 一张卡 → 生效 → 两周回看 → 一键回滚。

- [x] **可调文件**（`src/tuning.ts`）：`tuning/triage.md`、`tuning/draft.md`、`tuning/main.md`（追加到分拣 / 起草 / 主 agent prompt 末尾）、`skills/review/SKILL.md`、`skills/outlook/SKILL.md`。都在 agent-home（git），visibility 默认 owner。主 run 和起草 run 的 `versions_json` 记每个文件的版本
- [x] **回放样本** `eval_cases`（代码收，期望答案都是我的）：批准稿的最终文本、我自己回复作废的那条、触发草稿的消息（批准 / 自己回 → raise，拒绝且说「不用回」→ no_draft）、分拣漏（判归档 / 忽略后 2 小时内我自己在群里说话）
- [x] **improve 任务**（每天 02:30 检查）：≥ min_signals（10）个新信号且离上次 ≥ 7 天，或满 28 天；有待批提案卡就不跑。`/improve` 强制跑一次，`/improve status` 看样本和提案
- [x] 一次 expert 调用（无工具）出 ≤ 3 条提案；代码校验：文件白名单、每条 ≥ 2 个真实证据 id、确有改动、SKILL.md 不能丢 frontmatter、和 8 周内被拒的太像就丢
- [x] **回放**：分拣 → 新旧 prompt 各判一遍，比漏 / 多起草；起草 → 新旧各写一稿，expert 盲评（A/B 顺序按 hash 打乱）对照我实际发的。花费按 run id 前缀累计，到 `gate.yaml improve_budget_usd`（默认 $3）就停，改大会在管理群单独提醒
- [x] **一张卡**（approvals kind=proposal，72 小时）：问题、改动、证据、回放结果、逐行 diff、花费。批准 → 写文件 + 提交 agent-home + 14 天后回看；期间文件被改过的不覆盖（conflict）。拒绝 / 过期都记下；话题里回复 = 改一下（expert 按意见重写、重新回放，卡片 v+1），以「拒 / 不要 / 算了」开头算拒绝并记理由
- [x] **两周回看**（每天 09:10）：按文件选体检指标，前后各 14 天对比 → kind=rollback 卡（回滚 / 保留，不理就保留）；回滚只在文件还是批准时那版时才自动做
- [x] 顺手修：体检把 Triage 发出提醒后的 `notified` 也算进「提醒你」，「可能漏了」也不再把已提醒的当成没提醒
- [x] `core/test/m7-smoke.ts` 离线 30 项全过；`--live` 一次真跑：从种子数据提了 1 条 tuning/triage.md（社交类 @我 只提醒不起草），回放多起草 1 → 0，$0.09。已部署，jobs.yaml 已提交
- [ ] 没做：C 级（代码 PR 提案）、按角色换档位的提案、worker 返工信号、控制台的提案 / 回看页面

### 附2.8 M8 进度（2026-11-17）

§读2 以事为轴：事件账本、信息源、导入。

- [x] **事件账本**（`src/events.ts`）：Triage 一次调用同时出动作和事件（kind × level），代码校验：序号必须在这批里、事的编号必须是正在进行的、不认识的 kind / level 落回 info / fyi；同一批里我已经回过的直接记成 done。提醒按事 / 话头分组，要你回 / 拍板在前
- [x] **自动关**：我在原处说话（回复某条就只关那条）、草稿以我的名义发出 → done；草稿被我拒 → dropped。都是代码从我的行为判断，不让模型猜
- [x] **串起来**：Triage 的输入带上正在进行的事（标题、`keys`、最近在哪些地方）和最近 7 天的话头；话头一周里跨 ≥ 2 处出现 ≥ 3 次，就进早报的「可能该起局」。挂上（`matter_link` 或控制台）后话头变成这件事的 key
- [x] **信息源**（`src/sources.ts`、`config/sources.yaml`）：飞书私聊（`feishu.dm`，默认关）、git、fetch、command 插件。新增或放宽在管理群醒目提醒；插件要核心自己的密钥直接拒；stderr 打码
- [x] **导入**（`src/importer.ts`、`import/PROMPT.md`、`import/example.json`）：`sbot-import/1` 直接导；其他材料由 work 档分块整理（≤ 6 块，3 块并发）。预览显示哪些是新的、哪些并进已有的事 / 人；导入后管理群一句话；撤销按 `[src=import:<id>]` 找回去
- [x] 工具：`matter_open` 可带 topic / keys，`matter_link`（L1）、`matter_events`（L0）、`event_update`（L1），都只给 owner；早报加「等你回 / 拍板」「按事」「可能该起局」三段；时间线多了「事件」
- [x] 控制台：待办、生活 › 事 / 导入、它自己 › 信息源（§触5.2）
- [x] `core/test/m8-smoke.ts` 离线全过（分拣、自动关、话头、信息源三种 kind + 插件密钥规则、导入预览 / 应用 / 合并 / 撤销）；`--live` 真跑分拣 3 个地方和一次原始材料导入，$0.05；m7 回归全过
- [ ] 没做：微信侧的事件（等微信接入）；控制台里编辑 sources.yaml 之外的插件管理（插件只能我在服务器上装）；我纠正事件级别 / 归属算不算 §进2 的信号（D 级，等我定）

### 附2.9 因缘进度（2026-11-18）

§读4 人、事、资料的图谱。

- [x] **登记**（`src/graph.ts`）：people.yaml（只读）→ 人物页 → 飞书 / 微信里说过话的人 → 事件里的 actor，按 ID 和名字认人；名字有两个人对得上就不猜
- [x] **构建**：消息（挨着说话、@、在哪个群、私聊）、事件（谁在哪件事里、事在哪）、页面（链接、提到、事的「关键人」）、资料（喂过哪些页）、我记的关系。纯代码，最多 15 分钟重算一次，打开控制台或工具查人时触发
- [x] **圈子**：带权标签传播；名字取大家最常在的群。**因缘**：初见（在哪、同场有谁、我在不在）、最近一次、每月往来
- [x] **纠正**：改名、分圈子、隐藏、合并、拆开叫法、记关系 / 认 / 去掉；people.yaml 字节不变
- [x] 工具 `person_lookup` / `person_path`（L0）、`person_relate`（L1，只能记推测），只给 owner；控制台 生活 › 人 / 因缘（§触5.2）
- [x] `core/test/graph-smoke.ts` 离线全过（登记、各类边和可信度、self/ 不进图、圈子、初见、路径不经过我、借机观察、纠正、工具权限）
- [ ] 没做：从对话里自动记关系；周复盘里的因缘段；增量构建（见「仍然未决」）

### 附2.10 注意力窗口进度（2026-11-18）

- [x] `gate.yaml attention`（校验、热加载、按地方覆盖、缩短时醒目通知）；notify / draft 等窗口，escalate 默认不等（§读2.4）
- [x] 「我回应了」一条规则，分拣前后说的话都算（§读2.5）；不用回的提醒按已读过滤、受每日上限约束，超出的进早报（§寸2）
- [x] `core/test/attention-smoke.ts` 离线全过；m7、m8、triage-address 回归全过
- [ ] 没做：飞书里在某条消息下新开话题回复时，那条消息记录上没有 thread_id，对不上，这种情况会多提醒一次

### 附2.11 飞书邮箱进度（2026-11-18）

§读2.1 的 `kind: feishu-mail`。

- [x] **读取**（`src/source-mail.ts`）：收件箱和已发送，只用三个读接口；基线、分页、去重、敏感主题跳过
- [x] **判定和清洗**：`to_me` / `from_me`、一个邮件会话一个地方、去引用、去签名、截断
- [x] **分拣围栏**：外面的文字写不出 `<untrusted>` 标记；群消息升级给主 agent 时也包着；信息源不升级，封顶到提醒
- [x] `core/test/mail-smoke.ts` 离线全过（假 `lark-cli` 和虚构邮件）；m7、m8、graph、attention、triage-address 回归全过
- [ ] 没做：自定义文件夹；附件；邮件的「打开」链接

### 附2.12 主线与每日整理进度（2026-11-18）

- [x] 主线 / 子事 / 合并、改动账本和撤销（§读3.1）；事件、keys、话头、页面、图谱跟着走
- [x] Triage、早报、提醒、控制台按主线；导入按主线总结，预览给数量和提醒（§读2.6）
- [x] 每日整理（§读3.2）：卡片、控制台、主 agent 工具三个入口，走同一套操作
- [x] `core/test/matter-review-smoke.ts` 全过；m7、m8、mail、graph、attention、triage-address、console-web、m3c 回归全过；迁移在线上库的副本上演练过，副本已删
- [ ] 没做：卡片在真实飞书里的显示和点击，上线后第一张卡才验证得到

### 附2.13 seed 同步进度（2026-11-20）

- [x] `memory.ts`：启动时按 `seed.state` 比对；没动过的换上（一个提交），它的规则等「更新 seed」，改过的只报一次；通知和上线通知合成一条（§底1.5）
- [x] 线上实例先手动同步到 v0.24 的 SOUL、AGENTS 和两份方法（比对过都等于旧 seed，没有手改；我授权），之后由这套机制接管
- [x] `core/test/seed-smoke.ts` 全过
- [ ] 没做：控制台里看哪些在等我点头；通知没理之后不再提醒

> v0.26 七批的清单是按讨论日期记的需求，不是施工顺序。施工顺序、代码事实、验收都在技术设计里重排（2026-11-27 评审后我定：先修设计，再写技术架构设计，再开一个长程任务实现，可能整个重写）。下面留作需求清单，已知的错写在 §附2.21。

### 附2.14 触点第 1 批待实现（2026-11-22，§触1.1）
- [ ] `gate.yaml` 加 `push`（默认值见 §触1.1）、schema、表单描述（§触5.6），放宽项进 `widening()`
- [ ] 推的出口统一过一道：对话中先等（安静 5 分钟，最多推迟 30）、夜间只记不发、`night_allow` 按类别放行、夜里发过消息 30 分钟按白天；攒下的进早报“夜里来的”
- [ ] 它自己设的 follow-up 落在夜里挪到夜间结束；我定时间的照发
- [ ] 早上一次：整理卡等早报发出后再发；`dream_diff` 默认改 08:30，早报带一句“昨晚记忆改了 N 处”
- [ ] “等你”卡加暂缓三档（今晚 20:00 占 1 条额度；明早、下周一并进早报），截止早于暂缓的档不显示
- [ ] 任务完成、失败私聊只推一句 + 话题链接（`tasks.ts` 现在贴最多 3000 字）
- [ ] 它想到的建议每天 ≤ 3 条、7 天收进“过期”
- [ ] 已读按人算（客户端做时一起，§触6）

### 附2.15 分寸第 2 批待实现（2026-11-23，§寸）
- [ ] `self.yaml` 加 `measure`（§寸8）、schema；`selfConf()` 先读 `measure`，旧顶层键照认
- [ ] 淡了的计时：`noticings` 里 agent 先提、我只附和且无新事实的，不重置（`life.ts` 淡了判断）
- [ ] dream prompt：情绪当下的自我否定不提炼进 USER.md
- [ ] `self_items` 加 `side: drain | nourish`（耗、养），`life.ts` 渲染分组；`self_list` 可按 side 筛；切省心时翻 `ease_flip` 条认可的养
- [ ] 驳回指纹：建议、前瞻条目、习气候选记驳回指纹，代码挡；出建议前 light 档比对最近驳回；新证据再提一次的标记
- [ ] 沉降层：matters、话头、follow-up、readings、crosschecks 按 §寸4 判沉降，默认输入只取活跃层，检索不过滤，有新动静回活跃层
- [ ] `VOICE.md`：seed 加文件，口吻默认值从 SOUL 挪过去；`systemPrompt()`、`promptFiles()` 在我自己的会话（我亲手发消息的那一轮）加载，别人的会话不带；dream 不可写
- [ ] 口吻起头：首次私聊长聊或填完出生信息后，起一次 lens（口吻一面），拟稿等我点头；月度看法加口吻一面，月复盘末尾 ≤1 条口吻调整

### 附2.16 读参改第 3 批待实现（2026-11-26）
- [ ] runner：owner 会话每轮带 `self/practice.md`（截短）和本月、本周前瞻要点（§读1.2 早写了，代码没做）
- [ ] 今日留意、周月前瞻、起局的 prompt 先对着功课；月复盘末尾问功课、可带 1 条功课参考（和 §寸7 同一场）
- [ ] 关键时刻提功课：主 agent prompt 一行；“这类时候别提”存成偏好
- [ ] `self_candidate`：推断的证据至少来自 `measure.infer_min_convs` 场不同对话
- [ ] `self_items` 加“对不上”标记，引用时跳过；周、月复盘带上待问的；回答写成范围
- [ ] `forget`：主 agent（我亲手那一轮）、控制台、dream 共用；archive + 90 天清；dream 删改比例和净增上限、没日期的行不删；绕开 forget 少掉的行放回；写失败保旧
- [ ] “彻底删”：清 archive、journal 行、改写 agent-home 历史、处理含它的备份，私聊回报清了哪几处
- [ ] 来源排除名单（群、人、邮箱），读取时代码卡住
- [ ] `memory_patch` 逐条改、比对出处数；dream 和控制台的改动在下一轮消息前面带“记忆改了”
- [ ] `memory_search` / `wiki_search` 第一行带完整度和原因（`wiki.ts` 现在 LIMIT 12 静默截断）
- [ ] `crosschecks` 落地时带上取信规则（§参2）

### 附2.17 办和底座第 4 批待实现（2026-11-26，§办3）
- [ ] 先核实（探针）：四种适配器各自怎么挂我们的 MCP 工具（Claude SDK `mcpServers`、Codex MCP 配置、pi `--mcp-config`、ACP `session/new`）；Claude 读节点 settings 时 `canUseTool` 什么时候被调到；Codex 审批请求和 `turn/steer` 的参数；ACP agent 的 `session/load` / `unstable_resumeSession` 支持情况；acpx 的库入口和权限回调够不够用（不够就用 ACP TS SDK）
- [ ] 节点程序（TS）：经中继连主、配对同 §触6.7（`role = node`）、上报 agent 和在线；`nodes` 表只放状态
- [ ] 适配器：Claude Code（Agent SDK，流式输入）、Codex（app-server）、pi（`--mode rpc`）、其余 ACP（acpx），对主是同一个接口；一个任务一个 session，`tasks` 加 node / agent / session_ref / attempt；`progress.md` 回传
- [ ] MCP server：`submit_report`、`ask`、`send` 等给节点 agent；反向开放给任何 agent，默认关
- [ ] 权限请求和 `ask` → 看一眼卡 → 答案回同一个 session；派到主以外的节点发通知不等；等看一眼时我发消息就先拒掉那条请求
- [ ] 插话：owner 会话的 pi 和 Claude、Codex、pi 任务插进进行中的这一轮；ACP 的排到下一轮
- [ ] 停（取消这一轮，未读的插话作废）和取消（不要了）两个动作；去掉暂停的说法
- [ ] 空闲释放：默认 1 小时没动静放掉进程、留 session，有活或等待点时不放
- [ ] 久没动静只显示、进"需要你处理"（默认 20 分钟，可改），不强停
- [ ] 去掉上限：`tasks.ts` 的 `LANE_OPEN_MAX`、`GLOBAL_OPEN_MAX`、`MAX_AUTO_RUNS`、`MAX_TURNS`、超时和看门狗 abort；`deploy/worker` 的 `RuntimeMaxSec`（要手动跑 `install.sh`）；每台机器可选 `max_parallel`
- [ ] 预算只告警：代理不再因预算 403，令牌无效和越档照旧 403；`daily_limit` 改 `daily_alert`，expert 超了照常把关
- [ ] 他人自动回复：去掉 `maxTurns ≤ 6`、工具 ≤ 4、共用日预算，只留承诺检测
- [ ] 主 agent 的 `bash` 和读写文件：只在我发的消息触发的 run，经本机节点以节点账号执行，核心守卫照旧；之后 seed 的 AGENTS 再加一行
- [ ] 旧写入按 `attempt` 丢；失联显示"等这台机器"，我点名换机器时带 `progress.md` 开新 session
- [ ] 崩溃熔断：同一条输入连崩两次就停、告诉我
- [ ] `jobs.yaml` 的 `check` 脚本：没事不叫模型，记 `skipped_by_check`
- [ ] 备份经节点连接存到任意节点，默认 Mac
- [ ] 主可移植：systemd、`sbot-deploy`、bwrap、iptables 变成 Linux 可选件；主用单独账号；Mac、Windows 上能起核心
- [ ] SDK worker 迁成服务器节点上的 Claude Code；Windows 微信机并进节点
- [x] 关掉 PR #15（2026-11-26）

### 附2.18 改进第 5 批待实现（2026-11-26，§进2.4、§进3）
- [ ] 节奏：`jobs.yaml` 的 `improve` 去掉 `min_days`（旧键忽略），`max_days` 照旧；有待批的提案卡也照跑，新提案另开一张卡，和待批卡里一样的丢掉（※ 和 §进2.4 不一致：以 §进2.4 为准，新发现并进待批卡，`target` 一样的不再提；`tech/03-hub.md` improve 节，W5 schema 改）
- [ ] 被拒的：`improve.ts` 的 `REJECT_COOLDOWN`（8 周）去掉，同一条一直挡；被拒之后有新案例当证据的可以再提一次，卡上写上次的理由；再被拒就不再提
- [ ] 回放预算只告警：`gate.yaml` 的 `improve_budget_usd` 改 `improve_alert_usd`（旧键照认），到了发告警，回放照跑完
- [ ] 卡发到哪：目标是 `skills/review/`、`skills/outlook/`、互参提示词的提案卡发我私聊，其余管理群
- [ ] C 级：提案 tier=C（问题、证据、想怎么改，不给 patch），批了 → `task_start` 派到默认节点，PR 链接回卡片话题；上线后按 core 的提交号两周回看
- [ ] 对不上：体检带上按目标文件挑的心得和风格笔记条目（不给整份 `self/`）；体检标出的 → `proposals.status=held` + 两边出处；周、月复盘的上下文带上挂起的条目，回答按范围写进心得或风格笔记；之后 seed 的复盘 skill 加一问
- [ ] 学到的：看里一处"学到的"（记忆、心得、风格笔记、范例库、提醒偏好、上线中的 B / C 级改动），每条能否决：`forget` 进 archive、撤范例、回滚、revert PR；否掉的同一条代码挡，有新证据可再提一次
- [ ] 成本信号：节点 agent 自报的 token 和耗时记进 `usage`，标明来源
- [ ] 周一体检卡：客户端能用后改成推一句，指标在看里

### 附2.19 客户端第 6 批 + 回头改待实现（2026-11-27，§触6、§触1.1、§办3）
- [ ] 客户端按 §触6.9 分阶段；P1 之前先上 `sbot-deploy` 的「`core/` 没变不重启」
- [ ] P1.5 spike（加上 §附2.20 那几项）：Keystore 不可导出密钥、中文输入法、切后台续上、Health Connect 包；Electron 跑通同一套界面；markdown 渲染包能关原始 HTML 和远程图片
- [ ] CI：`clients/` job；拿上一次发布的协议 schema 比，删字段、收窄类型就不过
- [ ] 在场：客户端报前台和正在看哪一条；`gate.yaml` 的 `push.presence`；在看不推、在场只加「等你 N」、不在前台或 3 分钟没操作算走开，走开后推还没处理的
- [ ] 事件流：工具调用的 delta 只发给展开了的连接
- [ ] 节点配对并进 `devices`，角色按 §附2.20
- [ ] 飞书：看一眼卡批和拒、任务话题里插话、停和取消节点上的任务
- [ ] 适配器报能力（插话、续接、回退、权限请求、提问）；统一事件；`AskUserQuestion` 转「问我」
- [ ] 看一眼：只认我答，别的 agent 的消息排到我答完；卡上命令、路径、参数完整显示，长的折叠
- [ ] worktree：同一台机器同一仓库已有任务在跑才开；PR 合了或任务取消列「可清理」，我点了才删
- [ ] PR 的 CI：节点盯检查，红了带日志叫醒同一个 session；只认我的评论；同一个 PR 连红 3 次（可改）发看一眼卡
- [ ] 额度：认出订阅上限，显示恢复时间，到点续跑并通知；节点报剩余额度，进「它自己 › 用量」
- [ ] 交接：代码按预算拼第一条要求、最近几轮、命令结果、`progress.md`，省掉的写明、可读回；原 session 不删
- [ ] 节点：连上时报版本和能力，太旧提示升级；升级先排空

### 附2.20 连接和设备第 7 批待实现（2026-11-27，§触6.7、§触6.4、§触6.6）
- [ ] 中继：先看 Paseo 的 `relay/` 能不能直接用；VPS 上自建，地址是配置；只转发握手过的通道，限速
- [ ] 主的 Curve25519 密钥（第一次启动生成，按 `secrets.env` 对待）；主不再在网络上监听 `/api/v1`
- [ ] Noise NK 通道（`Noise_NK_25519_ChaChaPoly_SHA256`）+ 帧计数器；握手后设备签一次性挑战；`/api/v1` 跑在帧里，`client_op_id` 照旧
- [ ] 配对：`device_invites`（一次性、10 分钟）；`sbot pair [--node]` 打二维码；已配对设备「加一台」；配对码放链接 `#` 后
- [ ] `devices` 加 `role`、`push_token`、`removed_at`、`removed_by`，去掉 scope、过期和入口；`device_audit`；`nodes` 只放状态，身份在 `devices`
- [ ] `node` 角色：批不了审批、答不了看一眼卡、不能发起对话、读不到 `self/` 和命盘；有测试
- [ ] 删：当场断通道、排队的输入作废、发起的 run 停掉；新设备、删设备、新 IP 段在客户端和渠道通知一句
- [ ] `console.yaml` 连中继的开关，打开走 `widening()`
- [ ] agent 做的 HTML：对话里一行，点了交给系统浏览器；安卓先存文件再交
- [x] 看文件（2026-12-06，§触6.4）：安卓 App 里直接看本机截图、md、txt、html 和 agent 的 HTML，能批注回来源任务或对话；主上 `GET /api/v1/local-file`
- [ ] 飞书：`/pair [node]`、`/devices`、`/devices rm <id>`；回邮件起草 → 审批卡 → 批了发
- [ ] 系统通知（D15，§触6.3）：FCM 令牌经通道交给主；主用 FCM HTTP v1 发（服务账号密钥按 `secrets.env`），`personal` 只发「有一条私人的」；FCM 收下了不推飞书，没令牌或令牌失效推飞书；安卓通知渠道按类别分；`console.yaml` 开关默认关；Electron 在后台经通道弹
- [ ] spike（§触6.9 P1.5）：开着 FlClash 时 FCM 收得到、Hermes 上的 Noise 速度、Keystore、Electron 密钥放 IndexedDB 还是系统钥匙串、HTML 交给浏览器后 localStorage 存得住
- [ ] P5：tailscale serve 和公网密码入口随旧控制台撤（`deploy/console-web/` 要手动收）

### 附2.21 交给技术设计（2026-11-27 评审）

评审（总报告 R/Y/IZ/IC 编号）里属于施工和代码事实的条目，在技术设计里落实；设计文件这次不改。**已交接（2026-11-27）**：每条落在 `docs/tech/` 哪个文件，见 `docs/tech/README.md` 末表。

- **R2 施工波次**：
  - 每波写明前置、端到端验收、要手动跑的 `install.sh`、复用哪些模块、做完删哪条旧轨
  - 漏排的前置：省心模式、`crosschecks`、`body_entries`、`matters.paused`、已读状态
  - 第 4 批依赖第 7 批（中继、Noise、`devices`）
  - P1.5 收成 4 项探针，挪到 P1 前面，每项写数字门槛和不过时的退路：Noise + Paseo relay；FlClash 下的 WSS 和 FCM；RN Web 进 Electron；Keystore 和 `safeStorage`
  - 安卓 HTML 的 `localStorage`（IC-14）、Electron 私钥放钥匙串（DC-16）并进上面的探针
- **R3 解开写死飞书**：
  - 6 处：`main.ts:51`、`outbox.ts:48`、`timers.ts` 的 `ownerTurn()`、`dispatcher.ts:40–42`、`life.ts:25`、`dream.ts:32`
  - `retry.ts`、`approvals.ts`、`sentinel.ts` 只往 `admin_chat` 发，一并解开
  - `sbot-deploy` 改成比较 `git rev-parse "$sha:core"`，并记下检查过的 sha；改完手动跑 `deploy/core/install.sh`。这件事做完之前，不往 `main` 合 `clients/`
- **R1 代码部分**：
  - `dispatcher.ts:171` 的 `src` 一律是 `owner@`，改成按 `ownerTyped` 给
  - `self_mark`、`reading_revisit` 只看来源前缀，改查 `ownerDirect`
  - `memory_read` 的 `self/` 守卫只在飞书渠道、只盖了三个路径
  - 工具守卫一律按 §底3.1 三列表来
- **R7 代码事实**：
  - 令牌无效回 401（`proxy.ts:135`），越档回 403
  - 没有 `daily_limit` 这个键。真实的键：`models.yaml` 的 `budgets.daily_cost`、`budgets.run_output_tokens`，`gate.yaml` 的 `daily_budget_usd`、`expert_daily_limit`；写明旧键怎么兼容
  - `budget_exhausted` 的联动：`dispatcher.ts` 194/196/236、`tasks.ts` 391/417、`commands.ts:57`
  - 去掉 `MAX_CONCURRENT`；`MAX_WORKERS=1` 按 D2 去掉；`DEFAULT_BUDGET` 一起处理
  - §附2.17 写的「他人自动回复」改成「M5 还没做，做的时候直接按新规则」
  - 加载 `VOICE.md`、`practice.md` 要改的是 `dispatcher.ts` 的 `systemPrompt()` 和 `memory.ts` 的 `promptFiles()`，不是 `runner`
  - 检索工具是 `memory_search`，它在 `wiki.ts` 有三处截断，都要报完整度
  - 和待批提案卡去重时按 `target` 比（`improve.ts:269`）
  - 主机模式的 `MemoryMax=6G` 留着
- **Y2 协议细节**：
  - `node/`、`relay/` 在仓库里放哪，能不能 import `core/protocol/`，归不归 `sbot-deploy` 管
  - 一套帧格式；大载荷的拉取
  - 中继的域名和 TLS，防人抢注册、防洪泛，多路复用
  - `/pair` 唤起 App 用的 scheme
  - 远端节点怎么调主的 MCP 工具
  - `client_ops` 的清理规则
- **Y5 表和列**：
  - `self_items.side` 和旧行的默认值；「对不上」标记；`usage` 的来源列；`proposals` 的 `tier` 等列
  - `proposals` 的默认状态：代码里是 `'proposed'`，§底5 写的是 `'pending'`
  - 沉降层怎么算（`matters` 没有 `last_activity_at`）
  - `jobs.yaml` 的 `check` 契约
  - 来源排除名单放在哪个 yaml
- **Y6**：§底5 按代码重写。
- **Y8**：写一段量级估算，包括后台任务每天的花费、`requests` 留 7 天的大小、SQLite 一年涨多少。
- **Y11 代码同步**：
  - 改配置键时同步 `config-form-specs.ts` 和 `widening()`
  - 打开 FCM 开关要走 `widening()`
  - 表单里的 `min_days` 删掉
  - 改 seed 里的 `jobs.yaml` 不会动线上配置
  - 新加只读工具时同步 `READ_ONLY_TOOLS`
- **IZ-10**：协议 schema 比对的 CI，等真有外面的旧版 App 再做。
- **`core/src/main.ts:1`**：注释里引用了 §附3，跟着改。
- **IC-11**：工具调用进行到一半时换模型怎么处理，做个探针。

## 附3 里程碑

M0–M8 是历史里程碑，以后的施工顺序见 `docs/tech/09-waves.md`。

| | 内容 | 验收标准 |
|---|---|---|
| **P0** | §附2 的探针脚本 | 全部有结论；不通过的项都写好了替代方案 |
| **M0 内核** | inbox + Dispatcher + `Runner` 接口（按 P0 结论接 pi 或 SDK；resume + 兜底）+ 与 harness 无关的工具层 + LLM 代理（先只接一个档）+ 飞书私聊 + 发件箱（只有 L0）+ `/model` + systemd（核心 `OOMScoreAdjust`，worker 用 scope 限 `MemoryMax`）+ 每晚备份到 `sbot-backup` + rustfs 受限 key + SOUL.md / AGENTS.md 写入红尘里修的立场和分寸 | 飞书私聊能聊；kill 进程后消息不丢、不重复回；用量能看到 |
| **M1 审批与观察** | 闸门 + 提交式审批 + 状态机 + 管理群卡片 + observer（过一遍群列表、敏感和外部群默认值、回环过滤）+ Triage + 起草 run + `/group` + **记录信号**（审批的修改意见和最终版本、起草的输入快照、runs 的版本号；只记录，不分析） | 有人在工作群 @我 → 几分钟内管理群出现草稿卡 → 我点发送 → 以我的身份发出；我先自己回了的话，卡片自动作废 |
| **M2 任务与事** | Task Engine + `sbot-w` 隔离 + 挂起式审批 + 工作台话题 + follow-up 定时器 + 三档路由 + matter（事）+ 起局（事实盘点、问发心、检查点，暂不带镜头） | 私聊派活 → 工作台开话题 → worker 申请 push → 卡片批准 → 推送成功；"周三提醒我"到点就提醒 |
| **M3 记忆与控制台** | journal 来源标签 + **知识库**（raw 入 `sbot-raw`、ingest、`index.md` / `log.md`、`pages_fts` + `wiki_search`、好答案回收、visibility）+ 备份异地副本 + dream + 晨间 diff + schedule（早报）+ Sentinel + 先安静 + 控制台（状态、模型、群、记忆、用量）+ 复盘（事收、日、周）+ 前瞻（早报里的今日留意、周前瞻；只用事实、习气、节律，不带镜头）+ 时间线视图 + 随手记 + `self/` 档案 + 习气和节律候选 + guidance-notes + 风格笔记和范例库（§进2 A 级）+ 每周一张"办事体检"卡（只有指标，不出提案）+ `noticings` 记录和"送一程"（复盘顺序的调整后置到 M7） | 一周后 MEMORY.md 里有内容，而且都是我认可的；手机上能切群开关和模型；一件事收尾后，agent 先给事实初稿，再用几个问题引我说出当时的想法和感受；周日晚收到"回看本周 + 看下周"，下个周日它会把上周的建议拿出来问我 |
| **M4 微信读** | Windows 边缘 + reader + owner 会话 + 微信群 Triage + 摘要 | 能在微信里跟它聊；每晚收到群摘要 |
| **M5 微信写与他人** | sender（唯一备注 + 标题校验 + 发送确认）+ 他人会话（现在只留承诺检测，§底3.4）+ auto 规则 + 剩下的控制台页面 | 老婆问日程自动回；让它查资料整理表格时先弹审批卡；点"以后自动"后同类事情不再问我 |
| **M6 镜头与月前瞻** | lens 角色 + 统一输出格式（含 horizon / period）+ 解读账本（看法先记下、到时回看、我说感受）+ lens-notes + 紫微接入（现有 skill，流月）+ 月复盘加月前瞻 + 季度心得过目；六爻 skill 单独做好后接入；八字后续。不依赖微信，可以提到 M4 之前做 | 起局时能起一卦，月初能看流月，看法自动记下；到了时间，在复盘里被拿出来回看；一个月后 lens-notes 和 guidance-notes 里有基于我回看感受的笔记，下个月的前瞻明显引用了它们 |
| **M7 自我改进** | improve run（按信号量触发的体检，含 wiki lint 的重活）+ 陪伴信号 + 复盘顺序随熟练度调整+ 评测集自动攒 + 回放评测 + B 级提案卡 + 上线带版本 + 两周复查和一键回滚 | 一个月里至少有一条提案带着新旧对比被我批了；上线两周后卡片告诉我指标是变好还是变差；回滚一键生效 |
| **M8 以事为轴** | 事件账本（kind × level × state，自动关）+ 话头和 matter keys + 信息源（飞书私聊、git、fetch、command 插件）+ 导入（格式、提示词、预览 / 应用 / 撤销）+ 控制台的事件、导入、信息源页（§读2） | 两个群加一个私聊在说同一件事 → 早报里它们在同一件事下面；要我回的那条，我在原处回了以后自己消失；从别的工具导出的总结一次导进来，事和人都在，撤销干净 |

**后置（等前面的跑稳了，再看需不需要）**
- 撤回时中断正在跑的 run 之外的细节、`forkSession`（`/steer` 2026-11-26 提前，§附2.17）
- `audience` 维度、仅 bot 群（`observe_p2p` 已由 v0.13 的 `feishu.dm` 取代）
- 每人预算、大部分 expert 触发场景（大任务审计划、连续失败诊断）、按事项类型细分的 auto 规则
- 模型预设方案、多档 vision 降级链、控制台里的 8 项探针 UI（定时任务的检查脚本 2026-11-26 提前，§附2.17）
- fallback 端点：原列在后置，已经做了（`proxy.ts` 199–210）

**砍掉**
- 边缘指令签名（现在走端到端加密的中继，§触6.7）
- 由模型驱动的 heartbeat 和 HEARTBEAT.md（改成 Sentinel + follow-up）
- `declare_work`（改成硬上限 + `request_approval(plan)`）
- 工作量 S / M / L 三档（合并成自动 / 审批两档）
