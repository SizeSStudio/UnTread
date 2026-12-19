## 底1 运行模型：五件套

always-on agent 并不是一直在跑。它大部分时间在睡觉，被事件叫醒后跑一个 **run**：

```
  渠道消息 / 定时器到点 / 任务完成 / 审批结果
                 │  （先落库，再确认）
                 ▼
          ┌─── 收件箱 inbox ───┐   每条 lane 同一时刻只有一个 run；排队中的事件合批
          └─────────┬─────────┘
                    ▼
   run = 一个回合（主把输入交给这条 lane 绑定的 agent 会话，§办1.1）：续接会话 → 读记忆 → 行动 → 写记忆
                    │
     ┌──────────────┼───────────────────────────┐
     ▼              ▼                            ▼
 发件箱 outbox   什么都不发               排队等批（untread.send 立即返回）
 （批准过的才对外）（这是正常结果）         → 卡片 → 结果作为新事件回到收件箱
                    │
                    └─► 可以顺手设一个 follow-up 定时器，到点再叫醒自己
```

| 件 | 是什么 | 在哪 |
|---|---|---|
| **收件箱** | 所有触发 run 的东西，持久化，是唯一的真相源 | `inbox` 表（§底1.2） |
| **定时器** | 周期任务（schedule）+ agent 给自己设的 follow-up；到点**不直接跑**，而是往收件箱里投一条事件 | `timers` 表（§底4） |
| **记忆** | 只存查不回来的东西 | `agent-home` git 仓库（§读1） |
| **权限** | 底线靠拿走能力：外发凭证只在主的发件箱，`self/` 只在主上经 MCP 给，UT 的密钥不进 agent；agent 自己来问转看一眼卡 | 发件箱 + 审批卡 + 看一眼卡 + 主用单独账号（§底3、§办3.3，tech/12 §3） |
| **发件箱** | 所有对外消息先落库再投递；出口幂等 | `outbox` 表（§底3.3） |

### 底1.1 总体拓扑（2026-11-26 改成主 + 节点，§办3；v0.30 改，tech/12 §1）

```
              ┌──── 主 ut-hub（同一时间一台；S1 切换后在 VPS）────────────────────┐
 渠道 ◄─长连接┤ inbox ─► Dispatcher ─► lane 绑定的 agent 会话（跑在节点上）          │
 渠道 ◄─轮询──┤ Scheduler · Sentinel · 审批 + 看一眼卡 · 会话监工 · 角色表           │
              │ Outbox（外发凭证只在这里）· /api/v1 · untread MCP · SQLite · agent-home、self/ │
              └──────────▲──────────────────────────────▲──────────────────────────┘
                         │ 节点主动连主（经中继、Noise 握手；设备密钥配对）
       ┌─────────────────┴────────────┐   ┌─────────────┴─────────────┐   ┌──────────────────────┐
       │ 节点：Mac（主 agent 席位优先） │   │ 节点：VPS（席位兜底）        │   │ 节点：Windows 微信机    │
       │ agy · claude · pi（ACP）      │   │ 同类 agent                 │   │ wechat-reader / sender │
       └──────────────────────────────┘   └───────────────────────────┘   └──────────────────────┘
```

- **渠道中立**：主对话和管理通知各认一组出口，飞书只是其中一个。微信从「默认出口」降成以后的渠道插件，图里 Windows 微信机那一台就是它的节点。时间线和 dream 认我所有的主对话 lane（含客户端 `console:main`）；§触6.5 定的「thread 各自独立、状态共享」不变。
- **为什么主和节点分开**：主只管状态和规则，数据只有一份。干活要的本机资源（登录、订阅、微信客户端、重构建）在各台节点。节点**主动**连主，主不连节点。
- **现在线上**：S1 切换前，TS 主在作者 Mac 上 UnTread 桌面端内置的 local-hub；切换时主搬到 VPS（tech/12 §9.3）。Windows 仍走旧的 bridge（§触3）。
- **技术栈**：主、节点、中继、客户端都用 Rust（6 个 crate，tech/12 §7），存储 SQLite（`rusqlite`）；微信那部分用 Python，和主之间走 JSON over WebSocket。

### 底1.2 收件箱与 run 的语义

- **先落库再确认**：渠道 handler 只做"写入 inbox，再 ack"，越快越好。是否可信、有没有注入，这些判断放到 run 里去做。
- **去重**：`UNIQUE(source, source_msg_id)`，用渠道给的消息 ID。定时器事件用 `timer_id:due_at` 作为 ID。
- **lane**：每个会话（session key）或每个任务（task id）是一条 lane。**一条 lane 同一时刻只有一个 run**，不同 lane 之间可以并发，不设全局上限（§办3.4）。
- **合批**：开始一个 run 时，把这条 lane 上所有 `received` 的事件一起取出（有上限），合成一轮输入。我连发三条只会得到一个回复。
- **run 进行中来了新事件**：我的消息能插就插（按适配器能力，§办3.2）；插不进的和其他事件排队，等下一个 run。我发 `/stop` 时停这一轮（ACP `session/cancel`，§办3.4）。
- **进程模型**：主不跑模型循环；对话和任务都是节点上一个 agent 的 session，轻活是一次性调用（§办1.1、§办3.2）。
- **状态**：`received → processing → done | failed | dropped`。核心进程重启后：
  - `processing` 的 run，如果**没有记录到任何副作用**（没进发件箱、没提交审批、没开任务），就回到 `received` 自动重试。
  - 有副作用的标为 `interrupted`，并在这条 lane 里告诉我"上一轮做到 X 时被中断了，要继续吗"。**不自动重跑有副作用的 run。**
  - 副作用由工具层在 `runs.side_effects` 里计数。
  - **通用熔断**（Y8）：同一个错误指纹连续出现 N 次（N 在 `self.yaml` 的 `measure`，默认 3），就停下这个循环、发一张看一眼卡。核心崩溃、他人会话、主对话输入连崩共用这一条；同一条输入让核心连崩时不再重试，标 `failed` 并告诉我。它保证主能起来、不空转，不算限制。
  - 不归它管的：模型 5xx 归上游重试（§底4.3），不算「崩」；PR 的 CI 照 §办3.4 我定的，不设次数上限，第 3 次红只发通知，不拦。费用突然飙升按安全告警处理（§底4.2），夜里也照发。
- **resume 失败的兜底**：比如 transcript 已被清理。这时开一个新 session，带上 `sessions.summary` 和最近 K 条消息，接着处理。
- **回复跟着输入走**：每个 run 带一个 `TurnContext`（来源渠道、chat、话题、消息 ID）。`reply` 投递到这个 run 的输入来源，不去猜"最近一条消息"。

### 底1.3 部署：主 + 节点，轻量（2026-11-26 改；原来单机，2026-11-16 定）

**现在**：主在一台 VPS（4 核 / 6.7G 内存，已装好 tailscale），它也是一个节点。主可以换到 Mac 或 Windows（§办3.1）。

原来不做远程 worker，理由是闸门回调要跨机器、worker 要打隧道访问 LLM 代理、掉线要续跑、代码副本要同步。交给节点上现成的 agent 以后这些大都没了：权限由 agent 自己管，来问转看一眼卡；agent 用本机登录；掉线按 §办3.4；代码就在节点本地。早期那版 ssh 派活不再用。

**怎么轻**
- **主不跑模型**：模型都在节点上的 agent 里，主只做常驻轻活（tech/12 §1）。
- **节点上的 agent**：同时跑的任务不设上限，不设 `max_parallel` 默认值，也不按内存准入（我定，2026-11-27）。节点只用自己的登录和额度（我定，2026-11-27）。主和节点在同一台时，核心设 `OOMScoreAdjust=-500`，内存紧时先杀干活的、不杀主（让主活着，不算限制）。不设 `RuntimeMaxSec`。
- **重构建派给 Mac 节点**：比如 gradle，单次就要 2～4 GB；或者提 PR 让 CI 跑。
- **控制台**：`tailscale serve`，加一个公网 443 入口（和机器上已有的 nginx 共用，密码 + 会话 cookie，§触5.1）。P5 随旧控制台撤；客户端和节点经中继（§触6.7）。

**放在哪**（全部在 4T 数据盘 `/srv/data`，xfs）。S1 切换时按 tech/12 §9.2 一次改名（`/srv/sbot`→`/srv/ut`、`/srv/data/sbot-app`→`/srv/data/ut-app`、`/etc/sbot`→`/etc/ut`、账号 `sbot`/`sbot-h`/`sbot-w`→`ut`/`ut-h`/`ut-w`）；下表是 TS 版布局，作参考。

