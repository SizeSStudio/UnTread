## 附1 已拍板的决策

| 问题 | 结论 |
|---|---|
| 老婆和朋友私聊的回复策略 | 承诺检测通过就自动回，其余审批（§底3.4）；原来的数字上限 2026-11-26 去掉 |
| 各档用什么模型 | 留好配置；2026-11-17 定四档：chat opus、work sonnet、light haiku、expert opus（§办2.1） |
| 私人内容和工作飞书 | 私人内容（`self/`、命盘、出生信息、生活）不进工作飞书、群和工作台；我的飞书私聊和客户端可以（§读5.1、§触6.1）。原来写的「出现在工作飞书里可以接受」作废 |
| harness | 干活交给节点上现成的 agent：Claude Code（Agent SDK）、Codex（app-server）、pi（RPC）走官方接口，别的走 ACP，客户端 acpx（2026-11-26，§办3.2）；lens 和迁完之前的 worker 用 Claude Agent SDK；对话角色用 pi（P0 对比后定）；我们的工具和闸门写成与 harness 无关的一层（§办1.1） |
| 群里要不要自动回 | 按群开关，默认全部审批 |
| 搜索 | 优先用模型自带的；兜底工具在 P0 准备好 |
| 飞书群 | 默认 `always`，以 user 身份轮询读取；敏感群和外部群默认关闭或只出摘要；首次启用时过一遍群列表（§触2.5） |
| 以 user 身份读消息会不会变已读 | 不会（已确认） |
| 可视化配置 | 控制台，M3 起做；之前用卡片和直接改文件 |
| 审批 | 非阻塞：提交式 + 挂起式 + 看一眼（§底3.2）。节点 agent 按自己的权限设置跑，来问转看一眼卡（2026-11-26，§办3.3） |
| 凭证 | SStudioBot 的密钥只在主（LLM 代理，主用单独账号），不进 agent 环境；节点 agent 用节点自己的登录（2026-11-26，§办3.2） |
| 第一性原理（v0.24） | 陪我修自己、离苦得乐的伙伴，只为我一个人。办 → 读 → 参 → 觉 → 改：办事是基本功和起点，读懂我从几种来源主动看，几种看法互参，最好是我自己先看见。看可以主动，说要克制；会淡、能放下（§0） |
| 互参、他人原话、苦事三态、身体档案（v0.25） | 互参从 `readings` 拆出独立建账 `crosschecks`（可选视角槽位、不设必填、冻结提示词版本，§参2）；现阶段不做反依赖监控（§0.5）；别人说的话算读懂我的来源（复盘对照 + 重要的人审批卡旁可附原话对照，不改闸门；亲友私聊暂只聚合普通功能不做深度分析，§读6）；苦事分三态（在推进 / 先搁着 `paused` / 了结放下，§寸5）；身体归 `self/` 同级隔离，做可选底图 + 体检跨年守护，不单设身体专卦、随例行可参中医与五行阴阳（§读5.2） |
| 陪伴的定位 | 红尘里修：修行在整个生活里，办事是信息来源也是道场。两条主轴是月、周、日的前瞻和顺着时间线的回溯，首尾相接成类 RSI 的循环（§觉1） |
| 退后 | 成长的刻度是我自己先看见的比例，只当镜子不当 KPI；习气我连续 3 次自己先看见就"送一程"，不再主动提；熟了以后复盘有时先让我回忆（§寸3） |
| agent 自己的 RSI | 信号来自我的行为和原话；改动分四级（自动 / 提案 + 回放 + 我批 / PR / 永不），只能让它办得更好，不能让它权限更大（§进2）。风格笔记和范例库定为 A 级自动生效：范例本来多是和 AI 对话调出来的，学的是调教后的倾向；体检节奏按信号量动态触发。2026-11-26：C 级由体检写进卡，我批了派节点 agent 开 PR；和我说过的对不上先挂起、复盘问；学到的都摆进看、每条能否决；被拒的不设期限、有新证据可再提一次；体检不设最短间隔、有待批卡也照跑（§进2.4、§进3） |
| 前瞻的分寸 | 建议不是安排；月、周各不超过 3 条，日 1 条；先问我的意图再给；镜头的日、周、月例行看法默认开，能在 `jobs.yaml` 关（§觉2） |
| 玄学的位置 | 佛学是 agent 的立场；八字、紫微、六爻是镜头，当作一种看法，结合生活来感受，不做对错打分 |
| 复盘的方式 | 事的层面给事实初稿；心的层面先问再给，引导我补充信息和看法。我自己说出来的分量最重 |
| 镜头来源 | 紫微用现有 skill；六爻以 zhouyi-qigua.pages.dev 为准，单独开 thread 做 skill；八字后续再定 |
| 部署 | 同一时间一个主，Linux、Mac、Windows 都能当；别的机器作为节点主动连主，设备密钥配对；不设并发和时长上限；systemd、自动上线、沙箱是 Linux 上的可选件；重构建派给 Mac 节点或 CI（2026-11-26 改，§办3.1、§底1.3） |
| 知识库 | llm-wiki 三层：raw 放 rustfs，wiki 就是 agent-home，schema 在 AGENTS.md；检索用 FTS5，不上向量库（§读1.5） |
| 预算 | 只告警，不停（2026-11-26）；改进的回放评测也一样（§进3.3）。令牌无效、越档回 403，不用 429（429 会让 CLI 重试约 3 分钟，§办2.2） |
| 客户端 | App，不做网页端：Expo（RN + RN Web）出安卓，Electron 出 Mac、Windows，一套界面，像同类；具体组件动手时再定。首页是和它的对话，顶上一条「等你 N」；分区按五环加对话。客户端开着时按在场推，在看就不推（2026-11-27，§触6.1、§触6.3、§触1.1） |
| 派活的细节 | 同一仓库已有任务在跑才开 worktree，我点了才清；PR 的 CI 红了叫醒同一个 session 接着修，评论只认我的，不设次数上限；额度用完到点自动接着跑（2026-11-27，§办3.4） |
| 连接和设备 | 客户端和节点都经端到端加密的中继连主（Noise NK，二维码当信任锚，照 Paseo），不靠 tailnet；配对过的设备和我同权、不过期，在主上删；节点的角色是 `node`，批不了审批；权限尽可能大，除非我否决；agent 做的 HTML 原定系统浏览器看，2026-12-06 改：桌面端允许应用内独立隔离协议 `ut-artifact://` 渲染 HTML 制品与内嵌 Widget（见下行 v0.27 D14），安卓在 App 里单独一页用 WebView 看并能批注（§触6.4「看文件」），浏览器留作第二条路；手机通知直接发 FCM（不经 Expo），私人的只说一句；飞书是一个渠道，最要紧的是从它收信息（2026-11-27，§触6.7、§触6.6、§触6.10） |
| v0.27 方向修订（2026-12-06 我定） | 守住 §0 第一性原理（单一成长陪伴主 agent + `self/` 隐私与 L2 审批底线），放开三条过窄限制：① **工作域多 Agent 作战室 + Task DAG**（`rooms`、`task_deps`、`parent_id`、`review_state`、`watch_json`，严格限定 `work` 域不触碰 `self/`，§办1.6、§办3.4）；② **应用内隔离 HTML 制品与内嵌生成式组件（D14 修订）**（Electron 独立 `ut-artifact://` 协议，无 preload/IPC，默认开启外网供 CDN 图表/图片/API 使用且支持按件一键切换离线沙箱，主壳 Markdown/diff 仍严格禁止原始 HTML 与远程图片；安卓端单独一页 WebView 查看并支持批注，§触6.3、§触6.4、§触6.8）；③ **看板与 Plan DAG 视图**（事项 `board_stage` 看板、任务看板与 Plan DAG 依赖图、KB 主张治理看板 `kb-board`，并配套全局检索、只读工作区浏览、独立 `logs.sqlite` 排障诊断、MCP 连通探测与上下文压缩，§触6.1） |
| v0.30 全栈 Rust + NSH 原生客户端与 ADE 精炼（2026-12-08 我定） | 在独立分支 `refactor/rust-v030` 启动全栈纯 Rust 重写（13-Crate Workspace 覆盖 `protocol/relay/kb/node/hub/clients`，零 Node/Python 尾巴，原地打开 v9 `sbot.db` 与 `kb.db` 零数据重建，总规约 `tech/12-rust-migration.md`）：① **客户端统一为 `longbridge/nsh` 纯 Rust 模式**（`--template rust`，零 QuickJS VM；桌面原生 + 安卓 `embed-android` 薄壳保同包名覆盖升级与系统分享/FCM/Keystore），支持 **Calm 陪伴态 ↔ ADE 工程态**（`⌘⇧A`，`<DockArea>` 自由分屏停靠 `<Terminal>`/`<Editor>`/`<DiffView>`/KB 3 栏/`<WebView>`）；② **卸下旧 DOM 沙箱仪式**（纯 Rust 主壳无 DOM/JS，撤除 `ut-artifact://` 双协议暂存、主壳禁图片/HTML、逐件离线 CSP、27 样本 `--selftest` 与常规 `https://` 外链每次弹窗确认；Linux `sbot-w`/`bwrap` 退为纯可选运维项；三条真底线严守不动）；③ **`ut-node` 原生双通道**（内置 `ut-pty` 持久终端池 + 结构化适配器，否掉 `herdr-core` 硬依赖）；④ **吸收 Alma 实战能力与十大工程护栏 `G1`–`G10`**（`Project→主线程→子任务` 树、多目录 Workspace 与智能链接路由、MCP 三档压缩 + Active Image Manager 批量淘汰 + 多 Key 轮转、按 Tab 显式授权 Chrome Browser Relay、溯源 Skill 提炼、流式 CJK Markdown 闭合修复、纯 Rust SVG+`resvg` 跨端盘面卡、`hub_id` 防脑裂、VPS 零编译签名单二进制部署）；⑤ **同日补充**：TS 冻结、Rust 重来只保数据兼容（R7 重新配对）、复用优先写胶水（`tech/12-rust-migration.md` §0）、放宽再次确认（远程图片/制品联网外带风险知情接受） |
| v0.30 第二轮（2026-12-08 我定） | 见 `tech/12-rust-migration.md` §0 D4–D16：一个界面解决干活；UT 不跑模型循环、不做多 Key 轮转，角色→agent；nsh 自写客户端；主 agent 席位在节点（Mac 优先、VPS 兜底），默认 agy（合规 agy-acp），Claude Code 兜底并由 agy 回来复核；桌面先行、安卓先做派单交流；直接原地切换；`sbot`→`ut`；飞书交互重做；只带文件、`ut.db` 空库；轻活模型 init 时由 Opus 和 Neon 裁判比测；开工前 Fable 终审；终审后补 D18 节点不做账号隔离（兜底期底线 2、3 靠模型自觉，知情接受）、D19 VPS 兜底也接正常干活、D20 S1 不拆并收 agy 回归样例；D21 节点上的 agent 一律最宽模式（turbo、dangerously-skip-permissions、bypassPermissions），权限询问自动允许 |

