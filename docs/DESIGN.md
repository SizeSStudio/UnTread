# SStudioBot / UnTread 设计文档（v0.30 修订）

> 状态：M0–M8 在作者自己的实例上跑过（§附3，历史里程碑）。v0.26–v0.27 完成了第一代 TypeScript 重写基线；**v0.30（2026-12-08，独立集成分支 `refactor/rust-v030`）启动全栈纯 Rust 重构 + [`longbridge/nsh`](https://github.com/longbridge/nsh)（纯 Rust 模式，零 QuickJS VM）多端统一原生客户端与 ADE 架构精炼（总规约见 `tech/12-rust-migration.md`）**：在严守 §0 第一性原理（单一成长陪伴主 agent + `self/` 隐私底线 + L2 外发审批 + 密钥只写不读）与原地兼容 `sbot.db`(v9)/`kb.db` 的前提下，卸下旧 Web/Electron DOM 时代的双协议 XSS 暂存与外链强弹窗包袱，升级为 **Calm 陪伴态 ↔ ADE 工程态** 自由分屏工作台（`ut-node` 内置 `ut-pty` 持久终端池 + 结构化适配器双通道，吸收 Alma 上下文压缩/图片批量淘汰/多目录工作区/按 Tab 浏览器桥等实战设计）。
> 一句话：**一个常驻的伙伴，陪我修自己、离苦得乐。它替我办事，也借办事、日常和镜头读懂我；把这几种看法放在一起互相参照，帮我补齐视角、先看见问题，再陪我一点点改。看可以主动，说要克制，抓得住也放得下。飞书管工作，所有对外出口都要我批准。**

<!-- index:start -->
## 索引
编号带层前缀，`§层名` 单独出现指整层；结构见 §0.8。v0.26 之前的纯数字号查 `design/renumber-v026.md`。版本变更在 `design/changelog.md`，从新到旧。设计变了，同一个 PR 里改对应文件、这里的索引和变更记录。

| 层 | 文件 | 章 |
|---|---|---|
| §0 为什么 | `design/00-why.md` | 第一性原理；0.8 整体结构 |
| §办 | `design/01-do.md` | 办1 角色与 harness（v0.30：`ut-hub-runner` 原生多协议循环 + MCP 三档压缩 + Active Image Manager + 溯源 Skill 提炼；主 agent 大秘书/Swarm 总控；专项幕僚；工作域作战室 War Rooms） · 办2 模型层（Anthropic/OpenAI/Gemini/Ollama 空 Key 一等支持 + 单端点多 Key 轮转） · 办3 节点与派活（v0.30 `ut-node` 双通道：内置 `ut-pty` 持久终端池 + 结构化适配器；Task DAG、评审态与后台盯守） |
| §读 | `design/02-read.md` | 读1 记忆（含内置纯 Rust 联邦知识库 `ut-kb` 与节点检索） · 读2 信息源、分拣与事件账本（含对话内纠错销单、纠错进学习，#161；私聊自动起草与飞书 2.0 分拣提醒交互卡片，#164） · 读3 事与每日整理（3.1 含单事全貌：事 ↔ 知识库实体、统一时间线；主线当 Project 管；3.2 整理主线优先） · 读4 人：三层信息与因缘图谱 · 读5 自我档案、身体档案、时间线 · 读6 别人说的话与边界 |
| §参 | `design/03-cross.md` | 参1 镜头与解读账本 · 参2 互参账本 · 参3 reflect 与 lens（v0.30：`ut-hub-lens` 纯 Rust 引擎 + SVG/`resvg` 跨端盘面卡） |
| §觉 | `design/04-aware.md` | 觉1 定位 · 觉2 前瞻 · 觉3 起 · 觉4 复盘 |
| §改 | `design/05-change.md` | 改1 习气与节律 |
| §寸 分寸 | `design/06-measure.md` | 寸1 陪伴的分寸 · 寸2 先安静 · 寸3 退后 · 寸4 放下 · 寸5 不绕着苦转 · 寸6 水位 · 寸7 口吻按人调 · 寸8 默认值（`measure`） |
| §触 触点 | `design/07-touch.md`、`design/08-client.md` | 触1 推、看、对话（1.1 路由表） · 触2 渠道与会话 · 触3 微信 · 触4 渠道与配额 · 触5 旧控制台 · 触6 客户端（08；v0.30 纯 Rust `longbridge/nsh` 多端统一原生 App + Android `embed-android`、Calm ↔ ADE `<DockArea>` 双态、原生 `<Terminal>`/`<Editor>`/`<DiffView>`/`<WebView>`、卸下旧 DOM 双源 XSS 仪式与外链强弹窗 D14 修订、`hub_id` 防脑裂） |
| §底 底座 | `design/09-base.md` | 底1 运行模型、核心与插件、seed（v0.30：CI 预编译签名单二进制 + `ut-deploy` 秒级原子切换，VPS 零现场编译） · 底2 人与身份 · 底3 权限、闸门与审批（3.1 工具三列表、3.3 含外发等授权续发与卡上发送条件 S3、3.8 全系统风险表、3.9 胶水层行为审计） · 底4 定时器（含静默窗口顺延） · 底5 数据模型 |
| §进 改进 | `design/10-improve.md` | 进1 越用越贴（我说的） · 进2 越用越会办事（我怎么用；分拣纠错进 signals / eval_cases / learned_items） · 进3 两边对不上、学到的摆进看 |
| §附 | `design/99-appendix.md`、`progress.md` | 附1 已拍板的决策（含 v0.27、v0.30 方向修订与否掉的方案：否决 `herdr-core` 硬绑定等） · 附4 参考（含 Eta、`longbridge/nsh`、Alma 参考） · 附2 探针与进度（2.21 交给技术设计）、附3 历史里程碑（`progress.md`） |
| 技术设计 | `tech/README.md`、`tech/12-rust-migration.md` 起 | 01–11 为第一代 TS 基线规约；**12 为 v0.30 全栈 Rust + NSH 重构总规约、十大工程护栏 `G1`–`G10` 与多 Agent 并行波次 `R0`–`R7`** |
<!-- index:end -->

## 术语
- **主**：跑核心进程（`ut-hub`）的那台机器和核心进程本身；同一时间一个，哪个系统都能当（§办3.1）。每个主由 `hub.key` 公钥指纹派生唯一 `hub_id`，客户端按 `hub_id` 隔离本地缓存防脑裂。不单写「主」指对话角色。
- **主 agent**：主上和我对话的角色（v0.30 由 `ut-hub-runner` 原生 Rust 多协议循环驱动，兼容既有 Pi JSONL 会话，§办1.1、§办1.2）。**reflect** 是它在复盘、前瞻、起局场景里（§参3）。
- **节点**：主动连主的机器（`ut-node`），双通道架构：① `ut-pty` 内置持久终端池（直连客户端 `<Terminal>`，关窗不断跑）；② 结构化适配器（`agy acp`、Claude CLI/ACP、Codex `app-server`、pi RPC、通用 ACP）（§办3）。节点角色 `node` 批不了审批、答不了看一眼。
- **lane**：一个会话或一个任务是一条 lane；一条 lane 同一时刻只有一个 run（§底1.2，`DispatcherInbox.tla`）。
- **主对话 lane**：我和主 agent 主线对话所在的会话：飞书私聊、客户端 `console:main`，以后别的渠道也一样（§底1.1）。
- **run**：被事件叫醒跑一轮，跑完存好状态退出（§底1.2）。
- **档**（tier）：chat / work / light / expert 四档，各配一个模型；另有可选的 **bulk**，只给历史导入分拣，没配就是 light（§办2.1）。
- **推、看、对话**：触点三层；**看**是我自己去翻的那一层（§触1）。
- **看一眼**（看一眼卡）：卡在那里等我答的卡：权限请求、`ask`、熔断停下问我。进 `approvals`，只认我答（§办3.3）。
- **通知**：不拦人、不用我答，不进 `approvals`，走 §触1.1 路由表。
- **审批卡**：以我名义对外等 L2 动作要我批的卡（§底3.2，`ApprovalOutbox.tla`）。
- **L0 / L1 / L2**：动作分级：自由、内部写、对外或以我名义（§底3.1）。
- **来源标签**：`owner@<surface>`（我亲手发的）、`job@<名字>`、`system@<类型>`，跟着 `ownerTyped` 走（§底2.1）。
- **D 级**：权限、预算、auto 规则和改进机制本身，只由我定（§进2.3）。
- **※**：评审或按原则推出来、改了我定过的行为的条目，不对就否。
- **五环**：办 → 读 → 参 → 觉 → 改 → 回到办（§0）；**分寸**（§寸）横切五环。
- **lens / 镜头**：八字、紫微、六爻等看法；`ut-hub-lens` 纯 Rust 引擎确定性排盘并由 SVG+`resvg` 产出跨端一致盘面图，解读断网或按显式配置回退（§参1、§参3）。
- **dream**：每晚整理记忆的 run（§读1）。
- **RSI**：越用越好：§进1 按我说的贴近我，§进2 是它自己越用越会办事。
- **seed**：新实例的起点文件，改过的不覆盖（§底1.5）。
- **`work` / `personal`**：客户端 thread 两类；`personal`（主对话、`self/`、命盘、身体）不进群和工作台（§触6.5、§读5.1）。
- **作战室（War Room）**：仅限 `work` 域的多 Agent 协同空间（主 agent、专项幕僚与节点 agent 共处一室，显式 `@mention` 与唤醒预算受控，严禁触碰 `self/` 与个人域，v0.27，§办1.6）。
- **制品 / 内嵌组件（Artifact & Widget）**：agent 发布的版本化 HTML 站点、文件或交互组件。v0.30 纯 Rust NSH 原生主壳无 HTML DOM 与 JS 引擎，制品统一在能力隔离的原生 `<WebView>` 面板中实时预览（默认联网、不挂载任何密钥签名或宿主文件桥），不再需要 Electron 时代的 `ut-artifact://` 双源暂存与 27 样本自检仪式（§触6.3、D14）。
- **Calm ↔ ADE 双态**：`ut-app` 的渐进式工作台形态——默认 Calm 陪伴态聚焦主对话与「等你 N」，按 `⌘⇧A` 展开基于 NSH `<DockArea>` 的 ADE 工程态（自由分屏停靠 `<Terminal>`、`<Editor>`、`<DiffView>`、知识库 3 栏工作台与 `<WebView>` 制品预览，§触6.1–6.3）。
- **Task DAG**：任务间父子层级（`parent_id`）与显式依赖边（`task_deps`，支持 `require_done` 按完成或进入评审解锁），配合 `review_state` 与后台盯守 `watch_json` 在看板与计划图中可视编排（v0.27，§办3.4）。
- **`sbot-w` / `sbot-h`**：Linux 服务器上跑活的可选系统账号模型（`sbot-w` 受限沙箱为纯可选运维增强项，不再侵入主架构与个人本机 ADE 灵活度，v0.30，§底3.6）。
- **中继**：端到端加密的中继（`ut-relay`），客户端和节点经它连主，只转密文（§触6.7）。
- **FlClash**：我安卓上常开的代理客户端；占着 VPN，所以手机不装 Tailscale（§触6.7）。
- **rustfs**：服务器上自建的 S3 兼容对象存储，存放加密后的备份与 `ut-kb` Full Original Vault 密文信封（§底1.3、§读1.5）。