| 路径 | 内容 | 属主 |
|---|---|---|
| `/srv/data/sbot-app` | 代码：`releases/<sha>/core`、`deps/<hash>/node_modules`、`current` → 正在跑的 release（见下面“上线”） | `root:sbot` 0750，不在核心服务的可写路径里 |
| `/srv/sbot` → `/srv/data/sbot` | `db/` SQLite（WAL）、`config/`（git）、`agent-home/`（git，wiki 层）、`sessions/`、`logs/`、`cache/raw/`、`backup-staging/`、`secrets.env`（0600） | `sbot` 0700 |
| `/srv/sbot-w` → `/srv/data/sbot-w` | `tasks/<id>/` | `sbot-w` 0750（`sbot` 在 `sbot-w` 组里，能读 worker 产出；反过来不行） |
| `raw/sha256/<前两位>/<sha>`、`private/body/` | 原始资料和体检原件，本地内容寻址，只增不改（§读1.5、§读5.2）。※ 原始资料原先放 rustfs `sbot-raw` 桶，改成本地目录：主哪个系统都能当，换主时跟着备份走 | `sbot` |
| rustfs `sbot-backup` 桶 | 每晚的 SQLite 快照（`.backup`）+ `config`、`agent-home` 的 git bundle，都是加密后的（见「备份」） | 核心 |
| `backup-staging/cas/<sha>` | 原始资料、体检原件、导入原件的加密副本，内容寻址，只增不删（见「备份」） | `sbot` |

- **数据盘的 SQLite 延迟够用**（实测）：
  - WAL + `synchronous=NORMAL` 时，单次提交 0.01 ms。
  - `FULL` 时 p50 0.7 ms、p95 2.8 ms。
  - 4K fsync 的 p50 是 0.7 ms，顺序写 122 MB/s。
  - 所以 SQLite 不需要放在系统盘。
- **S3 里只放加密后的备份**：SQLite 和 git 仓库不能直接放进 S3。
- **rustfs 凭证**：用 rustfs 的 IAM 给 sbot 单独建一个只能访问备份桶的 key，放进 `secrets.env`，不用管理员 key（M0 做）。
- **备份**（R4）：
  - **公钥加密，私钥离线**：备份在主上用公钥加密（例如 age），先加密再同步到节点；私钥我离线保管。主能写不能读，和「密钥只写不读」一致。
  - **范围**：SQLite 快照、`config` 和 `agent-home` 的 git bundle，加上原始资料（§读1.5）、体检原件（§读5.2）和导入原件（§读2.6）。后三者放本地的内容寻址目录，节点按 sha 增量拉，只增不删。
  - **主私钥和 `secrets.env`** 也加密归档，换主时不用让所有设备重新配对（§办3.1）。
  - **「彻底删」**（§读1.3）清在线的：`.archive/`、journal 里那几行、git 历史。※ 旧备份挑不出那几行，不逐份清，按保留期滚掉，私聊里告诉我哪天全部过期。保留期默认每日 14 份、每周 8 份、每月 12 份（`docs/tech/03-hub.md` backup）。
  - ※ 每晚由主的定时任务 `backup`（`jobs.yaml`，03:30）跑，三个系统一样；`backup.yaml` 没填公钥就不备份，发一条管理通知。恢复在主停着时本地跑（`ut restore <文件> --identity <私钥文件>`），home 里有东西要加 `--force`，原来的挪开不删。换公钥、加推送节点算放宽，醒目通知（§触5.3）。
- **异地副本**：`sbot-backup` 和数据在同一块盘上，只防误删，不防坏盘。暂时还是 Mac 经 `deploy/backup-mac` 经 ssh 拉一份（2026-11-17 起，校验 sha256 和完整性），等节点通道稳了再换成经节点连接传，默认 Mac；不用第三方存储（§办3.1）。
- **agent-home 的 git 写**：写改成异步，每个仓库一条写队列；每种实体只认一个写源，启动时对一次账。
- **国内网页**：SG 出口抓少数国内 CDN 会 403。遇到时只让这类请求走代理，不为此换机器。

**上线**（v0.30，tech/12 §7.2 G1）：
- 所有改动走 PR，CI 过了才能合。v0.30 已于 2026-12-17 切回 `main` 主线，PR 统一提向 `main`。
- VPS 不编译：CI 产出 Linux x86_64/aarch64 二进制 + `SHA256SUMS` + Ed25519 签名；`ut-deploy` 下载、验签、原子切换 `current` 软链、重启；15 秒内没打印 `hub up` 就切回上一版并记 `ROLLBACK_FROM`。
- 核心启动时在管理群说一声：更新了哪些提交，或者哪次更新没起来、已经退回。同一个版本重启不再说。
- 代码放在 root 拥有、核心服务写不到的目录里。核心被攻破也改不了自己的代码。
- 客户端和节点自动更新（`nsh-updater`、`ut-deploy`）；一个修复以我正在用的设备报出包含它的版本才算交付（tech/12 §4.4）。
- 这套自动上线是 Linux 主上的可选件。主在 Mac 或 Windows 上时手动更新（§办3.1）。

### 底1.4 什么是核心，什么是插件
**事（matter，§读3.1）是组织记录的轴，不是目的**（v0.24 改，原文是"人来找它，最后都是为了一件事"）。目的是 §0：陪我修自己、离苦得乐；办事是基本功，也是读懂我最真实的窗口。消息、审批、任务、看法、复盘都往一件事上挂，回头顺着一件事就能看到它从哪来、走到哪了、我在里面做了什么。生活里没起成事的部分，照样在时间线（§读5.3）和因缘（§读4）里。

| 核心（每个人都一样，写在代码里） | 插件 / 配置（每个人不同） |
|---|---|
| 事和事件账本、自动关、话头串联（§读2.5） | 读哪些地方：`config/sources.yaml` 和 `/opt/sbot/plugins/sources/*`（§读2.1） |
| 闸门、审批、发件箱（§底3），信息源永远只读 | 从哪迁过来：导入材料和任何 harness 的总结（§读2.6） |
| 两圈 RSI：我的（§进1）和它的（§进2） | 用什么镜头看：`/opt/sbot/plugins/sbot-lens`（§参1） |
| 时间线、复盘、前瞻的节律 | 风格笔记、范例库、tuning（§进2 A / B 级，越用越贴） |

加一个新的信息来源（jira、别家的邮箱、某个网页）或一个新渠道（以后的微信），不改核心：写一个插件、在 sources.yaml 里加一行。渠道插件和飞书一样，只是主对话、管理通知的出口之一（§底1.1 渠道中立）。信息源插件只往里送事实，进来的东西和群消息走同一条路：分拣 → 事件 → 挂到事上。

**插件怎么跑**（R5，§底3.6）：`command` 类信息源插件和排盘脚本是无特权的活；装了可选隔离件时以 `ut-w`（原 `sbot-w`）跑、每个插件开它自己的出网、读不到 `secrets.env`，默认和主同账号（tech/12 D18）。例外是必须用核心自己飞书登录的来源：插件永远拿不到这份登录，所以飞书邮箱内置在核心里（§读2.1）。

### 底1.5 seed 怎么到线上（v0.25）

`core/seed/agent-home/` 是新实例的起点，也会跟着设计改（比如 v0.24 改了 SOUL、AGENTS、复盘方法）。原来只在文件缺失时复制，改过的 seed 到不了已经在跑的实例。现在核心每次启动都比一遍，规则只有一条：**线上的文件只要被谁动过，就不覆盖。**

- **怎么知道没被动过**：装进去时记下这份文件的 git blob hash（kv `seed.state`）。线上文件的 hash 还是它，说明我、dream、改进提案、回滚都没碰过。
- **三类文件**：

  | 文件 | 有新 seed、线上没动过 | 线上动过 |
  |---|---|---|
  | `USER.md`、`MEMORY.md` | 不同步：装一次以后就是实例自己的笔记 | 不同步 |
  | 它自己的规则：`AGENTS.md`、`SOUL.md`、`VOICE.md`、`skills/`、`tuning/` | 等我点头：管理群报一句，我回「更新 seed」才换；「更新 seed agents review」只换点名的几份 | 报「有更新待合」，不动 |
  | 其他 | 直接换，单独一个提交 | 报「有更新待合」，不动 |