### 仍然未决
- 月前瞻按公历月还是节气月：先做成 `config/self.yaml` 里的一个选项。
- §进2 的信号定义（D 级）：worker 那一行怎么对应节点 agent；我改事件级别和归属（§读2.7）、改人物关系（§读4.8）算不算信号。
- 改进机制的两条 D 级（2026-11-27 先不定）：C 级的 PR 上卡前，另找一家 agent 只读审一遍（Cindy 的 `/review`、Paseo 的互审）；我说「把这次学下来」时从这个任务提炼一个 skill，走 B 级提案卡（Cindy 的 `/learn`）。
- 渠道插件：飞书抽成插件，接口另起一批（§触6.6）。
- §读4 因缘的后续：dream / 分拣从对话里顺手记关系（推测，等我认）；周复盘里带一段因缘；AGENTS.md 里约定人物页互相用 `[[people/…]]` 链接（AGENTS.md 是我改的）；数据大了以后改成增量构建。

### 否掉的方案
一行一条，方案 → 为什么否，谁定的，日期。

- 自写主 agent 循环 `ut-hub-runner`（`genai`、LLM 代理、多 Key 轮转、Active Image Manager、MCP 三档压缩、四档模型）→ 主 agent 没有手是「干活差」的根因，改为角色直接指定 agent；我定，2026-12-08
- 界面建在 Paseo 上 / fork T3 Code → 我想自己用 nsh 写；我定，2026-12-08
- 原地打开 v9 `sbot.db` / 一次性导入器 → 只带文件、空库起步；我定，2026-12-08
- 先在副本和测试机器人上试用再切 → 直接原地切；我定，2026-12-08
- 飞书收事件用 `lark-cli event consume` → `tech/log.md` 实测：应用已有长连接时拒绝启动、CardKit 约 2.9 秒；2026-12-08

