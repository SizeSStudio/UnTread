# 12 · v0.30 全栈 Rust + `longbridge/nsh` 重构与多 Agent 施工规约

> **状态**：已定稿，独立集成分支 `refactor/rust-v030`（2026-12-08）。  
> **定位**：在不丢失任何一处线上数据（原地兼容 `sbot.db` `PRAGMA user_version = 9` 与 `kb.db`）的前提下，将 `protocol/`、`relay/`、`kb/`、`node/`、`hub/` 与 `clients/` **全栈替换为纯 Rust**，并以 [`longbridge/nsh`](https://github.com/longbridge/nsh)（**纯 Rust 模式 `--template rust`，零 QuickJS VM**）统一桌面与移动原生客户端，同时完成 **Calm 陪伴态 ↔ ADE 工程态** 架构精炼。  
> **施工纪律**：R0–R6 期间所有子波次 PR 一律合入 `--base refactor/rust-v030`，**绝不直接触碰 `main`**（避免触发线上 `sbot-deploy.timer` 重启生产实例）；待 R7 演练与 7 天观察通过、用户点头后再一次性切入 `main` 并清理旧 TS 目录与 `core/`。

---

## 1. 为什么做全栈 Rust + 纯 Rust NSH，以及本次精炼了什么

### 1.1 现网 TS 栈的真实瓶颈
1. **多运行时包袱与客户端分裂**：现网并存 Node 24/26、Electron 45（[`clients/desktop/`](../../clients/desktop) 通过 `ELECTRON_RUN_AS_NODE=1` 拉起 4 套 JS 子进程）、React 19 + Vite（[`clients/web/`](../../clients/web)，7.4 万行）、Expo 58 + RN 0.88（[`clients/app/`](../../clients/app)，1.4 万行），外加 [`kb/`](../../kb) 暗藏的 `python3` / `node .mjs` / `swift` 子进程调用；桌面常驻数百 MB，桌面与手机界面彻底割裂。
2. **模型层协议耦合**：[`docs/benchmark/data.json`](../benchmark/data.json) 暴露历史对话层绑死 Anthropic `/v1/messages` 假设（20 个预设中 18 个在对话层不通，Ollama 空 Key 被拒）。
3. **Web/DOM 时代的过度防御仪式**：`ut-app://` 与 `ut-artifact://` 双协议暂存、主壳禁 HTML/远程图片、逐件切离线 CSP、27+4 恶意样本 `--selftest` 以及每次点常规 `https://` 外链弹窗确认，本质都是在替「Chromium DOM 渲染进程一旦 XSS 就能调 IPC 偷密钥」买单——在没有 HTML DOM 和 JS VM 的纯 Rust 原生 UI 壳中，这套攻击面天然不复存在。

### 1.2 用户拍板的设计精炼（D 级修订备忘）
以下放宽与精炼由用户亲自定夺（同步记入 [`docs/DESIGN.md`](../DESIGN.md)、[`design/01-do.md`](../design/01-do.md)、[`design/08-client.md`](../design/08-client.md)、[`design/99-appendix.md`](../design/99-appendix.md)、[`design/changelog.md`](../design/changelog.md)）：

| 维度 | 旧设计（v0.26–v0.27） | v0.30 精炼定稿 |
|---|---|---|
| **主壳内容与制品渲染**（§触6.3 D14 / §触6.8） | Electron 主壳禁 HTML/远程图片；双协议 `ut-app://` + `ut-artifact://`；逐件切离线 CSP；27 恶意样本 `--selftest` | **纯 Rust NSH 主壳无 DOM、无 JS 引擎，天然免疫 Web XSS**。主壳 `<TextView>` 正常渲染富文本/图片/表格/KaTeX 公式/代码块；HTML/React/Mermaid/SVG/PDF 制品统一在能力隔离的 `<WebView>` 中实时预览（默认联网、不挂载任何密钥签名或宿主 FS 桥）；取消 `ut-artifact://` 暂存、逐件切离线 CSP 与 27 样本 `--selftest` 仪式 |
| **外链点击行为**（§触6.8） | 每次点外部链接均弹窗二次确认 | 仅拦截危险伪协议（`javascript:` / `data:text/html` / 非授权 `file:`）；常规 `https://` / `mailto:` 直接打开，代码与笔记路径走 ADE 智能链接路由 |
| **客户端布局与灵活度**（§触6.1–6.3） | 桌面固定 3 栏 React Web、手机阉割为 3 屏 Expo 伴侣，无内置真终端与自由分屏 | 一套纯 Rust `ut-app` 支撑 **Calm 陪伴态 ↔ ADE 工程态**（`⌘⇧A` 切换）：底层基于 `nsh_base::dock_area` 自由拖曳分屏/Tab 停靠；手机自动收敛为 4 Tab + 侧滑项目/Agent 抽屉，同样可看转录、批卡、发终端指令 |
| **Linux 重型沙箱位置**（§办1.3 / §底3.6） | `sbot-w` / `bwrap` / `iptables` / `worker-exec` 耦合在主路径叙述中 | 回归 [`design/00-why.md §0.4`](../design/00-why.md)「除非我主动说过，不做限制」：退为 Linux 服务器纯可选运维增强件，不侵入主架构与个人本机 ADE 灵活度 |
| **模型与网关层**（§办1.1 / §办2） | `pi-coding-agent` JS SDK + Anthropic 端点假设 | `ut-hub-runner` 与 `ut-hub` Proxy 原生一等支持 **Anthropic Messages、OpenAI (Chat + Responses)、Gemini、Ollama/LM Studio（支持空 Key）**，支持单端点多 Key 故障轮转 |

### 1.3 绝不松口的 3 条真底线
1. **以用户名义对外发消息 / 外部副作用动作 → 一律过 L2 审批卡**（`ApprovalOutbox.tla` 不变量全保留）。
2. **密钥只写不读 + 设备私钥永不离开系统硬件/OS 密钥库**（macOS Keychain / Windows DPAPI / Linux SecretService / Android Keystore，拒绝明文落盘；日志、事件流、工具记录、Agent 环境变量零秘密）。
3. **`self/`、出生信息、命盘、身体档案严格隔离出飞书群、工作台、作战室与他人会话（§读5.1）**（工具三列表 `typed / system / others` 与 `selfGuard` 编译期+运行期双重强制）。

---

## 2. 外部依赖尽调结论：为什么否掉 `herdr-core` 硬绑定，吸收 Alma 什么

### 2.1 `herdr` / `herdr-core` 尽调否决记录（严禁后续 Worker 重新引入硬耦合）
经核查上游仓库（2026-12-07）：
1. **架构断代分裂**：54.7K 星的 `herdrdev/herdr` 已于 `v0.9.5`（2026-10-14）冻结为 legacy TUI；团队转向 `herdrdev/herdr-core`（`0.1.23`，`hc` CLI，无正式 GitHub Release）+ `herdrdev/herdr-app`，新旧两代不共享 workspace、终端与 socket 协议。
2. **稳定性未达底座要求**：`herdr-core 0.1.23` 存在活跃高危缺陷——macOS 端 core 误判 live holder EOF 导致在跑终端被重复拉起或孤儿化（`#557`）、Windows 内核 Primary Token 句柄泄漏（`#556`）、`hc send` 粘贴与回车竞态（`#543`/`#564`）、队头阻塞（`#544`）。
3. **Alma 集成 Herdr 的前车之鉴**：`yetone/alma-releases` 被迫双写 legacy / `herdr-core` 两套桥接（`#111`），`0.1.23` 升级导致终端白屏（`#829`），且靠猜本地 JSONL 转录 + 爬 PTY 屏幕字符导致绑错会话（`#305`/`#716`）、首轮提示词卡死（`#812`）与满屏假“等你输入”提醒（`android-v7.11`/`v7.13`）。此外 `herdr-core` 的 `hc exec/file/machine` 与 `ut-node` 严重重叠。

**定稿方案 — `ut-node` 原生双通道（零第三方守护依赖）**：
- **通道 A：内置轻量持久终端池 `ut-pty`（~700 LOC，`portable-pty`）**
  - 在 `ut-node` 进程内托管持久 PTY 会话（环形输出回放缓冲 + 窗口尺寸协调 + **OSC 7501** 语义状态码监听），客户端关窗重连不断跑，经 Noise NK 帧直喂 NSH `<Terminal>`（同机走 Unix Socket / Named Pipe 零拷贝低延迟）。
  - 适用：交互式 Shell、任意第三方 CLI（Cursor / OpenCode / Aider / REPL）、以及人类随时接管终端现场。
- **通道 B：结构化 Agent 适配器（继承并硬化 [`node/src/adapters/`](../../node/src/adapters)）**
  - Codex（`codex app-server` JSON-RPC）、Pi（`pi --mode rpc` JSONL）、Antigravity（`agy acp --stdio`）、Claude Code（优先对比 `claude -p --input-format stream-json --output-format stream-json` 与 `claude-agent-acp`，彻底拔掉 Node 专属 `@anthropic-ai/claude-agent-sdk`）、以及通用 ACP。
  - 适用：主 Agent `task_start` 编排、Task DAG、精准权限/提问看一眼卡、用量统计与 `TaskLifecycle.tla` 状态机。
- **后置可选扩展**：待未来 `herdr-core` 1.0 协议稳定后，仅作为只读外部终端观察插件接入，绝不阻塞主线。

### 2.2 从 Alma（`v0.4.1898` / `android-v7.24`）吸收的 6 项设计 + 6 条首日防坑不变量

**直接吸收的 6 项核心能力**：
1. **信息层级与侧栏减噪**：左侧采用 **`Project → 主线程 → 可折叠派发子任务`** 三级树；默认自动隐藏后台短命记忆提取/标题生成线程；按机器（含 Windows WSL 环境）自动探测已安装的 CLI Agent 并缓存。
2. **多目录 Workspace + 智能链接路由**：一个 Project 支持挂载多个关联目录（如前端仓+后端仓+文档目录）并自动提取项目图标；对话中点击图片/PDF/HTML/Markdown 在 `<DockArea>` 侧栏就地预览，点击 `path/to/file.rs:42` 直接在内置 `<Editor>` 打开并滚到对应行。
3. **上下文工程三件套**：
   - **MCP 输出三档压缩**：为每个 MCP Server / 工具提供 `exact`（精准结构提取）/ `compact`（超阈值走便宜档摘要）/ `passthrough`（直通）策略；
   - **Active Image Manager（防多图炸网关 + 保 Prefix Cache）**：历史多模态图片接近上限（如 16 张）时**按批次一次性淘汰最老的一组图片为文本占位摘要**，避免每轮单张淘汰导致整个 Prompt Prefix Cache 失效；
   - **工具/派活小模型分流**：支持将纯检索摘要、标题生成、MCP 压缩固定路由到 `light` 档便宜模型。
4. **单端点多 API Key 故障轮转**：`models.yaml` 的每个 `endpoint` 支持配置 `key_refs: [...]` 多把密钥池，遇限流/配额耗尽自动平滑轮转，并在内存缓存 `model → 可用 key` 映射减少无效重试。
5. **细粒度工具权限规则 + 改进版 Skill 自动提炼**：
   - 本机/工作区工具支持按类别与 glob 配置 `allow / ask / deny`（对外以用户名义发信仍强制走 L2 审批卡）；
   - 支持「把这次做法沉淀为 `SKILL.md`」，并修复 Alma 三个痛点：① 强制匹配当前对话语言；② frontmatter 记录 `created_at` 与 `source_thread_id` 并同步记入记忆索引；③ 内置与自定义 Skill 均可单独启停。
6. **按 Tab 显式授权的 Chrome Browser Relay（R4/R5 接入）**：内置轻量本地 loopback WebSocket + Chrome MV3 扩展桥，**所有新开 Tab 默认不挂载**，仅用户主动点亮扩展图标的当前 Tab 才允许主 Agent 读取 DOM / 辅助操作，与重隐私理念完全契合。（明确**不做** Alma 的全屏推流 Remote Screen 与全天候录屏 Activity Recorder。）

**首日写进代码的 6 条防坑不变量（Alma 踩坑教训）**：
- `INV-A1` **完工通知 2.5s 防抖**：工具刚结束模型紧接着起下一轮时，严禁误发“任务完成”桌面/手机推送。
- `INV-A2` **严禁靠 PTY 屏抓猜“等你”态**：「等你 N」只认结构化协议事件（审批卡 / `request_permission` / `ask` / OSC 7501 明确信号），绝不扫终端字符猜问号。
- `INV-A3` **流式滚动第一帧解吸底**：流式输出期间用户向上滚轮/触控滑动的**第一个 tick 立即解除 `stick_to_bottom`**，到底部阈值或点“回到底部”才恢复。
- `INV-A4` **移动端看终端只读尺寸与输入法保护**：手机打开桌面正在跑的 `ut-pty` 终端时，默认平移缩放查看、**绝不把桌面 160 列 PTY 强行 `SIGWINCH` 压成手机 42 列**（提供显式“适配手机宽度”开关）；中文拼音/五笔 `composing` 期间严禁任何后台刷新重置输入框。
- `INV-A5` **组件状态只报真实健康度**：MCP、中继、飞书、本地守护的绿灯必须代表握手/探针实测存活，绝不把 `enabled: true` 配置布尔值画成“已连接”。
- `INV-A6` **`AutoCompact` 能力拒绝缓存带作用域与 TTL**：上游不支持某压缩/思考特性时，按 `(provider, endpoint, model)` 键缓存且带 1 小时 TTL（改配置立即清空），严禁进程级永久拉黑。

---

## 3. Cargo Workspace 13-Crate 布局与编译期依赖边界

根 `Cargo.toml`（`resolver = "3"`, `edition = "2024"`）统一管理以下 **13 个 Crate**，用 Rust 编译器直接取代 [`scripts/import-check.ts`](../../scripts/import-check.ts) 的手工 import 检查：

| Crate 路径 | 产物类型 | 对应现网目录 | 允许依赖的本仓 Crate（编译期硬边界） | 核心职责 |
|---|---|---|---|---|
| `crates/ut-protocol` | `lib` | [`protocol/`](../../protocol)、[`executors/acp-wire.ts`](../../executors/acp-wire.ts) | **无**（零本仓依赖） | Noise NK 状态机、Envelope、分片帧、`client_ops`、`/api/v1` 与 `/node/v1` 类型、`ut-pty` 帧、`schemars` JSON Schema 快照门禁 |
| `crates/ut-relay` | `lib` + `bin` (`ut-relay`) | [`relay/`](../../relay) | 仅 `ut-protocol` | 零明文端到端加密 WSS 中继（独立 VPS 守护 + 桌面本机模式子进程） |
| `crates/ut-kb` | `lib` + `bin` (`ut-kb`) | [`kb/`](../../kb) | 仅 `ut-protocol` | SQLite/FTS5（`cjkTokenize` 1:1 兼容）、3 阶段 `rayon` 并行入库、纯 Rust HTML/Office/PDF 提取、4 个原生在线源、Entity Wiki、时态 Claims、`UTEV1` + SigV4 Vault、权威/边缘同步、共享 MCP；对外提供默认全功能与 **`readonly` feature** |
| `crates/ut-hub-db` | `lib` | [`hub/src/db/`](../../hub/src/db) | 仅 `ut-protocol` | 原地嵌入 `v1.sql`–`v9.sql`（`PRAGMA user_version = 9`）、单写 Actor + N 只读连接池、`change_log` 触发器、`VACUUM INTO` 迁移前快照 |
| `crates/ut-hub-runner` | `lib` | [`hub/src/runner/`](../../hub/src/runner)、`proxy.ts` | 仅 `ut-protocol` | 原生多协议 LLM 循环（Anthropic/OpenAI Chat&Responses/Gemini/Ollama 空 Key）、单端点多 Key 轮转、Pi JSONL 会话兼容、mid-run `steer`、MCP 三档压缩、Active Image Manager |
| `crates/ut-hub-feishu` | `lib` | [`hub/src/channels/feishu/`](../../hub/src/channels/feishu) | 仅 `ut-protocol` | `prost`（`pbbp2.Frame`）+ `tokio-tungstenite` 原生飞书长连接、3s ack、确定性斜杠命令、CardKit 限频流式更新、`lark-cli` user 身份封装、打码日志 |
| `crates/ut-hub-lens` | `lib` | [`hub/src/lens/`](../../hub/src/lens) | 仅 `ut-protocol` | 八字/紫微/六爻确定性排盘引擎、`local_ollama` 回环校验、`anonymized_llm` 脱敏综合、**纯 Rust SVG → `resvg` 高清命盘/五环卡片渲染** |
| `crates/ut-hub` | `lib` + `bin` (`ut`, `ut-hub`) | [`hub/`](../../hub) 其余模块 | `ut-protocol`, `ut-hub-{db,runner,feishu,lens}`, **`ut-kb`（仅开 `readonly` feature）** | Inbox/Dispatch、工具三列表与 `selfGuard`、Approvals/Outbox、Link（双中继）、`/api/v1` + `/node/v1`、Tasks/DAG/Watcher、War Rooms、Artifacts、Projects、Memory(git+dream)、Sources/Triage、Ledgers、Timers/Sentinel、Improve、`age` 备份、独立 `logs.sqlite` 诊断 |
| `crates/ut-node` | `lib` + `bin` (`ut-node`) | [`node/`](../../node) | `ut-protocol`, `ut-kb`（全功能） | Noise 节点链路、**通道 A `ut-pty` 持久终端池**、**通道 B 结构化适配器**（Claude CLI/ACP、Codex、Pi、`agy acp`、通用 ACP）、`ut-node mcp` 反向开放、内嵌 `ut-kb` 节点检索、worktree/CI 巡检、排空自升级 |
| `crates/ut-client-core` | `lib` | [`clients/shared/`](../../clients/shared)、`web/src/store`、`lib/waiting.ts` | 仅 `ut-protocol` | UI 无关连接状态机、幂等写队列（`ClientConnWrites.tla`）、规范化响应式数据模型、「等你 N」统一聚合、流式 CJK Markdown 闭合修复器（`markdown_stream`）、`hub_id` 隔离缓存 |
| `crates/ut-platform` | `lib` | [`clients/desktop/`](../../clients/desktop) 原生部、[`clients/app/modules/`](../../clients/app/modules) | `ut-protocol`, `ut-client-core` | OS Keychain / Windows DPAPI / Linux SecretService / Android Keystore JNI、原生目录/路径选择器（`rfd`）、Login Shell `$PATH` 提取、Windows `PATHEXT`/Job 脱离、菜单栏 `tray-icon` + `global-hotkey`、桌面本机 `ut-hub`/`ut-relay`/`ut-node` 守护托管、SSH 隧道 |
| `crates/ut-app` | `lib` + `bin` (`ut-app`) | [`clients/web/`](../../clients/web)、[`clients/app/`](../../clients/app) | `ut-protocol`, `ut-client-core`, `ut-platform` | 基于 `longbridge/nsh` 纯 Rust 模式的跨端统一界面（Calm ↔ ADE `<DockArea>`、主对话、`<Terminal>`、`<Editor>`、`<DiffView>`、KB 3 栏工作台、`<WebView>` 制品预览、五环视图、设置与 `nsh-updater`；Android 走 `embed-android`） |
| `crates/ut-interop-tests` | `lib` (test-only) | 跨栈互操作与形式化回归 | `ut-protocol`, `ut-relay`（按波次追加） | Rust ↔ TS Noise NK / 分片双向字节级互测、现网 `sbot.db`(v9) & `kb.db` 原地读写回归、6 套 TLA+ 状态机属性测试 |

> **冻结目录**：[`core/`](../../core)（1.5 万行旧单机代码）在重构期完全冻结、不迁移，于 R7 随旧 TS 目录一并删除。

---

## 4. 十大强制工程护栏（`G1`–`G10`，所有 Worker 必读）

每一条护栏均对应现网代码或 `longbridge/nsh` `v0.8.1` 的真实暗雷，任何 PR 不得违反：

### G1 · VPS 严禁现场编译 Rust，部署全面切为「CI 预编译签名单二进制 + 秒级原子切换」
- **根因**：在 2–6 GB 内存的线上 VPS 上执行 `cargo build --release` 会吃满 CPU 与 4+ GB 内存，直接冲击甚至 OOM 杀死线上 `ut-hub`。
- **规则**：
  1. 构建只在 GitHub Actions 或开发机进行，产出 Linux `x86_64` / `aarch64` 二进制包 + `SHA256SUMS` + Ed25519 发布签名；
  2. `ut-deploy` 下载对应 `<sha>` 预编译包、校验哈希与 Ed25519 签名、原子切换 `/srv/data/ut-app/current` 软链并重启 systemd 服务；15 秒内未打印 `"hub up"` 或进程退出则 1 秒切回上一版并写 `ROLLBACK_FROM`；
  3. **五环・改（`improve`）分层**：B 级可调提示词与 `SKILL.md` 保持运行时热读磁盘（零重编）；[`hub/src/improve/targets.ts`](../../hub/src/improve/targets.ts) 的 `ALLOW_C` / `DENY` 迁移映射至 `crates/ut-hub/src/{tools,runner,triage,sources,channels,memory,tasks,push,ledgers,timers}`，C 级 PR 合入后由 CI 产出新二进制下发。

### G2 · 彻底拔除 `ut-kb` 的 Node `.mjs` 与 Python 运行时尾巴
- **根因**：现网 [`kb/src/ingest/sources/online.ts`](../../kb/src/ingest/sources/online.ts) 用 `spawn(process.execPath)` 调 `node` 跑 [`kb/plugins/*.mjs`](../../kb/plugins)，[`parse-binary.ts`](../../kb/src/ingest/parse-binary.ts) 调 `python3` 跑 [`extract_doc.py`](../../kb/scripts/extract_doc.py)。卸掉 Node/Python 后会直接断死。
- **规则**：
  1. `feishu`、`git-remote`、`jira`、`sdlc` 4 个内置在线源插件**直接用纯 Rust 编译进 `ut-kb`**；外部自定义在线源改为执行显式配置的命令/可执行脚本（严格保留 `ONLINE_ENV_ALLOWLIST` 与 `FORBIDDEN_ONLINE_ENV_RE` 环境变量白名单守卫）；
  2. HTML（`scraper`）、DOCX/XLSX/PPTX（`zip` + `quick-xml`）与文本型 PDF 纯 Rust 进程内提取，结果照旧 gzip 缓存进 `parse_cache`；macOS 本地 OCR 通过 `objc2-vision` 原生 FFI 调用；LibreOffice `soffice` 仅保留为可选的高保真 Office→PDF 预览增强项（缺失时优雅降级文本视图，绝不报错崩入库）。

### G3 · SQLite 多线程并发死锁防护与 FTS5 分词字节级兼容
- **根因**：Node `DatabaseSync` 单线程天然串行，迁到 Rust `tokio` 多线程后若共享可写连接池，默认 `BEGIN`（deferred）读转写会无视 `busy_timeout` 立即抛 `SQLITE_BUSY`；且现网 `messages_fts`/`pages_fts` 用 `tokenize='trigram'`，[`kb/src/tokenize.ts`](../../kb/src/tokenize.ts) 用特定正则切双字 bigram 喂 `chunks_fts`。
- **规则**：
  1. `ut-hub-db` 与 `ut-kb` 一律采用 **1 个独占写线程 Actor（`mpsc` 队列 + 显式 `BEGIN IMMEDIATE`）+ N 个只读连接池（`SQLITE_OPEN_READ_ONLY` + `PRAGMA query_only = ON`）**；
  2. 强制启用 `rusqlite` 的 `bundled` 特性（内置现代 SQLite + FTS5，严禁链接各 OS 版本不一的系统 `libsqlite3`）；
  3. `trigram` FTS5 表对 `< 3` 个字符的中文短词查询（如“排盘”、“体检”）自动回退参数化 `LIKE` 过滤；
  4. `ut-kb` 分词函数必须与 [`kb/src/tokenize.ts`](../../kb/src/tokenize.ts) 的 `cjkTokenize`（`/[a-z0-9][a-z0-9_\-.]{1,}/g` + `/[\u4e00-\u9fff]+/g` 重叠双字 bigram）**字节级 100% 一致**，并附对照单测；未来若升级分词策略，必须在打开时检测版本号并从 `chunks` 表自动秒级重建 `chunks_fts`。

### G4 · 大载荷与 Vault 传输严禁整文件驻留 `Vec<u8>`
- **规则**：`ut-protocol` 大载荷拉取（> 1 MiB）与 `ut-kb` Full Original Vault（`UTEV1` 加密信封 + RustFS S3 SigV4 上传下载）必须采用 **64 KiB 临时文件流式读写 + 增量哈希校验**，保证 2 GB 内存机器并发传输百 MB 级 PDF/录屏时内存平稳。

### G5 · `longbridge/nsh` 版本锁死与 `v0.8.1` 已知缺口标准绕过法
- **根因**：`longbridge/nsh` 迭代极快（`v0.8.1` tag commit `98b97b1cca7ee1a316e22747458d11c112b44c47`），且当前 `0.8.1` 存在两个刚暴露的桌面缺口：`#4910` 内置 `Picker` 不返回桌面本地路径且无选目录 API、`#4911` `RichEditor` 无回车提交拦截回调（另有 `#4353` 超大文档缩放掉帧、`#4808` `DockArea` 需显式传固定 group id）。
- **规则**：
  1. **锁死验证过的 `nsh` 版本 / Git Commit SHA**（匹配对应版本的 `nsh` CLI），按波次主动升级，严禁跟浮动 `main`；若遇紧急小钩子需求，通过根 `Cargo.toml` 的 `[patch]` 打轻量补丁（Apache-2.0）；
  2. **所有 NSH 基础组件必须在 `crates/ut-app/src/ui/` 包一层本仓薄封装**（遵循 NSH 官方 `rust.md` 规范），业务视图不直接裸调底层样式，上游 API 微调只改一处；`<DockArea>` 所有布局节点必须携带稳定显式 `id`（规避 `#4808`）；
  3. **选目录与拿本地文件路径**：桌面端统一调 `ut-platform` 封装的原生 `rfd`（Rusty File Dialogs），不走 NSH 受限的 Web 式 `Picker`（彻底绕过 `#4910`）；
  4. **聊天输入框（Composer）**：采用原生支持 `submitBehavior`、`onSubmit` 与 CJK IME `composing` 保护的 multiline `Input` + 独立 `@agent` / `/command` 浮层面板 + 顶部附件 Chip 条，不强绑 `RichEditor`（绕过 `#4911`）。

**`crates/ut-app` 接入 NSH 纯 Rust 模式的标准清单（已对齐 `longbridge/nsh` `examples/tasks-rs`）**：
```json
// crates/ut-app/nsh.json
{
  "name": "UnTread",
  "id": "com.untread.app",
  "appearance": "system",
  "theme": "theme.json",
  "rust": ".",
  "root": "App"
}
```

### G6 · 纯 Rust UI 秒级开发反馈环（弥补无 JS HMR）
- **根因**：NSH 纯 Rust 模式下修改 Rust UI 代码需增量编译并重启进程，无 JS 热替换。
- **规则**：
  1. 根 `Cargo.toml` 默认配置 `[profile.dev.package."*"] opt-level = 2`（三方库只编一次且运行流畅，本仓 crate 保持 `opt-level = 0` 极速增量编译）；开发机启用快速链接器（macOS `lld` / Linux `mold`）与 `sccache`；
  2. 颜色、圆角、间距放外置 `theme.json`，并将纯状态/排版逻辑下沉至不依赖 UI 引擎的 `ut-client-core`（`cargo test -p ut-client-core` < 0.5 秒），UI 组件交互用 `nsh_testing::Headless` 做秒级无头断言。

### G7 · Android 统一走 `embed-android` 极薄原生壳 + 老设备无缝覆盖升级
- **根因**：NSH 无 Gradle 直打模式目前未透传 Android 系统分享 `EXTRA_TEXT`（`#4383`）、缺少 `onTrimMemory` 释放图片缓存钩子（`#4070`），且接入 FCM / Health Connect `.aar` 链条繁琐；同时老用户手机硬件 Keystore 里的设备密钥依赖完全一致的 `applicationId` 与 APK 签名证书。
- **规则**：
  1. Android 端采用 NSH 官方支持的 **`embed-android` 模式**（几百行标准 Kotlin/Gradle 宿主嵌入 `nsh.aar`，**100% 界面仍是纯 Rust `ut-app`**，零 React Native）；
  2. **严禁更改现有 Android `applicationId` 与发布签名 keystore**，确保新 APK 可在老手机上直接覆盖安装并原地读取 Android Keystore 硬件设备私钥；
  3. Kotlin 薄壳集中托管 5 件事：Android Keystore Ed25519 签名、FCM 令牌获取与通知点击深链（`untread://item/<ref>`）、系统分享面板 `ACTION_SEND`（微信/浏览器一键分享入库或发主对话）、Health Connect 日级摘要读取（默认关）、`onTrimMemory` 缓存清理；
  4. 移动端切后台立刻发 `foreground: false`，切回前台由 `ut-client-core` 走毫秒级幂等重连 + `change_log` `seq` 增量追平，绝不假设后台 WebSocket 存活。

### G8 · 桌面 OS 级细节：Login Shell `$PATH`、Windows 进程脱离、菜单栏常驻、截图粘贴与由内向外签名
- **规则**：
  1. **真实 `$PATH` 提取**：macOS / Linux 从图形界面双击启动 `.app` 时，`ut-platform` 与 `ut-node` 启动阶段跑一次 `$SHELL -lic env`（带 3s 超时与干净保底路径）提取完整 `PATH`，确保能找到 `/opt/homebrew/bin`、`~/.cargo/bin`、`~/.local/bin` 下的 `claude`、`codex`、`git`、`gh`、`lark-cli`；
  2. **Windows 派生与防连坐（绕过 NSH `#4852` / `#3923`）**：`ut-node` 与 `ut-platform` 自管 `std::process::Command` / `tokio::process::Command`，在 Windows 上用 `which` 解析 `PATHEXT`（`.exe` / `.cmd`），后台守护与持久 `ut-pty` 开启 `CREATE_BREAKAWAY_FROM_JOB` / 独立进程组，关闭客户端窗口绝不连坐杀死在跑任务；
  3. **桌面陪伴常驻与高频输入**：`ut-platform` 集成 `tray-icon`（菜单栏常驻，显示「等你 N」计数，点窗口关闭按钮退驻后台不断守护）与 `global-hotkey`（全局快捷键呼出速记/提问浮窗）；聊天框首版支持**剪贴板截图直接 `⌘V`/`Ctrl+V` 粘贴为图片附件**及拖拽文件/文件夹入窗；
  4. **macOS Inside-Out 嵌套签名与更新公钥预埋**：`.app` 内打包内置 `ut-hub`、`ut-relay`、`ut-node` 子二进制时，打包脚本必须**由内向外逐个二进制独立签名**最后再签外层 `.app`（淘汰旧 `codesign --deep`）；首版即在编译期烤入 `nsh-updater` 的 Ed25519 更新验签公钥。

### G9 · 流式 CJK Markdown 防闪烁修复器 + 纯 Rust SVG/`resvg` 跨端盘面图
- **规则**：
  1. `ut-client-core::markdown_stream` 在喂给 NSH `<TextView>` 前执行两步轻量确定性预处理：① 自动补齐流式传输中尚未闭合的代码围栏 ```` ``` ````、行内代码、数学公式 `$`、表格行与未完链接（对齐原 `remend`，半截链接禁点）；② 归一化中文引号/括号紧邻 `**粗体**` 的边界（对齐原 `markdown-it-cjk-friendly`）；流式增长时只增量重解析尾部活跃块；
  2. 八字/紫微/六爻盘面图与五环复盘分享卡在 `ut-hub-lens` 中统一输出**确定性纯 Rust SVG**，再经 `resvg`（NSH 已内置同款依赖）光栅化为高清 Retina PNG——无头 Linux VPS 发飞书图片卡与桌面/手机客户端展示、导出分享长图共用同一套 Rust 代码，像素 100% 一致。

### G10 · 本机 Hub ↔ 云端 Hub `hub_id` 防脑裂 + 仓库门禁/三生文档无缝衔接
- **规则**：
  1. **防脑裂（Split-Brain）**：每个 Hub 实例由 `hub.key` 公钥指纹派生唯一不可变 `hub_id`；客户端本地缓存、离线草稿与游标严格按 `hub_id` 分目录隔离。用户可在「本机零 VPS 自托管 Hub」与「远端云 VPS Hub」间显式切换 Profile，**云端断网时严禁静默回退连到本机空 Hub**；提供 `ut backup` → 云端 `ut restore` 一键 `age` 加密毕业迁云路径；
  2. **老桌面配对平滑过渡**：旧 Electron 桌面端的 `device.key` 由 Chromium `safeStorage` (`v10`) 加密；新 `ut-app` 桌面端改用原生独立 Keychain/DPAPI 条目（`com.untread.device-key`），首次启动若检测到同机本机 Hub 则通过本机 socket 自动完成无感信任换绑，连远端 VPS 则引导一次性飞书 `/pair` 或旧端出码换绑，不触发跨应用钥匙串告警弹窗；
  3. **门禁不中断**：
     - **协议只增不减**：`crates/ut-protocol` 通过 `schemars` 导出 JSON Schema，在 `cargo test -p ut-protocol` 中直接对比现网 [`protocol/snapshot.json`](../../protocol) 做窄化拦截，无缝接棒 [`scripts/protocol-check.ts`](../../scripts/protocol-check.ts)；
     - **SQL 迁移冻结**：[`scripts/check-migrations-frozen.sh`](../../scripts/check-migrations-frozen.sh) 原样保留，`ut-hub-db` 通过 `include_str!` 直接引用 [`hub/src/db/v1.sql`](../../hub/src/db/v1.sql)–`v9.sql` 单一真源文件（不拷贝第二份 SQL），新表只追加 `v10.sql`；
     - **泄露守卫与三生文档**：每次提交必跑 `bash scripts/leak-guard.sh`；在 R0/R1 扩展 [`scripts/arch-scan.ts`](../../scripts/arch-scan.ts) 与 [`scripts/stories-check.ts`](../../scripts/stories-check.ts) 同时识别 `crates/*/src/**/*.rs` 模块与 `pub fn/struct/enum/trait` 符号，确保 Pin 1 (`ut-arch`) 与 Pin 2 (`ut-product`) 活文档在双栈过渡期不断链。

---

## 5. 6 套 TLA+ 形式化并发不变量映射表

[`docs/formal/README.md`](../formal/README.md) 中经 TLC 模型检验并堵住 19 个真实竞态 Bug（`BUG-01`–`BUG-15`）的 6 套规约，必须在对应 Rust Crate 中落成确定性状态机单测（`proptest` / 状态交错测试）：

| TLA+ 模型 | 目标 Rust Crate | 必须守住的核心不变量 |
|---|---|---|
| `ClientConnWrites.tla` | `crates/ut-client-core` | 单调连接代数 `conn_gen`；断线重连写操作带同一 `client_op_id` 幂等重放，绝不双发、绝不因旧连接晚到回包覆盖新状态 |
| `DispatcherInbox.tla` | `crates/ut-hub` | 同一 `lane` 任一时刻至多 1 个活跃 `run`；运行中收到新消息合并入队或 `steer`，绝不丢唤醒信号、绝不并发双跑同一 `lane` |
| `ApprovalOutbox.tla` | `crates/ut-hub` | L2 外发必有唯一 `approval_id` 锁；飞书与多台客户端同时点击同一张卡只有一个 `decide` 生效；`awaiting_auth` 授权恢复后精确投递一次 |
| `TaskLifecycle.tla` | `crates/ut-hub` + `crates/ut-node` | `attempt` 单调递增，旧 `attempt` 晚到进度/结果一律丢弃；等看一眼时仅 `owner` 直接发消息可拒卡插话（主 Agent / 其他 Agent 消息排在用户回答之后，绝不代答）；`task_deps` DAG 解锁与 `review_state` 流转无死锁 |
| `AgyWarmLane.tla` | `crates/ut-node` | 预热/空闲会话复用与空闲回收（默认 1h）在有活跃轮次或等待点时绝不误杀进程 |
| `ImproveRollback.tla` | `crates/ut-hub` + `deploy/` | B 级调优回滚原子生效；`ut-deploy` 升级 15s 健康检查失败必退回上一已知好版本并投递一次 `ROLLBACK_FROM` 告警 |

---

## 6. 波次路线图（`R0`–`R7`）与本地多 Agent 并行派单矩阵

### 6.1 波次依赖 DAG

```mermaid
flowchart LR
    R0["R0 规约·13-Crate 骨架·6 项探针"] --> R1["R1 ut-protocol + ut-relay + 互测"]
    R1 --> R2["R2 ut-kb 联邦知识库 (零 Node/Python)"]
    R1 --> R3["R3 ut-client-core + ut-platform + Android/移动 MVP"]
    R3 --> R4["R4 ut-app 桌面 ADE 全量工作台"]
    R2 --> R5["R5 ut-node (ut-pty + 结构化适配器 + KB MCP)"]
    R1 --> R6a["R6a ut-hub 底座 (DB/Runner/Proxy/Tools/Approvals/Feishu)"]
    R6a --> R6b["R6b ut-hub 协同 (Link/API/Tasks/DAG/Rooms/Push)"]
    R6b --> R6c["R6c ut-hub 五环 (Memory/Ledgers/Lens/Timers/Improve/Backup)"]
    R4 --> R7["R7 ut-deploy 单二进制原地切换 · 7 天观察 · 删 TS 与 core/"]
    R5 --> R7
    R6c --> R7
```

### 6.2 本地多 Agent（`ut-dispatch` / `ut-worker`）并行无冲突派单表

所有 Worker 会话一律从 **`refactor/rust-v030`** 拉独立 worktree（`.ut-work/issue-<N>`，分支 `ut/issue-<N>`），PR 目标分支设为 **`--base refactor/rust-v030`**。根 `Cargo.toml` 已预建全部 13 个成员目录，**各线只改自己名下的 `crates/ut-*` 目录，天然零合并冲突**：

| 阶段 | 可同时并发的 Worker 线 | 独占写入目录范围 | 准出硬门槛 |
|---|---|---|---|
| **阶段 1（探针 + 协议地基）** | **Worker A**：`R1` 协议与中继<br>**Worker B**：`P-R1` & `P-R6` NSH 纯 Rust 桌面/Android 探针<br>**Worker C**：`P-R2` & `P-R4` & `P-R5` `ut-pty`/多模型/飞书探针 | Worker A：`crates/{ut-protocol,ut-relay,ut-interop-tests}`、`scripts/{arch-scan,stories-check}.ts`<br>Worker B：`crates/{ut-platform,ut-app}`<br>Worker C：`crates/{ut-node,ut-hub-runner,ut-hub-feishu}` | `R1` 通过 Rust↔TS Noise NK 双向字节互测、对齐 `protocol/snapshot.json`；`ut-relay` 单二进制可直接在测试端口替代 TS `relay/` |
| **阶段 2（`R1` 合入后四线齐发）** | **线 A（`R2`）**：联邦知识库<br>**线 B（`R3`）**：客户端核心 + Android MVP<br>**线 D（`R6a`）**：Hub 数据库/多模型 Runner/飞书/闸门 | 线 A：`crates/ut-kb`<br>线 B：`crates/{ut-client-core,ut-platform,ut-app}`<br>线 D：`crates/{ut-hub-db,ut-hub-runner,ut-hub-feishu,ut-hub}` | 线 A 原地读写现网结构 `kb.db` + 4 原生源 + 纯 Rust Office/PDF 提取全绿；线 B 过 `ClientConnWrites` + Android `embed-android` 真机连现网 Hub 可对话/批卡/收分享；线 D 原地打开 v9 `sbot.db` + 20 模型预设协议转换 + 飞书长连接与 `DispatcherInbox`/`ApprovalOutbox` 全绿 |
| **阶段 3（桌面 ADE + 节点 + Hub 协同）** | **线 B2（`R4`）**：桌面 ADE 全量工作台<br>**线 C（`R5`，`R2` 合入后启动）**：双通道 `ut-node`<br>**线 D2（`R6b` → `R6c`）**：Hub 任务/作战室/五环/排盘/备份 | 线 B2：`crates/{ut-client-core,ut-platform,ut-app}`<br>线 C：`crates/ut-node`<br>线 D2：`crates/{ut-hub-lens,ut-hub}` | `R4` `<DockArea>` 分屏 + `<Terminal>` 直连 `ut-pty` + `<Editor>`/`<DiffView>`/KB 3 栏/`<WebView>` 制品 + 截图 `⌘V` + 菜单栏常驻全通；`R5` 跑通 Claude/Codex/Pi/ACP + `ut-pty` 断线重连不丢输出 + `ut-node mcp`；`R6c` 五环账本、SVG+`resvg` 命盘图、`age` 备份恢复与 `TaskLifecycle`/`ImproveRollback` 全绿 |
| **阶段 4（`R7` 原地切换与清仓）** | 单线程串行收口（Pin 3 + 用户确认） | `deploy/`、`.github/workflows/`、清理旧 TS 目录与 `core/` | 副本库两次演练零差异 → `ut-deploy` 切预编译单二进制 → 线上跑稳 7 天 → 用户拍板删 `protocol/ relay/ kb/ node/ hub/ executors/ clients/ core/` 及 `package*.json`，`refactor/rust-v030` 合入 `main` |

---

## 7. R0 六项必过探针清单（`P-R1`–`P-R6`）

在正式铺开对应大波次前，对应 Worker 先在各自 crate 内用最小可运行测试/示例完成以下 6 项实证，并把实测数字回填至 [`docs/tech/log.md`](log.md)：

| 探针 | 验证点 | 数字门槛 | 保底退路 |
|---|---|---|---|
| **P-R1** | `longbridge/nsh` 纯 Rust 桌面 + `Headless` 测试 | `nsh_testing::Headless` 跑通；macOS `.app` 冷启 ≤ 250 ms、空载内存 ≤ 45 MB；实测 `<DockArea>`（显式 id）、`<Terminal>`、流式中文 `<TextView>`、`<DiffView>`、`<WebView>` 制品预览、截图 `⌘V` 粘贴与 `rfd` 选目录 | 若某平台 `<DockArea>` 遇边缘渲染小问题，暂以 `<SplitView>` + `<Tabs>` 组合兜底 |
| **P-R2** | `ut-node` 内置 `ut-pty` + Claude 无 Node 适配器 | `portable-pty` 持久会话支持客户端断开重连回放最近 64 KiB 屏幕缓冲并响应 OSC 7501；实测对比 `claude -p --input-format stream-json` 与 `claude-agent-acp` 的插话、权限回调与 MCP 挂载延迟，彻底脱离 Node SDK | 若直调 `stream-json` 某字段随 CLI 小版本微调，自动回退同二进制下的 `claude-agent-acp` |
| **P-R3** | `ut-protocol` 双向互操作 + `rusqlite` 原地开库 | Rust ↔ TS 双向 Noise NK 握手、64 KiB 分片与重放拦截字节级 100% 互通；`rusqlite(bundled)` 单写+只读池并发压测零 `SQLITE_BUSY`，原地打开 v9 `sbot.db` 与 `kb.db` 跑通 `trigram` 与 `cjkTokenize` 检索 | **硬门槛，不设退路** |
| **P-R4** | `ut-hub-runner` 全协议流式 + 上下文三件套 | 原生 Rust 跑通 Anthropic / OpenAI (Chat+Responses) / Gemini / Ollama（空 Key）流式对话、工具调用、多 Key 故障轮转、换模型剥 thinking、读写既有 Pi JSONL、MCP 三档压缩与 Active Image Manager 批量淘汰 | 针对非标兼容网关补齐 SSE 容错解析器 |
| **P-R5** | `ut-hub-feishu` 原生 Protobuf WS + CardKit | `prost` 解码 `pbbp2.Frame` + `tokio-tungstenite` 稳定保活、3 秒内回帧 ack、`im.message.receive_v1` 与 `card.action.trigger` 正常处理、CardKit 1.3 次/秒限频流式更新与 `system_busy` 自动重连，日志 0 密钥泄露 | 调整重连退避与限流参数（不退回 Node SDK） |
| **P-R6** | 全平台硬件/系统密钥库 + Android `embed-android` | macOS Keychain、Windows DPAPI、Linux SecretService、Android Keystore Ed25519 签验全绿（明文后端直接拒绝）；`embed-android` 保持原 `applicationId` 打出 `arm64` APK，跑通 `ACTION_SEND` 系统分享接收与 FCM/扫码壳层 | 已直接采用 `embed-android` 标准 Gradle 宿主，无额外阻塞风险 |