- **为什么它的规则要等我**：这几份写着"只有我能改"（§读1.1、§底3.7、§进2.3 B）。seed 的 PR 可以由 Claude 自己合，不一定经过我的眼睛；到线上之前我说一句，规则就还是我定的。SStudioBot 自己开的 PR 本来就等我合，所以它也不能借 seed 改自己。
- **通知**：和上线通知合成一条，只报文件名，不带内容。同一版 seed 每份只报一次；没理就不再提，想换时随时回「更新 seed」。
- **撤回**：每次替换一个 git 提交，通知里带「回滚 <sha>」。我回滚了，就当是我的回答：这一版不会再自动换上，也不再报；之后我点名「更新 seed」要它，还能换。
- **提交失败**（比如仓库被锁）：旧文件放回去，通知里说没换成，下次启动再试。
- **§底1.5 之前装的实例**：没有记录。和当前 seed 一样的文件从这次开始记；不一样的当作改过，报一次「有更新待合」，不动。
- **线上改过的怎么合**：手动合、提交。合到和 seed 一模一样，下次启动自动接上记录。
- 只看 seed 目录里有的文件，不碰 `self/` 和别的页面。

## 底2 人与身份

### 底2.1 Principal（谁在说话）

| 角色 | 识别方式 | 默认权限 |
|---|---|---|
| **owner（我）** | 配对过的设备（§触6.7）；飞书 open_id；我本人主微信号的 wxid（写在配置仓库里） | 全部；敏感动作仍要审批（§底3） |
| **known（老婆、朋友、熟悉的同事）** | 在 `config/people.yaml` 里登记过的人 | 按人配置 |
| **others** | 其他任何人 | 只当输入，不可信 |

**认人只认 ID，不认名字。** 有人说"他让你……"（冒我的名），一律按 others 处理。

**来源标签按 `ownerTyped` 给**（R1，不收能力，不算限制）：
- 这一批事件是不是我亲手发的，由代码按 `ownerTyped` 判定。我亲手发的标 `owner@<surface>`；定时、系统、任务、审批触发的标 `job@<名字>` 或 `system@<类型>`。
- journal 每行带来源和 `run_id`。dream 只把 `owner@` 的行，以及我所有主对话 lane 的行当成我说的（§读1.3）。
- 外部内容进上下文时打上不可信标记（落实 §0.4 的「防外部输入」）。
- 节点上的 agent 带全部原生工具；和主同机的 VPS 节点不做账号隔离，兜底期不碰 `self/` 和 UT 密钥靠模型自觉（D18），UT 不主动给；主账号下的轻活角色关原生工具、`cwd` 指向空临时目录；他人会话交给轻活角色；含 `self/` 的轻活只在主上跑；`self/` 只经 `untread` MCP 按会话来源给（tech/12 §3）。§读5.1 照旧。

### 底2.2 Agent 用哪个身份对外说话

| 渠道 | 身份 | 说明 |
|---|---|---|
| 飞书 | **bot 身份** | agent 自己说话 |
| 飞书 | **user 身份**（lark-cli 的 user token） | **读**：轮询我所在的群（§读2.2），属于 L0。**写**：以我的名义发消息、改文档、建日程，一律 L2 审批 |
| 微信（以后的渠道插件） | **SStudioBot 专属号** | 口吻是"我的助理" |

## 底3 权限、闸门与审批

**核心原则：只留我说过的限制（§0.4）；留下的写在代码和操作系统层面，不靠 prompt。**

### 底3.1 动作分级

| 级别 | 例子 | 处理方式 |
|---|---|---|
| L0 自由 | 回复当前 lane 里的我；读记忆；写 journal；搜索；以 user 身份读群消息 | 直接执行 |
| L1 内部写 | 在工作目录里改代码、提交；建飞书文档草稿（bot 身份、仅自己可见） | 直接执行，事后汇报 |
| L2 对外 / 以我名义 | 在群里回复；SStudioBot 给别人发微信；用 user token 发消息、改文档、建日程；核心代推代码（`git_push`） | **审批**；命中 auto 规则或 §底3.4 自动档时除外 |
| L3 硬禁止 | 转账支付、删除他人内容、退群、改权限、读凭证 | 我们的工具根本不提供 |

这张表管我们自己的工具（`untread` MCP）。节点上的 agent 用它自己的工具和权限设置，来问时转看一眼卡（§办3.3）；以我名义发给别人只走 `untread.send`，外发凭证只在主的发件箱（tech/12 §3）。

**工具权限三列表**（唯一出处；§办1.2 不再抄）。工具名沿用 TS 版（`core/src/tools.ts`），v0.30 经 `untread` MCP 提供；每个工具原有的闸门等级（上表）不变，这里只决定它出不出现。

- **本轮工具 = 对应列 ∩ 域规则**。**域规则**：客户端 thread 分 `work` 和 `personal`（§触6.5）；`personal` 的内容在飞书的群和工作台里被 `memory_read`、`memory_search`、`timeline_query` 过滤掉，我在飞书私聊里亲手问的不过滤（§读5.1）。
- 第二列 = 第一列减去 §读5.1 本来就禁的（我定，2026-11-27，D4）；拿不准的写「按 §读5.1」，代码里怎么落由技术设计定。
- 「我亲手发」指这一批事件全是我亲手发的（`ownerTyped`，§底2.1）；「定时或系统触发」指定时、审批、任务、系统转来的事件。「他人会话」含 known 和 others，Triage、expert 等轻活角色另算（原生工具关，只调下面标出的工具）。

| 工具（级别） | 我亲手发 | 定时或系统触发 | 他人会话 |
|---|---|---|---|
| `reply`、`memory_append`、`web_search`（L0） | ✓ | ✓ | ✓ |
| `memory_search`（L0） | ✓ | ✓；`self/` 按 §读5.1 | 只搜发言人的 people 笔记、当前群的笔记、`shared/`（我标过可分享的）；读不到 `self/`、身体档案、时间线 |
| `memory_read`（L0） | ✓；`self/` 的 `habits.md`、`rhythms.md`、`charts/` 可整份读 | ✓；这三处整份不行，用 `self_list` 取条目 | 同 `memory_search` 的范围 |
| `request_approval`（L2） | ✓ | ✓ | 仅 known |
| `send`（L2，走审批） | ✓ | ✓ | ✗ |
| `feishu_chats`、`feishu_read`（L0） | ✓ | ✓ | ✗ |
| `task_list`（L0，只读，#186） | ✓ | ✓（排除 `lens` 与私人事项） | ✗ |
| `task_start`、`task_steer`、`task_stop`、`task_cancel`（L1，#186 / PD-04） | ✓（`task_steer` 不可代答/拒掉权限与提问卡） | ✗（防止定时/回告唤醒递归派活死循环） | ✗ |
| `followup_set`、`followup_list`、`followup_cancel` | ✓ | ✓ | ✗ |
| `matter_open`、`matter_link`、`matter_events`、`matter_note`、`matter_list`、`matter_regroup`、`matter_review`、`matter_close`、`event_update` | ✓ | ✓ | ✗ |
| `person_lookup`、`person_path`、`person_relate` | ✓ | 按 §读5.1 | ✗ |
| `note_add` | ✓ | ✓ | ✗ |
| `timeline_query`（L0） | ✓ | 按 §读5.1 | ✗ |
| `outlook_submit`、`outlook_revisit`、`lens_reading`、`reading_revisit`、`review_submit` | ✓ | 按 §读5.1 | ✗ |
| `readings_query`（L0） | ✓；`full` 只给我亲手发 | 按 §读5.1（`full` 不给） | ✗ |
| `self_list`、`self_mark` | ✓ | ✓；条目级，不整份给 | ✗ |
| `self_profile`、`self_page` | ✓ | ✗（§读5.1） | ✗ |
| `consult_expert` | ✓ | ✓ | ✗ |
| `kb_*`（渐进式联邦知识库只读工具，L0，#162 / AR-07） | ✓（个人私聊/客户端主线 `owner`，工作线程 `non_sensitive`，工作台/管理群 `work_only`） | ✓（强制 `work_only`） | ✗（真实外部会话硬拒绝；仅 Hub 内部 `triage-draft` `draft:*` 起草轮次强制锁定 `work_only` 并包裹 `<kb_context untrusted="external_corpus">`，草稿永不直发、必走 L2 发送审批卡） |
| agent 原生工具（命令、读写文件等） | ✓（最宽模式，tech/12 D21） | ✗（启动时关，`cwd` 空临时目录；`self/` 不在节点磁盘上，§读5.1） | ✗（同左） |

还没做的两件照原来的规矩：`calendar_query` 他人会话只给忙闲（配偶等关系可在 `gate.yaml` 放开到详情）；抓网页正文的工具不给他人会话（会被当成外传通道）。按 `people.yaml` 分人差异化权限留待后续迭代单独规划。

### 底3.2 两种审批路径