- 把 `herdr` / `herdr-core` 作为 `ut-node` 核心强依赖 → 2026-10 上游分裂为停更 TUI（`v0.9.5`）与早期 `herdr-core`（`0.1.23`），协议断代且存在 macOS EOF 掉端 `#557`、Windows 句柄泄漏 `#556` 及靠猜转录/屏抓导致假“等你”提醒，改由 `ut-node` 内置 ~700 行 `ut-pty` + 结构化适配器；深度调研后定，2026-12-08
- NSH Mixed 模式（TSX + Rust）或只用 Rust 重写客户端、后端留 TS → 选全栈纯 Rust + NSH `--template rust`（零 QuickJS VM、全编译期类型检查、26MB 级空载，还能直接链 `rfd` 等原生库绕开沙箱缺口）；我定，2026-12-08
- 在 VPS 上跑 `cargo build` 自动部署 → 2–6G 内存机器编 Rust 必吃满内存冲击线上 `ut-hub`，改为 CI 预编译签名单二进制 + `ut-deploy` 秒级原子切换；2026-12-08
- 首期跟进 Alma 的 Remote Screen 远程桌面推流与 Activity Recorder 全天候屏幕录制 → WebRTC 推流重且后台录屏极易把密码框/私密页面打进记忆库，违背隐私克制原则；2026-12-08
- 紧急推送要回执 → 安卓在后台时回执本身不可靠，FlClash 一断 FCM 也会静默丢；紧急类每次 FCM 和飞书一起发；我定，2026-11-27
- VPS 默认并发 1～2、按内存准入 → 我没说过要限并发；每个 worker 自己的内存上限已经防住拖垮整机；我定，2026-11-27
- 远端节点走主的 LLM 代理 → 要配一整套隧道；节点用自己的登录和额度；我定，2026-11-27
- 收窄定时 run 的工具 → 定时和我亲手发拿到一样的工具，§读5.1 的禁区照旧；代价记进 §底3.8；我定，2026-11-27
- 做网页端、复用 443 加 Web 代替自建中继和 App → App 不做网页端，端到端加密中继另做；我定，2026-11-27（第 6 批）
- 砍范围 → 多 agent、主可移植、客户端都是我定的（第 4、6 批），先后在技术设计里排；2026-11-27 评审
- 去掉 `sbot-h` 的 sudo → 完整 sudo 是我放开的（v0.14 worker 默认上宿主机，2026-11-18），残余风险写进 §底3.8；2026-11-27 评审
- 三条主线合成一条 → thread 各自独立、状态共享是我定的（§触6.5，第 6 批）；2026-11-27 评审
- 恢复配对确认码 → 我不要确认码；我定（第 7 批），2026-11-27 评审又提过
- 一律开 worktree → 同一仓库已有任务在跑才开是我定的（§办3.4，第 6 批）；2026-11-27 评审
- 通用两段式 run → 被 D4（不收窄定时 run 的工具）和 R1（来源标签）取代；2026-11-27 评审
- 尾窗打码状态机 → 被 R6（按批在行或空白边界整段打码）取代；2026-11-27 评审
- 新建执行账号 → 被 R5（复用 `sbot-w`，插件各自出网）取代；2026-11-27 评审
- 自由 Markdown 页面加行级日期、出处语法 → 被 Y5（逐条存 SQLite）取代；2026-11-27 评审
- Web 先、Tauri 壳 → 改成 App，不做网页端（v0.26 第 6 批）；我定，2026-11-27
- 经 Expo 推安卓通知 → Expo 也转给 FCM，多一家还要交出 Firebase 密钥，直接发 FCM；我定，2026-11-27
- 被拒的提案 8 周内不再提 → 不设期限，有新证据可再提一次（§进3.3）；我定，2026-11-26
- 有待批的卡就不跑体检 → 照跑，新发现并进已有的卡（§进3.3）；我定，2026-11-26
- 回放评测单独上限、到了就停 → 只记账告警（§办3.5 限5）；我定，2026-11-26