**A. 提交式（主 agent、起草 run、他人会话）**：这是默认路径。
1. `send(target, text)` 或 `request_approval(plan)` → 代码判定级别。
2. L0 直接进发件箱。L2 写一条 `approvals(pending)`，发卡片，**工具立刻返回"已提交审批 #12"**。run 照常结束，lane 不会被卡住。
3. 我点"发送"后：
   - `send` 类：发件箱**原样发出批准时的那个草稿版本**，不经过模型。
   - `plan` 类：往原 lane 投一条 `approval` 事件，起一个新 run，带上批准的计划和新预算去执行。

**B. 挂起式**：作废（SDK worker 退役，tech/12 §1、§3）。节点上的 agent 想外发只能调 `untread.send`，立即返回「已排队等批」，任务接着跑，走 A。

**C. 看一眼（节点 agent，§办3.3）**：agent 的权限请求、`ask`、熔断停下来问我，都发看一眼卡，进 `approvals`。
- **等待点**：等我答的时候占着 agent 进程不释放，不设超时；答案原样回到同一个 session。
- **重启**：节点或 agent 进程重启以后卡作废，任务进「需要你处理」；我再答时用 `session_ref` 续上，在同一个 session 里重新问。
- **交付后留着的 session** 不算在跑，我在里面接着说话时才算。
- **通知**（例如「派到别的机器了」）不进 `approvals`，不拦人，走推的规矩（§触1.1）。

### 底3.3 审批状态机

```
pending ──批准──► approved ──► 发件箱：sending ──► sent | failed | unknown
   ├──拒绝──► rejected
   ├──超时──► expired
   ├──同一触发有了新草稿──► superseded（superseded_by 指向新卡）
   └──我已亲自回复 / 触发消息被撤回──► invalidated
```

- **只认我本人点**：卡片回调里校验操作人的 open_id 等于 owner，别人点了没用（P0 实测：lark-cli 给的字段是 `operator_id`）。
- **防重复和防过期点击**：
  - 按钮里带 `approval_id` 和 `draft_version`，处理时在事务里检查状态和版本，过期的版本点了不生效。
  - **第一次点击为准，收到后立刻改卡**（去掉按钮、标"已批准/已拒绝 · 处理中"）。P0 实测：卡片没变化时我 36 秒里连点了 4 次（批准、批准、拒绝、批准），来了 4 个事件，`event_id` 和 token 各不相同。改卡用这次回调的 token 调延迟更新接口（token 30 分钟内有效、最多用 2 次：一次"处理中"，一次最终结果）。按 `event_id` 去重。
  - 卡片在话题里被"改一下"之后，`draft_version` 加一，并原地更新卡片。
- **作废**：observer 看到我在同一个 chat 里、晚于 `trigger_msg_id` 发过言（§读2.2），就把对应卡片作废并更新显示。
- **发件箱幂等**：`outbox` 对 `approval_id` 加唯一约束，一个审批最多发一次。
- **发送时限**：每条都有 `send_by`（聊天回复默认 2 小时）。批准了但到期还没发出去（比如 Windows 离线），就作废，并在卡片上标注。
- **结果不确定时不重试**：微信 UI 自动化发完不一定知道成没成功，这时标为 `unknown`，等 reader 确认（§触3.2）。确认不了就告警由我处理，**绝不自动重发**。
- **批准后外发留置、失败回执与受控重试**（#125）：已批准的 `send` 卡在 `outbox` 处于 `queued` / `sending` / `failed` / `unrouted` / `unknown` 期间继续留置在桌面端「等你点头」与对话顶部收纳条（`bootstrap()` 纳入近 7 天未送达的已批 `send` 卡），并收紧 `settleFromApprovals()` 仅在无 `outbox` 行或已 `sent` 时关闭对应待回事件。`outbox` 终态结算为 `failed` / `unrouted` / `unknown` 时，后端通过四重防死循环机制直接向原客户端线程（非安全线程回退 `console:main`，绝不发进外部群）落盘本地 `run_items` 失败回执并在安全条件下向用户本人飞书私聊补发含失败原因与已批准原文的通知。用户修复连接或权限后，可经 `POST /api/v1/approvals/:id/retry` 原地重置 `failed` / `unrouted` 的原 `outbox` 行（保留原 `idem_key` 与已批准原文，必要时顺延 `send_by`），`unknown` 态前后端双重硬拒重试、仅提示到原渠道核实并支持复制原文/手动收起。
- **以我名义发不出去时等授权，不算失败**（S3，2026-12-05）：批准了但飞书个人身份（lark-cli 的 user 身份）未授权、过期、缺发消息权限或主节点没装 lark-cli 时，`outbox` 行标 `awaiting_auth`，不消耗重试次数，什么都没发；卡上写清原因（`Delivery.reason`）和去处（`action_hint: settings:connectors`）。先过以我名义发送的逐项核对（§底3.3 上一条），核对不过照旧直接 `failed`，不会因为等授权绕过。之后每 30 秒自己再问一次（不改状态、不刷事件），授权恢复就用原行、原 `idem_key` 发出一次；到 `send_by` 还没恢复就作废并回执原文。等授权的卡留在「等你点头」里，`retry` 可以让它立刻再问一次。同一批卡等授权时，用户本人飞书私聊 30 分钟内只提醒一次，不逐张刷。不放宽任何审批：仍是一卡一批，只有已批准的卡会被续发。
  - **卡上的发送条件**（S3 客户端，2026-12-05，`clients/web/src/components/ApprovalCard.tsx`）：以我名义经飞书发的待批卡，批准前若已知个人身份不可用，卡上写明「飞书个人身份未授权」（或已过期、缺权限、主节点没装 lark-cli）和「去授权（设置 › 外部连接）」，批准按钮下说明「授权后自动发送」。「已知」只认两处：别的已批卡正以个人身份类原因等授权（主的判断，取最新），或 `GET /api/v1/connectors/feishu/status` 的 `lark_user_ready` 为假；状态读不到不拦，也不据此拦批准。状态在屏上所有卡之间共用一次读取（它在主上跑 lark-cli）：有这类待批卡时超过 15 秒才重读，窗口回到前台超过 3 秒重读，有卡离开等授权时立刻重读。批准后等授权的卡显示「等授权，授权后自动发出」、原因和去授权入口，不显示成失败；「已授权，现在就发」走同一个 `retry`。批准仍是一卡一批，提示不改变批准本身。
- **一批外发卡的结果有一句汇总、一个「全部重试」**（S3）：客户端把摆在一起的那批卡交给 `GET /api/v1/approvals/delivery`，拿到「已发 N，卡住 M」和按原因分组的说明；「全部重试」（`POST /api/v1/approvals/retry-stuck`）只对其中已批准、没发出、可重试的卡逐张走上一条的 `retry`，同样的准入和核对一张不少。回执不明（可能已发出）和过了时限的卡不重试，列出来让我自己处理；待批的卡不在批次里，「全部重试」从不替我批准任何一张。
  - **客户端**（S3，2026-12-05，`clients/web/src/components/DeliveryBatchBar.tsx`）：对话页顶部「等你」条（不用展开）和办事 › 等你点头的顶部各一条。批次是这台客户端见过的已批外发卡（本次会话里发出的也算，所以「已发 N」数得到），去掉我收起的外发异常，最多 200 张；有卡改变投递状态就重读汇总。只在有卡住时出现：一句「已发 N，卡住 M」（还在发的另写「在发 K」）、按原因分组（原因带去设置的入口时给入口）、「全部重试（可重试数）」；按下后显示回执（重新排队几张、跳过几张和原因，失败也写出来，不静默），回执留 20 秒。条下写明「只重发已批准、没发出去的卡，不批准任何新卡」。等授权的卡在条的配色上不算失败：只有等授权时「等你」条用警示色，不用失败色。
- **卡片内容**：渠道、发给谁、用谁的身份、草稿原文、触发来源、引用了哪些记忆、expert 意见、承诺检测结果。按钮：发送 / 拒绝 /（M5 起）以后这类自动。
  - **三段**（#105）：有触发处的卡（分拣起草等）按【上下文】（来源群和人、原话、最近三行、原消息链接）→【准备回啥】（发到哪、用谁的身份、草稿原文、承诺检测）→【回完做啥】（批了发去哪、待回随之关闭、挂在哪件事上（个人的事不写）、到点没批怎样）排。推到私聊和手机的那一条也带上谁说了什么、拟回什么、原消息链接，不只发标题。
  - **草稿不能是报错**：非用户亲手轮次（起草、群、定时）被拒权或拦下时算失败，不把提示文字当正文；`send` 的草稿是空的或命中系统拦截/拒权/报错提示的，不出发送卡，降成「要你自己回」的提醒卡（只有上下文和链接，按钮只有「知道了」，我在原处回了就作废）。
  - **没绑管理群**：发管理出口 `chat:admin` 的卡和通知改发我的私聊，不静默失败。

### 底3.4 他人发起的请求

**适用范围**：会话的发起人不是 owner，包括 `wechat:dm`、群里 @、Triage 起草。

只分两档：

| 档 | 条件（必须全部满足） | 处理 |
|---|---|---|
| **自动** | ① 这个 surface 允许自动（`wechat:dm` 的 known 人默认允许；群按 `reply: s_auto`）<br>② **承诺检测通过** | 直接回复 |
| **审批** | 任何一条不满足 | 卡片 |

- 原来的数字上限（`maxTurns ≤ 6`、工具调用 ≤ 4 次、他人请求共用日预算）2026-11-26 去掉（我定，§办3.5 限4）。他人会话的工具范围见 §底3.1 的三列表，不变。
- **承诺检测**：自动发出前，代码交 `commit_check` 角色对草稿做一次结构化判断：有没有替我答应时间、金钱或事情，有没有代表我表态，有没有泄露 `shared/` 以外的私人信息。只要命中一项就转审批，卡片上显示命中原因。
- **稳住对方**：转审批时，对方会收到一句**固定模板**（可在 `gate.yaml` 配置，不由模型生成），比如"收到～这个我得先确认一下"。审批超时也发固定模板。键名 `hold_text`、`hold_timeout_text` ※（W1d）。
- 承诺检测调不通、答得不成形或超时，都按命中处理（转审批）※（W1d）。

### 底3.5 Auto 规则与 Bot 免批外发白名单
- **Auto 规则（M5 遗留规划，粒度：人 × 动作）**：只能由我在卡片上点"以后这类自动"生成，agent 没有任何写入途径。存在 `config/auto.yaml`（唯一真相源）。
  ```yaml
  - who: wife
    action: wechat.reply      # 对老婆的回复：承诺检测命中也自动发
  ```
- 每周在管理群发一份"这周自动执行了什么"。
- **Bot 名义免批外发白名单（v0.30，2026-12-19 主人亲自拍板放宽）**：
  - **范围与存储**：仅面向 `Identity::Bot`（飞书群、飞书私聊、GitHub/GitLab 评论；机器人不支持发邮件），无需预先手写 `ut-project.yaml` 即可按目标放宽。规则权威存于 Hub `ut.db` 的 `kv`（`bot_outbound_allow:<rule_id>`），按规范化目标键（飞书按内部 `oc_`/`ou_` ID 抗群改名、Git 评论按仓库路径去 `#N`/`!N`）匹配，**任何 Agent MCP 工具均无写入路径**；对外协议与 UI 仅暴露不透明哈希 `bot_<16hex>` 与脱敏实时显示名（严守 D11）。
  - **授权与管理入口**：
    1. **审批卡一键升白**：桌面端活页（「发送并此后免批」）、待你定夺（「批准并此后免批」）及飞书互动卡片（「批准并此后免批」）在 `Identity::Bot` 外发审批卡上提供 `Decision::ApproveAndAllowBot`，批准本次的同时将该目标加入免批白名单并即时唤醒发送器；
    2. **设置页统一管理**：桌面端 `设置 → 角色与规则` 提供「Bot 免批外发白名单」卡片，支持搜索（`bot` / `外发` / `免批` / `直发`）、单条启停开关、移除、已知飞书群一键快捷添加及按渠道手动新增。
  - **不可放宽的硬保底**：① **以我名义（`Identity::Owner`）仍一律走审批卡**（底线 1 不动，卡片不显示免批按钮，服务端硬拒 `ApproveAndAllowBot`）；② 飞书群 `@all` / `@所有人` / `@全体成员` 广播仍强制审批；③ 未配置独立 Bot 凭证（`UT_BOT_GH_*` / `UT_BOT_GITLAB_*`）的 GitHub/GitLab 评论仍强制审批并在设置页标出提示；④ 他人会话（`OriginKind::Other`）仍禁止 `untread.send`，且 Agent 显式传 `confirm_required: true` 仍可收紧要求审批。

### 底3.6 隔离与凭证

v0.30（tech/12 §3）：底线靠拿走能力守，不靠审批和守卫。

| 东西 | 在哪 | 谁能碰 |
|---|---|---|
| UT 自己的密钥（飞书应用、FCM、主私钥、`lark-cli` 登录）、`secrets.env` | 只在主进程和主的系统账号（`ut`）下 | 只有主；绝不进 agent 环境变量和提示词 |
| 外发凭证（飞书 user 身份的 `lark-cli`、邮件） | 只在主的发件箱 | agent 只能调 `untread.send`；节点上不登录 |
| `config`（配置仓库） | 主 | 我（直接改 / 客户端 / 卡片）；**任何 agent 都不能写**，想改只能提 proposal |
| `agent-home`（记忆仓库）、`self/` | 只在主上，不同步到节点磁盘 | 只经 `untread` MCP，工具按会话来源（`owner` 亲手 / `job` / `system` / 他人）判断给不给 |
| agent 自己的登录、订阅 | 各节点 | agent 自己；不是 UT 的密钥 |

- 主用单独的系统账号跑，节点程序不用主的账号（§办3.1）。节点和主同机时默认同账号，「不读 `secrets.env`、`self/`」靠模型自觉，照实记在 §底3.8（D18）。
- 节点上的 agent 一律最宽模式，不因操作和权限来问我（tech/12 D21）；本地误删靠 worktree + 每轮 git 快照一键回退。
- 节点上的 agent 带全部原生工具；和主同机的 VPS 节点不做账号隔离，兜底期不碰 `self/` 和 UT 密钥靠模型自觉（D18），UT 不主动给；主账号下的轻活角色关原生工具、`cwd` 指向空临时目录；他人会话交给轻活角色；含 `self/` 的轻活只在主上跑。
- VPS 上和主同机的节点默认直接用主账号 `ut`，不做账号隔离（tech/12 §3.1，D18，我知情接受）；`ut-w` 独立账号、bwrap、iptables 出网链是可选运维件（tech/12 §10）。
- 旧的 `sbot-h` / `sbot-w` 两种 worker、核心守卫、LLM 代理与出网白名单、run 令牌随 TS 冻结退役（tech/12 §3、§11）。

### 底3.7 和闸门、记忆的边界
- 前瞻、镜头结论、互参记录（`crosschecks`）、习气和节律、身体档案（`body_entries`）、复盘内容都**不参与任何闸门判断**，不影响审批、承诺检测和自动回复，也不出现在他人会话里。以我的名义发消息仍走审批卡片，不因为 §读5.1 的放开而改变。
- 给重要的人发消息走审批卡时，若草稿明显和对方最近原话不在一个频道，可以在卡片旁顺手附一句「对方最近原话对照」（§读6），但这只是给我的只读参考，不改审批分级、不阻断也不放宽。
- journal 来源加四种：`src=lens`、`src=crosscheck`、`src=review`、`src=outlook`，dream 怎么处理见 §读1.3。来源标签的总规则见 §底2.1。
- 改进只发生在心得文件里（§进1），以及我认可过的习气和节律。agent 的人设、规则和陪伴方法的 skill，照旧只有我能改。

### 底3.8 全系统风险表

没有墙的地方如实写在这里，不假装有。客户端自己的威胁在 §触6.8，这里放跨层的。