## 附4 参考
- T3 Code 远程访问（§触6.7 的设备配对参考）：github.com/pingdotgg/t3code，`docs/user/remote-access.md`
- 六爻：zhouyi-qigua.pages.dev（之后单独做 skill 时以它为准）
- **《Building always-on agents》**（claude.com，William Hu）：五件套（收件箱、定时器、记忆、权限、发件箱）；run 周期；定时器只往收件箱里投事件；"只存查不回来的东西"；凭证代理；defer 加卡片审批；先安静、再争取注意力。§底1、§办2.2、§底3.2、§读1、§底4、§寸2 都按这篇文章调整过。
- Claude Agent SDK 文档：permissions（评估顺序、`dontAsk`、allowedTools 和 canUseTool 的关系）、hooks（`onFailure`、超时、`defer`、PostCompact）、TypeScript Options（`env`、`tools`、`settingSources`、`sandbox`）。
- **pi**（badlogic/pi-mono → earendil-works/pi）：极简 agent harness，内置只有 read / write / edit / bash，没有 MCP 和权限系统；`createAgentSession` 可以嵌进 Node 进程；扩展事件 `tool_call`（可拦截）、`context`、`before_agent_start`、`session_before_compact`；会话是带分支的 JSONL；支持 Agent Skills；多厂商。§办1.1 第一代 TS 对话角色用它；v0.30 由 `ut-hub-runner` 原生 Rust 循环取代并兼容其 JSONL 会话格式。
- **LayerFS**（Ephemeral-AI-Lab/layerfs）：候选思路是 worker 每次写操作一个 checkpoint（影子分支），以及 dream 在分支上整理再合并；还没写进正文，也不引入依赖。
- OpenClaw / NanoClaw / nanobot / Hermes Agent：见 v0.6 附录。OpenClaw 用 acpx 接外部 harness，`openclaw mcp serve` 把自己的工具给 Claude Code、Codex 用，是 §办3.2 反向开放的参考。
- **ACP**（Agent Client Protocol）：JSON-RPC，agent 一般作为子进程走 stdio。`session/new`、`session/prompt`、`session/cancel`、`session/load`（可选）、`session/request_permission`；没有轮中插话。适配：`claude-agent-acp`、`codex-acp`、`pi-acp`。§办3。
- **acpx**（openclaw/acpx，npm `acpx`，MIT，alpha）：无界面的 ACP 客户端；第一代 TS 节点用它接 ACP，v0.30 `ut-node` 改用纯 Rust stdio JSON-RPC 原生实现。
- **Paseo**（getpaseo/paseo，Apache-2.0，2026-11 是 0.17）：每台机器一个 daemon 管 agent，手机、桌面、网页连进来。Claude 走 Agent SDK、Codex 走 app-server、pi 走 RPC，其余走 ACP（`packages/server/src/server/agent/providers/`）。借了：等权限时发消息先拒掉请求（`docs/glossary.md` Steer）、空闲释放进程留 session（`docs/agent-lifecycle.md`）、ACP 续接的三档。没借：每台机器一个独立 daemon（和"一个主"不合）；推送先经 Expo 再到 FCM（我们直接发 FCM，少一家，§触6.3）。第 7 批借了它的中继：Noise NK、二维码当信任锚、配对信息放在 `#` 后（§触6.7）。客户端的排队条和按在场推，§触6 重做时借了（§触6.5、§触1.1）。
- **《Agent 工作台产品设计与系统架构调研》**（微信公众号，2026-11，mp.weixin.qq.com/s/Z2lq1l7mU4-UkPTO7m3-OA）：拆了 Orca、T3 Code、Cindy、Paseo、Herdr。借了：按在场推（Paseo、Orca）；等你按该谁动排（Herdr）；适配器报能力、不认名字（T3 Code）；每家一个翻译层（Cindy）；折起来的输出不推流（T3 Code）；交接由代码按预算拼（T3 Code、Cindy）；看一眼只认人答（Herdr）；卡上显示全（Cindy）；协议只加不减、CI 拦破坏性改动（Paseo、Herdr）；升级先排空（Herdr、Orca）；CI 红了叫醒接着修（T3 Code）；额度到点续跑（Cindy）；端到端加密中继（Paseo，第 7 批）。没借：首页放 agent 列表；新任务默认全自主（节点 agent 照自己的设置）；隧道（T3 Code，TLS 在 Cloudflare 边缘终止）；无人值守修复的次数上限；从工单、Slack、群里接活。§触6、§办3。
- T3 Code：thread / delegate / task notification / queue 的交互模型。
- **graphify**：把代码和资料建成知识图谱。借了这几条：边分 EXTRACTED / INFERRED，路径取最弱一跳；只用代码构建；邻居、最短路径、解释三种查询；社区自动分、不靠模型命名；名字有歧义就拒绝并列候选。§读4 按它设计，没有引入依赖。
- **HappyClaw**（riba2534/happyclaw）：技术栈和场景跟我们最接近，不 fork，只借设计：
  - `src/group-queue.ts`：会话串行和合批
  - `src/channel-reliability-store.ts`：收件箱和发件箱
  - `src/feishu.ts`：话题映射、撤回
  - `src/automation-*.ts`：定时任务语义
  - `subagent_checkpoints`：断点恢复