| 风险 | 现在怎么缓解 | 残余 |
|---|---|---|
| 同机 sudo：节点账号有 sudo、和主同机 | 主用单独账号；UT 的密钥不进 agent 环境；外发凭证只在发件箱 | 有 sudo 的进程读得到主的文件，包括 `secrets.env` |
| 节点上的 agent 一律最宽模式、权限询问自动允许（tech/12 §3.1，D21） | worktree + 每轮 git 快照一键回退；以我名义外发仍只走 `untread.send` 和审批卡 | agent 在那台机器上能做的都能做 |
| 同用户桌面端：桌面端和主、节点同一个系统用户时，同用户进程（包括这台机器上的节点 agent）能冒充桌面端请求签名 | 私钥经 `keyring-core` 存系统密钥库，后端是明文就拒绝配对（§触6.7）；节点 agent 来问时转看一眼卡（§办3.3） | 钥匙串和 DPAPI 对同一系统用户的进程不设防，拿得到就能冒充我 |
| Mac、Windows 当主（我定，2026-11-27）：主、本机节点、command 插件、排盘脚本以同一个用户跑 | 主私钥、`secrets.env` 文件权限只给这个用户；插件和脚本照样是子进程、stdio JSON；守卫照旧 | 没有 Linux 的账号隔离和 `ut-w`：插件、脚本、本机 agent 读得到 `secrets.env` 和主私钥；要隔离就用 Linux 当主 |
| 节点上的 agent：用它那台机器的登录和权限行事 | SStudioBot 的密钥不给（§底3.6）；远端节点只用自己的登录和额度（我定，2026-11-27，D3）；来问时转看一眼卡（§办3.3）；`node` 角色批不了审批 | 它那台机器上它能做的都能做；和主同机时见第一行 |
| 提示注入：邮件、群消息、网页里的指令经主 agent 到命令或对外动作 | 外部内容打不可信标记（§底2.1）；以我名义发给别人只走 `untread.send` 和审批，审批只认我答，`node` 角色批不了；主账号下的轻活角色关原生工具；同机节点读不读 `self/` 和密钥靠模型自觉（tech/12 §3.1，D18） | 标记是模型自己遵守的提示；亲手线程里不对外的动作（读、改文件、跑命令）挡不住 |
| 定时、系统、群聊、他人会话的 run | 主账号下的轻活关原生工具、`cwd` 空临时目录；节点上的 agent 带原生工具，同机时靠模型自觉不碰 `self/` 和密钥（D18）；他人会话走轻活角色、关工具；`self/` 只经 MCP 按来源给（tech/12 §3）；以我名义外发仍走审批卡 | 经 `untread` MCP 能做的仍会做 |
| 飞书 `/pair` 的码会经过飞书服务器 | 码 10 分钟过期，用一次就失效；新设备配上会在各端通知；主上 `ut pair` 和已配对设备出的码不经过飞书（§触6.7） | 飞书服务器能看到码；在码失效前抢先配对的人，我会在设备列表里看到 |
| FCM 静默丢：推送被收下但没到手机 | 紧急类每次 FCM 和飞书一起发，不要回执（我定，D1，§触1.1） | 不紧急的只走 FCM 时，可能漏看；有未读补推（§触1.1） |
| 插件和排盘脚本（R5） | 默认和主同账号（D18）；装了可选隔离件时以 `ut-w` 跑、每个插件自己的出网（§底1.4） | 默认读得到 `secrets.env`，我知情接受 |
| 费用突然飙升、自动重试刷用量 | 自动重试计入用量，按错误指纹熔断（tech/12 §4.1）；按安全告警处理，夜里也照发（§底4.2）；只告警，不设每台的上限（§办3.5 限5） | 告警之前已经花出去的 |
| 可选加固：rootless 容器、Touch ID 确认 | 这一版不做 | 上面几行的残余都还在；要加的时候回头看这张表 |

### 底3.9 胶水层行为审计与可视化（#117）

主的核心胶水层（信息分拣、消息推送/发件箱/静默顺延、审批流转、镜头就绪检查与解读、任务派发与执行器路由、命令与权限守卫）统一写入只追加的行为轨迹表 `action_traces`（v3 迁移，`docs/tech/04-schema.md`；每日清理默认保留 30 天），拒绝静默卡死、无因失败或静默跳过：

- **统一事件模型**：每条记录归属 `trace_id` 与 6 类 `category`（`triage` | `push` | `approval` | `lens` | `task` | `guard`），覆盖阶段 `stage`、状态 `status`（`queued` | `running` | `blocked` | `done` | `failed`）、人类可读摘要 `summary`、判定理由 `reason`、阻塞原因 `blocker_reason`、处理指引 `action_hint`（如跳转模型配置、外部连接或指定配置文件）、耗时 `duration_ms` 及关联实体引用 `refs_json`。
- **强约束**：任意写入 `queued` / `blocked` / `failed` 时，记录层强制确保 `blocker_reason` 非空且可读；写入异常内部吞错不阻断主业务。
- **隐私与脱敏底线（§读5.1）**：轨迹写入前统一经密钥打码与敏感字段过滤，`summary` / `reason` / `detail_json` 严禁落盘密钥、token、生辰八字原文、`self/` 私人正文或原始命令/草稿全文，只保留脱敏后的安全摘要与引用 ID。
- **只读暴露与桌面端呈现**：`/api/v1` 增量暴露只读接口 `GET /api/v1/traces`（支持按分类、状态、关联实体过滤与阻塞计数）和 `GET /api/v1/traces/:traceId`（单条时间线下钻），并在 `GET /api/v1/status` 可选附带 `trace_summary`（`node` 角色照旧 403）。桌面端不破坏 4 主分区导航，在工作台顶部状态条提供轻量阻塞/轨迹胶囊，在 `设置 › 状态` 提供「胶水层行为轨迹」审阅面板，点击任意记录于右侧检查器下钻展示「输入 → 路由/执行器 → 步骤（阻塞高亮展开、正常折叠）→ 终态回执」及一键配置跳转。
- **本机存储分项观测与白名单缓存清理（#145，AR-05/AR-02）**：新增只读接口 `GET /api/v1/system/storage` 与幂等写入接口 `POST /api/v1/system/storage/prune`（`confirmed`），在 `设置 › 状态` 提供紧凑的「本机存储与缓存清理」卡片，防 symlink 环有界统计并清晰区分「主权核心（迁 VPS 必带）」（`ut.db`、`agent-home/`、`config/`、活跃 `blobs/`）、「本机加密备份」（`backup-staging/`）与「本机可重建索引/缓存」（`kb.sqlite`、`runtime_cache`、孤儿载荷）。严守 AR-02 单写者边界：Hub 仅以只读方式观测 `kb.sqlite`（`reclaimable_bytes=0`，绝不写入或 `VACUUM`）；清理前每一处路径强制经 `assertPrunableTarget` 双重红线校验 + 严格 Hub 侧 5 项白名单，仅回收超 24h 孤儿载荷、`blobs/` 与 `backup-staging/` 半截临时残片（`.tmp*`/`.collect-*`/`*.tmp-*`）、超 7d 轮转旧日志（硬排除活跃 `hub.log`/`relay.log`）、超 24h 会话附件副本及例行统计表滚动，100% 不触碰任何主权数据、有效加密备份、活跃日志与 `kb.sqlite`，清理结果写入 `action_traces`（`stage='storage_prune'`）。

## 底4 定时器

### 底4.1 两种定时器，一张表

| 类型 | 谁创建 | 例子 |
|---|---|---|
| **schedule**（周期） | 定义在 `config/jobs.yaml`（只有我能改），启动或热加载时同步进 `timers` 表 | 07:50 今日一卦（§参1）；08:15 事的整理（§读3.2，卡片跟 08:30 早报发）；08:30 早报（含今日一卦和今日留意）和记忆 diff；21:30 日复盘；22:00 微信群摘要；周日 20:30 周复盘 + 下周前瞻；1 号 20:00 月复盘 + 本月前瞻；03:00 dream。都在 22:30 夜间开始前（§触1.1） |
| **follow-up**（一次性） | 主 agent 在 owner 会话里调用 `followup_set({ at \| in, note })` | "周三下午看看对方回没回""下周一提醒我跟进 X" |

- **Scheduler 每 30 秒轮询一次**。对每个到期的定时器：往它的 lane 投一条 `timer` 事件（去重 ID 是 `timer_id:due_at`），然后把 follow-up 标为 done，或者把 schedule 推进到下一次。**定时器自己从不直接起 run。**
- 停机或合盖期间到期的 schedule（晚于 15 分钟 `GRACE_MS`）：只看最近一个已到期的周期，它到期不满 12 小时就在恢复后补发一次，事件文本开头写「【补发：本该 MM-DD HH:MM 发，当时不在线】」，`job.<name>.last` 记 `catchup: true`；去重键仍是 `任务名:原到期时间`，同一周期不会发两次。更早的周期、超过 12 小时的、或补发时已进入夜间静默而原定时间不在夜里的（非 `urgent` 的对话类任务）仍记 `missed`（S4，2026-12-05，此前一律不补跑）。上一次还在跑时，这一次记为 `skipped`。
- **非紧急定时对话尊重活跃静默窗口（#119）**：`review_day`、`review_week`、`review_month`、`morning` 及未标 `urgent: true` 的 `event` 类定时对话触发前，检查目标 lane 及用户主会话是否有正在运行的 run 或距最后一次用户发言 / 刚结束的 run 不足 `gate.yaml` `push.quiet_minutes`（默认 5 分钟）。处于活跃期时不硬插队、也不直接推进到下一周期，而是把原定触发点记入 `kv` `job.<name>.deferred` 并顺延 `timers.due_at` 至 `min(最后活跃 + quiet_minutes, 原定时间 + max_delay_minutes)`（正有 run 运行时按至少一个静默窗口重试，上限同样不超过 `max_delay_minutes`）。处于合法顺延窗口内不受 15 分钟 `GRACE_MS` 误判 `missed`。静默满窗口后自动补发、清理 `deferred` 再推进到下一周期，并在事件文本与 payload 中注入清晰的话题边界提示（近期 30 分钟内目标 lane 刚聊过天也会注入），避免与刚结束的话题串台。到达 `max_delay_minutes` 上限时：目标 lane 无运行中 run 则按上限补发并带话题切换提示；仍有运行中 run 则记 `deferred_expired` 跳过并触发 `notRun`（复盘类照常落档不留空洞）；若顺延后跨入 `push.night` 夜间静默边界则记 `deferred_night` 跳过并触发 `notRun`。每次顺延与收口都写入 `job.<name>.last` 与结构化日志，可观测可审计。纯后台代码任务（`handlers`）与显式 `urgent: true` 任务不受对话静默窗口拖延。
- run 结束时**可以什么都不发**，这本身就是正常结果，所以不再需要单独的 `quiet` 选项。
- `jobs.yaml` 只放定义，`timers` 表只放运行状态（下次到期时间、上次运行时间），二者不重复。
- 任务写 `enabled: false` 就暂停：不再触发，和删掉一样，但设置留在文件里，随时能打开（控制台的开关，§触5.6）。
- **主是唯一的调度器**（Y1，※ 为了节点离线时不会自己醒来跑旧任务）：节点不存定时状态，只上报、照指令做。CI 盯守、额度到点续跑、空闲释放、worktree 清理，都由主的 `timers`、`tasks` 到点给节点发单次指令。盯 CI 仍用节点自己的 git 登录，行为照 §办3.4 我定的，只是状态挪到主上。节点升级时先排空，排空要有超时，超时按重启处理（它保证升级能完成，不限制任务）。节点适配只留一个接口（§办3.2）。
- **检查脚本**（2026-11-26）：schedule 可以挂一个 `check`。到点先在主所在的节点上跑它，它说没事就不叫模型，记 `skipped_by_check`；有事就把它的输出带进这次 run。不设时长和输出上限。

### 底4.2 Sentinel（代替 heartbeat，纯代码、不调模型）
- 每 5 分钟巡检一次：
  - 审批过期
  - 久没动静的 run 或任务：只显示、进"需要你处理"，不强停（§办3.4）
  - 节点和微信是否在线
  - lark-cli user token 是否健康
  - 各 agent 的错误和额度状态（会话监工，tech/12 §4.1）
  - 用量告警线（只告警）
  - 费用突然飙升：按安全告警处理，夜里也照发
- 有问题就经 §触1.1 的管理通知出口发一条告警（落发件箱，飞书管理群是出口之一），模板是固定的。
- `HEARTBEAT.md` 删掉。主动性来自两处：agent 自己设的 follow-up，以及早报这个 schedule。

### 底4.3 定时任务遇到上游错误

定时触发的活没人在等，可以等上游恢复。适用于定时事件（早报、复盘、到点提醒、事收复盘、镜头结果进会话）和调模型的代码任务（dream、每日整理的模型部分、月度镜头）。我自己发的消息出错时行为不变。

| 错误 | 判定 | 下一次 |
|---|---|---|
| 暂时的 | 429、500/502/503/504/529、过载、网络错误 | 退避 2、5、10、20、30、30… 分钟 |
| 用量上限 | 报错说 weekly / usage limit、额度用完之类 | 报了恢复时间就排在恢复后 2 分钟；没报每 30 分钟看一次 |
| 不重试 | 鉴权、登录失效、请求本身有问题 | 按原来的失败处理 |

- **截止时间**：原定时间后 2 小时（`jobs.yaml` 里 `retry_hours` 可改；月度镜头 12 小时，要赶在当晚月复盘前），并且不晚于下一轮同名任务前 10 分钟。截止时刻再试最后一次，这样我临时换了 agent 或加了额度还来得及；恢复时间在截止之后的，中间不再空打。
- **放弃**：管理群一条消息，每次放弃只发一条，不补跑，也不去私聊打扰我。`job.<名字>.last` 记 `gave_up`。
- **只重跑干净的失败**：这一次没出过字、没发过消息、只用过只读工具才重跑；否则重跑可能重复发话或重复写入，按原来的失败处理。所以定时 run 不发「思考中」卡片，有字了才起卡。
- **失败的这一次不留痕**：会话文件退回到这次之前，否则每重试一次，事件全文就在上下文里多一份。滚动会话的摘要跟着事件带到下一次。
- 重试状态在 `inbox.not_before` 和 `payload.retry`（代码任务在 `kv` 的 `job.<名字>.retry`），重启不丢。排着队的事件不挡我的消息。

## 底5 数据模型（SQLite，草案）

v0.30：`ut.db` 新表结构、空库起步，旧库只读存档（D12，tech/12 §9.3）；下面是 TS 版草案，留作需求参考，`sessions.harness`、`runs.run_token_hash`、`usage.tier` 这类随 pi 和 LLM 代理作废。

这一节和 `core/src/db.ts` 有出入：有 8 张表代码里有、这里没写，有 5 张这里写了、代码里没有，十几张表的列和枚举不同。表结构在 `docs/tech/04-schema.md` 里按新设计重写（取代这一节）；下面留作需求参考。