- **Eta**（0xfe-project/eta，v0.27 参考）：不引入依赖，借鉴工程实践与交互形态：迁移冻结门禁（`scripts/check-migrations-frozen.sh`）、升级/迁移前 `VACUUM INTO` 自动快照与 WAL 静默回滚标记、独立 `logs.sqlite` 排障诊断与事件循环脉冲检测、一键脱敏诊断包与 MCP 连通性探针、确定性上下文压缩与会话记录修复、工作域任务 DAG 看板、以及应用内 HTML 制品/组件预览。
- **`longbridge/nsh`（Native Shell）**（github.com/longbridge/nsh，Apache-2.0，v0.8.1，v0.30 客户端底座）：跨 macOS（AppKit）、Windows（Win32）、Linux（GTK4）、Android（Android Views / `embed-android`）、iOS（UIKit）的原生物理渲染壳。采用其 `--template rust` 纯 Rust 模式（零 QuickJS VM），直接使用 `nsh_base::{dock_area, terminal, editor, diff_view, text_view}`、`nsh_core::webview`、`nsh_updater` 与 `nsh_testing::Headless`；锁死经验证的 Git SHA 并用 `ut-platform` 的 `rfd` 等原生 crate 补齐目录选择器等桌面能力（`tech/12-rust-migration.md` G5–G7）。
- **Alma**（alma.now，`yetone/alma-releases` `v0.4.1898` / `android-v7.24`，v0.30 产品与工程参考）：不引入依赖，拆解吸收其主 Agent + ADE 协同设计（`Project→主线程→子任务` 折叠树、多目录 Workspace 与代码行号/预览智能链接路由、MCP `exact/compact/passthrough` 三档压缩、Active Image Manager 批量淘汰保 Prefix Cache、单端点多 Key 故障轮转、按 Tab 显式授权 Chrome Browser Relay、Skill 提炼），同时吸取其集成 `herdr-core` 的踩坑教训定下 `INV-A1`–`INV-A6` 六条防坑不变量（`tech/12-rust-migration.md` §2）。