```sql
messages(id, surface, chat_id, thread_id, sender_id, sender_kind, ts, text, media_ref, raw_json,
         triage_status, triage_action, triage_note, event_id, attn, wait_until)
                                                           -- + FTS5；triage_status: pending|done|skipped
                                                           -- attn（§读2.4）: waiting|answered|read|held，NULL = 不在等
sessions(key, harness, session_ref, generation, surface, tier, model, status, last_active, summary)
                                                           -- harness: sdk|pi；generation：滚动或换模型后 +1
chat_cursors(chat_id, surface, last_msg_ts, last_msg_id, updated_at)
inbox(id, lane, kind, source, source_msg_id, turn_ctx_json, payload_json, status, run_id, ts, not_before NULL,
      UNIQUE(source, source_msg_id))
      -- kind: user|timer|task_done|approval|system；status: received|processing|done|interrupted|failed|dropped
      -- not_before：定时事件等上游恢复时，这个时间之前不取（§底4.3）
runs(id, lane, session_key, sdk_session_id, role, tier, run_token_hash, status, stop_reason,
     side_effects, started, ended)
tasks(id, parent_lane, goal, status, tier, node, agent, workdir, budget, session_ref, attempt,
      last_output_at, started, ended, result_json, card_msg_id)
      -- status: queued|running|waiting|waiting_node|interrupted|done|failed|cancelled
      -- waiting：等我（问你 / 看一眼，§办3.3）；waiting_node：等这台机器（§办3.4）
      -- 迁完之前的 SDK worker 还用 waiting_approval|needs_input，照认
      -- 节点回传带 attempt，小于当前值的直接丢
approvals(id, kind, origin_lane, run_id, requester_id, action, channel, target, as_identity,
          draft, draft_version, refs_json, checks_json, expert_json, trigger_msg_id,
          deferred_tool_json, status, superseded_by, expires_at, decided_by, decided_at,
          card_msg_id, card_thread_id)
      -- kind: send|plan|deferred_tool|glance|ask（glance = agent 的权限请求和通知，ask = agent 问我）
      -- status: pending|approved|rejected|expired|superseded|invalidated
outbox(id, approval_id UNIQUE NULL, lane, channel, target, payload, status, attempts,
       send_by, sent_msg_id, ts)                           -- status: queued|sending|sent|failed|unknown|expired
timers(id, kind, lane, cron NULL, due_at, payload_json, status, created_by, last_fired)
expert_calls(id, ts, trigger, input_ref, verdict_json, cost)
nodes(device_id, os, agents_json, max_parallel NULL, status, extra_json)
      -- §办3.1；身份和配对在 devices（role = node，§触6.7），这里只放节点的状态；max_parallel NULL = 不限
      -- 原 edge_nodes 并入：微信机的 wechat_version、logged_in 放 extra_json
usage(ts, run_id, task_id, tier, endpoint, requester_id, input_tokens, output_tokens, cost)
config_changes(id, ts, file, diff, source)                 -- source: console|chat|card|command|upgrade|proposal|manual
proposals(id, ts, origin_lane, target_file, patch, reason, status,
          tier, hypothesis, evidence_ids, eval_json, version, review_at, rollback_of)
      -- v0.10：tier: A|B|C；status: pending|approved|rejected|expired|live|rolled_back（§进2）
      -- v0.26：status 加 held（和我说过的对不上，挂起等复盘问，§进3.1）；usage 也记节点 agent 自报的用量，标明来源（§进2.2）

-- v0.8：事上修（原 §15）
matters(id, title, domain, lane, status, opened_at, close_condition, closed_at, reviewed_at, file_path, keys, parent_id, merged_into)
  -- status 多一个 merged 和 paused（先搁着，§寸5）；parent_id 指向主线（只一层），merged_into 指向合并后留下的事（§读3.1）
matter_ops(id, ts, kind, summary, why, by, review_id, touches, undo_json, undone_at, undone_by)   -- 事的每次改动和撤销它需要的东西
matter_reviews(id, fp, kind, prio, why, data_json, origin, status, shown_n, last_shown, snooze_until, created_at, decided_at, decided_by, action, op_id)   -- 每日整理的建议（§读3.2）
      -- status: open|active|paused|closing|reviewed|dropped|merged；domain: work|personal
readings(id, ts, matter_id NULL, source, lens, method, profile_version, question, reading_ref,
         claim, revisit_at, look_for, frozen_hash, status, feeling NULL, owner_words, evidence_refs,
         revisited_at)
      -- 专存单门镜头解读（v0.25 与 crosschecks 拆开，§参1）；source: lens|agent；feeling: resonant|neutral|not_yet（以我的原话 owner_words 为准）
      -- claim / look_for / reading_ref 写入即冻结（frozen_hash 校验），之后只能追加回看
crosschecks(id, ts, kind, matter_id NULL, outlook_id NULL, person_id NULL, question, prompt_version,
            sources_json, reading_ids, agreements, divergences, blind_spots, suggestion,
            frozen_hash, status, feeling NULL, owner_words, revisited_at)
      -- v0.25：独立互参账本（§参2）。kind: matter|outlook|review|habit|relation|body|ad_hoc
      -- sources_json：本次实际参与的可选视角槽位与引用（事实/时间线、镜头 reading_ids、身体底图、他人原话、我的原话等，不设必填项）
      -- prompt_version：互参方法/提示词版本，用于跨版本复盘调优；核心内容写入即冻结（frozen_hash），之后只追加回看
body_entries(id, ts, date, kind, summary, metrics_json NULL, source, raw_ref NULL, confirmed, note NULL)
      -- v0.25：身体档案记录（§读5.2），与 self/ 同级隔离（仅我可见），不进 events 和图谱
      -- kind: daily_summary|checkup|symptom|note；source: owner_chat|upload|device_sync；confirmed: 0|1（体检解析经我确认后为 1）
      -- raw_ref 指向仅我可见的体检原件或截图存储
reviews(id, kind, matter_id NULL, period, draft_ref, status, started_at, ended_at, delivery NULL)
      -- kind: matter|daily|weekly|monthly；status: drafted|in_dialogue|done|not_discussed
      -- delivery：代码记的未聊这一轮怎么结束的，sent|replied|not_sent（§觉4）
review_open(id, kind, period, facts, fired_at, deadline, inbox_key, run_id, UNIQUE(kind, period))
      -- 发出去、还在等落档的复盘；到 deadline 由代码收尾（§觉4）

-- v0.9：红尘里修（§觉2、§读5.3）
outlooks(id, horizon, period, lane, parent_id NULL, intention_words, items_json, reading_ids,
         frozen_hash, status, review_id NULL, created_at, revisited_at)
      -- horizon: month|week|day；period: 2026-12 / 2026-W49 / 2026-12-03；parent_id 指向上一级前瞻
      -- items_json: [{ text, why_refs, look_for, revisit_at, owner_words NULL, feeling NULL }]，写入即冻结，回看只追加
      -- status: drafted|sent|discussed|revisited
life_notes(id, ts, surface, text, domain, matter_id NULL)  -- 随手记，src=owner
-- 视图 timeline(ts, kind, domain, matter_id, people, summary, ref)：
--   union owner 消息 / outbox / approvals / tasks / matters / outlooks / readings / crosschecks / body_entries / reviews / life_notes；
--   日程不落库，timeline_query 时现查飞书日历再合并（整张视图仅 owner 会话可用，§读5.1）

-- v0.11：退后（§寸3）
noticings(id, ts, habit_ref, kind, first_by, prompted, review_id NULL, matter_id NULL, owner_words, ref)
      -- kind: habit|rhythm；first_by: owner|agent；prompted: 0|1
      -- habits.md 条目状态：候选 | 认可 | 送一程 | 淡了 | 放下（后两种 v0.24，§寸4；rhythms.md 用 候选 | 认可 | 淡了 | 放下）

-- v0.10：agent 自己的 RSI（§进2）
signals(id, ts, kind, role, run_id, approval_id NULL, task_id NULL, value_json, src)
      -- kind: draft_approved|draft_revised|draft_rejected|replied_myself|triage_missed|triage_noise|
      --       owner_correction|task_failed|task_redo|proactive_ignored|expert_revise …；src 只认 owner 行为
eval_cases(id, role, kind, input_ref, gold_ref, from_signal_id, created_at, active)
      -- 由代码自动攒，agent 不能增删改

-- v0.12：知识库（§读1.5）
raw_sources(sha256 PK, s3_key, mime, bytes, title, origin_url NULL, src, visibility, received_at,
            inbox_id NULL, ingested_at NULL, pages_json)        -- pages_json：这份资料动过哪些页
pages_fts(path, title, body, visibility, updated_at)            -- FTS5（trigram），由代码在 agent-home commit 后同步

-- v0.13：以事为轴（§读2）
events(id, ts, source, ref, place, place_id, actor, kind, level, summary, link, domain, matter_id NULL, topic NULL,
       state, done_at, done_by, msg_ids, created_at, UNIQUE(source, ref))
      -- kind: ask|decision|commitment|progress|risk|deadline|info；level: fyi|watch|reply|decide
      -- state: open（reply / decide 还没处理）|seen（fyi / watch）|done|dropped
      -- done_by: replied|approved|rejected|owner|owner@console|import
      -- source: feishu|<sources.yaml 的 id>|import；place_id = messages.chat_id（群、私聊、<源 id>:<where>）
imports(id, ts, origin, sha, raw_path, summary_json, commit_sha, status)   -- status: applied|undone

-- v0.15：因缘（§读4）。前三张是持久的（我的纠正在这里），后两张是派生视图，随时可以整张重建
persons(id, name, slug NULL, config_key NULL, circle NULL, note NULL, first_seen, first_via, last_seen, cluster,
        status, merged_into NULL, created_at)
      -- slug = people/<slug>.md；config_key = people.yaml 的键（只读引用）；circle: 家人|朋友|同事|合作方|同学|邻里|其他（我分的）
      -- cluster = 自动分的圈子；first_via (JSON)：{kind: chat|matter|page, id, label, with[], me}；status: active|hidden|merged
person_aliases(kind, alias, person_id, src, ts, PRIMARY KEY(kind, alias, person_id))
      -- kind: name|feishu|wechat；同一个 name 指向两个人就是重名，查的时候拒绝并列候选
relations(id, a, b, rel, conf, src, evidence, ts, status)
      -- rel: 夫妻|家人|同事|上级|下属|朋友|合作方|同学|介绍人|…；conf: EXTRACTED（我认过）|INFERRED（推测）
      -- src: owner@console | 会话的 src；status: active|dropped
graph_nodes(id, kind, label, ts)            -- id: me | p:<person> | m:<matter> | c:<chat> | g:<页面路径> | r:<资料 sha>
graph_edges(a, b, rel, conf, weight, first_ts, last_ts, evidence, PRIMARY KEY(a, b, rel))
      -- rel: talks|in|dm|matter|at|link|mentions|key|source|rel；evidence (JSON)：最多 5 条出处
```
v0.13：`messages` 加 `event_id`（这条消息记进了哪个事件，用来按"回复的是哪条"关事件）；`matters` 加 `keys`（这件事在各处的叫法，JSON 数组，Triage 靠它把不同地方说的同一件事串起来），status 加 `done`（导入时已经办完的事）。信息源的消息也进 `messages`：surface `source:<id>`，chat_id `<id>:<where>`。
runs 加 `versions_json`（这次用的 prompt、skill、范例库、模型版本）和 `input_ref`（起草类 run 的输入快照，保留 1 年）；approvals 加 `revise_notes`（我"改一下"时说的话）和 `final_text`。

tasks、approvals、timers 各加一列 `matter_id NULL`；readings、reviews 各加一列 `outlook_id NULL`。runs、tasks 里的 `sdk_session_id` 改名为 `session_ref`。

v0.6 的 `events` 表合并进了 `inbox`（推送群消息进 `messages`），`jobs` 表合并进了 `timers`。
