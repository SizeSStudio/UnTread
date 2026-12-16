# 重写施工记录

按 [12-rust-migration.md](12-rust-migration.md)（v0.30 全栈 Rust 重来，集成分支 `refactor/rust-v030`）与历史 [09-waves.md](09-waves.md) 推进的状态。额度用完或换本地 Agent 接手时，直接从「断点」接着做。

## 断点

- **记忆、KB 与纠正复盘（2026-12-16，12 §4.3、§9.3）**。`ut.db` 迁移 14，原生 KB schema v2。旧 agent 更新既有记忆页前需先读并回传 `expected_content_hash`。KB 来源版本在升级时按当时的文档绑定，历史归因无法事后还原。S28 用明确纠正句式归并，不推断语义近似；回归见 `v030/regression/README.md`。

- **S2 安卓客户端首版真机跑通（12-14，`feat/v030-android-client`，`12 §5.2`，`longbridge/nsh v0.8.1` / `98b97b1`）**：
  - 纯 Rust 打包 `UnTread.apk`（`arm64-v8a`，`21 MB`，`targetSdk=35`，`allowBackup=false`，APK v2+v3 验签通过，脚本 `scripts/build-android-v030.sh`，无需 Gradle）；`ut-client` 补齐 JNI `AndroidKeyStore`（AES-256-GCM 硬件主钥封装 Ed25519 设备私钥，磁盘零明文）、`Context.getFilesDir()` 应用私域存储与 `ACTION_VIEW` 外链拉起；`ut-app` 新增单列触控壳 `mobile.rs`（底部四页签 `今日 / 项目 / 主对话 / 连接`、`safe_area()` 边到边避让、Android Back 返回栈、全屏 `活页` 核对/改稿/一键发出、窄屏 `今日` 看板与输入栏折行适配）。
  - 真机实测（`arm64-v8a`，Android 17 / API 37，`1272×2768`，经回环转发连本机活跃 `ut-hub`）：首启、全屏 `活页`、四页签切换、项目档案与线程页、配对写入 `AndroidKeyStore`、`am force-stop` 冷重启自动解封私钥并 Noise NK + Ed25519 重连同步全部通过，logcat 0 崩溃 0 JNI 异常。实机截图当场查出并修掉 7 处窄屏体验问题（`主对话`/线程自动弹软键盘遮挡、`今日` 副标题与「分类队列」右侧裁切、全屏 `活页` 底栏与席位徽章溢出、项目档案与线程页输入胶囊/子顶栏/待处理条挤压、以及档案页直点 `连接` 页签未退出项目路由）。
  - 自动化门禁：`ut-client --lib` 171/171、`ut-protocol --lib` 54/54、`ut-app --lib` 7/7（含 `mobile::tests` 390×844）、`ut-app --test headless_flows` 55/55（含 `Os::Android` 手机壳流）、`cargo clippy --workspace --all-targets -- -D warnings` 0 警告、`leak-guard.sh` clean。
  - **S2b 仍待补**：FCM 推送唤醒、系统分享 `ACTION_SEND` 接收器，以及脱离 ADB 转发后的公网/局域网 `ut-relay` 地址配置。
- **分拣一直跑不起来（12-10，Mac 线上库只读 + 真 claude-agent-acp 0.115.1 单独跑）**：线上 `probes_json` 两个 agent 都不通（claude `session/new` 60 s 超时、agy 探针轮 30 s 超时），主只在连上时收探针，之后再没更新。真适配器按轻活起（`settingSources: []`）不带供应商环境：0.4 s 回 `Authentication required`；带上 Claude 设置 `env` 段里的 `ANTHROPIC_*`：6.9 s 回 OK（~3.5k 缓存写入、4 输出 token）；完整模式探针 8–10 s 通过。改为节点只给 claude-agent-acp 传供应商键、探针按轻活模式测、轮时限 30→90 s、没通的按 30 s→5 min 退避重测并上报，主按 agent 合并 `Probes`（`v030/node.md`）。
- **飞书真机全链路第一轮（12-10，`ef226276`，Mac 空 UT_HOME + 真 agy 节点，TS 主停约 22 分钟）**：
  - 私聊进 `console:main`、agy 回答、CardKit 流式卡（14 次更新、10 次合并、0 限流）都通了。
  - 发现五处，修复中：
    - F1：#385 之后首轮仍在 22 s 被判 `node_dropped_run` 重跑，用户首条等了约 32 s。
    - F2：agy run 没标 `native_tools_open`。
    - F3：空库上 `untread.send` 解析不到任何人（`names` 无 person、不读 `people.yaml` 的 owner），agy 试了 15 次、花了 230 s。
    - F4：没有「处理中」表情回应。
    - F5：agy 把工具叫成 `untread.x` 时失败。
  - D25 记下：agy 用用户自己的 profile，`lark-cli --as user` 不拦。
  - 另外，影子模式 dry-run 因 BSD `sed` 不认 `\s` 误起成 live，和 TS 主同连飞书约 1–2 s（已告知用户），之后每次起前校验 `mode`。
- **「整体反应有点慢」（12-10，Mac 真 agy 1.5.25 单独跑 + 线上库只读）**：线上暖会话首个输出 5.5–5.7 s，冷会话 13.1–13.6 s；主排队 4 ms。agy 起进程+`initialize` 52–64 ms，`session/new` 1.82–2.08 s（`session/load` 1.76 s）；挂一个 MCP 时 `session/new` 后立刻发的首轮首个 token 3.9–16.9 s（n=9，中位 5.7 s），先空 12–20 s 再发 3.0–4.5 s（n=7），不挂 MCP 3.5–4.2 s，暖会话 3.0–4.8 s：冷会话多出 ~2 s 会话 + agy 的 MCP 预热 0–13 s，其余是模型。线上第 4 轮（发件箱「已发出」）在前一轮结束 1 ms 后起，主按 15 s 前的心跳当会话还忙，新开会话（attempt 3→4）；已改为 `TurnEnded` 当场标空闲（#392），发件箱进度改只记一笔不起 run（#391）。`fake-acp` 下 `session_ms` 152 ms 几乎全是 `drain_idle` 的 150 ms 静默窗。
- **主 lane 预热（12-10，#392 遗留 1）**：主起来、节点（重）连、授席位后，席位节点没有 `console:main` 的会话就先开一个（`NodeCmd::WarmSession`，无 run；令牌只能列工具，run 绑上即作废）。`fake-acp` 开会话 1.5 s 时：冷首轮（预热失败退回原路）1769 ms，预热后首轮 91 ms，节点重启后首轮 89 ms，都不在轮内开会话；首条消息撞上没开完的预热时等它（排队 4197 ms ≈ 剩余开会话时间）并复用，只开一个会话。真 agy 的收益（省 ~2 s `session/new` + 0–13 s MCP 预热）待真机。
- **agy 探针每次 90 s 超时（12-10，Mac 真 agy 1.5.25，throwaway launchd 任务 + 终端对照）**：同一份二进制同一个探针，终端里 9–12 s 通过，launchd 下 3/3 超时；仿主线（`mode=auto` + D21 + 自动放行）launchd 下也 60 s 超时，所以不是探针和真实轮次的差别。agy 的 goroutine 卡在 `customizations.collectSkills` 的 `ReadDir`；launchd 下 `ls` 档案里指进 `~/Documents` 的 5 个技能软链目标，每个都超过 8 s（其余 0 s），终端里 0.002 s。agy 日志：14:58 起每个会话都没列出斜杠命令，标题那次生成之后就停了；之前的主线 run（14:03–14:19）都列了。线上库 14:05 之后没有主线 run。结论：launchd 下的节点读不了 `~/Documents`（很可能是 TCC，ad-hoc 签名重编译后要重新授权），探针失败是对的。修复：agy 一轮没出声就超时时，原因里补上「没列出斜杠命令」和节点 3 s 内打不开的软链；launchd 真机复测，原因列出的正好是这 5 个链接。

- **Antigravity 复盘（12-09）**：12-07～12-09 的 agy 用法盘点后改了 12：D24 切换时 KB 接受停摆（§9.3 第 8 步写清存档和 `untread-kb` 只读）；§4.3 agy 规则落点按实际加载位置（作者机器无 `~/.gemini/GEMINI.md`），`untread` MCP 只加不改；P2 补验 agy 自带编排、浏览器、技能在 ACP 下是否可用；回归样例补三类；决定清单切换前拷进对应项目；§10 加借鉴候选。完整报告只在本机。
- **[v0.30 · `refactor/rust-v030` · 2026-12-08]**：两轮评审 + 逐题拍板后，`12-rust-migration.md` 按 §0 的 D1–D16 从头重写（替代 #332），Fable 终审已过（D18–D20）。
  - **S0 已合**：13 crate 合成 6 个（#335）；P4 中继（#336）。
  - **探针 P4（中继 · `snow =0.10.3` Noise NK + `tokio-tungstenite =0.30.0`）全过**：本机回环实测（`--release`）握手 p50 `0.53 ms`（p95 `0.60 ms`，n=50）、1 MiB 往返 p50 `9.64 ms`（p95 `17.25 ms`，n=20）；>1 MiB 分片双向收发、重复与过旧序号重放拦截、密文/头部篡改拦截与双端配对上限全部通过。
  - **探针 P1（桌面 · `longbridge/nsh` `v0.8.1` / `98b97b1` + `pulldown-cmark =0.13.6` + `rfd =0.18.0`）通过**：Mac arm64 `--release`（20 MB stripped）冷启中位 `102.4 ms`（5 次 `100.9–103.8 ms`，门槛 ≤ 250 ms）；空载 `phys_footprint` `40 MB`（峰值 `40 MB`，门槛 ≤ 45 MB；`ps rss` `128.8 MiB` 含系统共享框架，`syntect` 占私有堆 26 MB）；`Headless` 7 条流绿（流式中文/未闭合围栏、线程切换、多行输入提交、DiffView、⌘V 截图粘贴、IME `composing` 保护、macOS 托盘）；实机流式中文刷新无闪烁，`DockArea`/`DiffView`/`set_tray`/`rfd` 均跑通，未触发 §8 退路。
  - **P2 agy-acp（Rust，`crates/ut-node`，12-08，Mac，agy 1.5.25 / claude-agent-acp 0.115.1 on Node 25.8.1 / `agent-client-protocol` =5.7.0）**：实测 25/25 过。数字：agy 起进程+`initialize` 53–73 ms，`session/new` 2.75–3.3 s，首个 token 6.6–9.8 s（首个活动 4.5–4.7 s），插话生效 17.6 s（带工具的轮，落在下一步；无工具的纯生成轮约 58 s，等这一步生成完才接），取消 71–78 ms 收轮，新进程 `session/resume` 2.7–3.4 s、`session/load` 2.7–2.8 s，`/compact` 22.5 s；claude 起进程 0.26–0.42 s，`session/new` 0.53–0.93 s，交接轮 24.8–27.6 s。结论：插话时 agy 立刻对原 `session/prompt` 回 `end_turn`，这一轮改挂在插话那条请求上，轮结束要等所有 prompt 请求都回；agy 不认 `session/compact`（-32601），改发 `/compact` 斜杠命令，但压完 `usage_update.used` 没降，压缩效果没验证到；人设走 `_meta.antigravity.systemPrompt.append`（普通 `_meta.systemPrompt` 会被静默忽略）；agy 最宽档 = `mode=auto`，auto 模式下调 MCP 工具仍会问一次；claude 新会话默认 `auto`，最宽 = `bypassPermissions`，交接轮 0 次权限请求；令牌走桥自己的 stdin，agy/claude 及子进程环境变量、`mcpServers` 里都没有；跑完 `git status` 只有 agent 改的 `notes.txt`。没容量/额度没在真机上撞到，只用 agy 自带的 `QUOTA_RE` 和 `MODEL_CAPACITY_EXHAUSTED` 字样加 `fake-acp` 测过。
  - **P3 飞书长连接（离线部分，#337）**：自写 `pbbp2` 帧、取连接地址、保活、分包乱序重组、两类事件解析、断线补拉钩子、日志打码；本地假网关 11 条测试过，ack < 1 ms。真机部分待停掉 TS local-hub 的窗口（约 15 分钟）。
  - **P3 真机（12-09，线上应用，`crates/ut-hub/examples/p3_live.rs`）**：连上 209–229 ms（取地址 + 握手）；服务端下发保活 90 s，pong 30–45 ms；一次真实半开（ping 无回）10 s 看门狗判定、11.5 s 重连恢复，补拉钩子触发；私聊收消息延迟 p50 134 ms、最大 189 ms（n=6，0 重复）；回卡片 578–617 ms、回文本 454 ms；CardKit 建卡 175 ms，流式更新 40 次（间隔 300 ms 和 100 ms 各 20 次）p50 166–170 ms、p95 ≤ 185 ms、0 限频错误，关流式 238 ms；主动断 40 s 期间发的消息重连后 **不补投**（观察约 100 s），按时间窗拉 `im/v1/messages` 386 ms 取回 1 条 → 断线补拉必须自己做（§6）；日志 28 行，查应用 ID、密钥、租户令牌、用户 open_id 共 4 项，0 泄漏。**卡片点击和 3 秒 ack 未测**（屏幕锁着，cua-driver 拒绝操作），等解锁补一次。另：同一应用另有连接时事件被分走，实测确认。
  - **回归样例首批（12-09，`docs/tech/v030/regression/`）**：从本机 agy 近一个月会话（桌面 + agy lane）整理 30 个场景、11 类，每类 ≥ 2；自动断言 90 条、owner 判据 31 条；原始摘录只在本机 `~/.config/ut/regression/raw/`。每周补一次，S1 准出整套跑。
  - **S1 hub-core ②（lane、收件箱、定时，12-09）**：`DispatcherInbox` proptest 96 例 × ≤ 80 步，`TaskLifecycle`（hub 侧）96 例 × ≤ 60 步，真 `ut.db` 上合计约 1.0 s 跑完；故意关掉 barrier 或允许混来源各自当场失败（变异检查）。异步循环 8 个并发投递方 × 25 条、3 条 lane（一半在自己的事务里投、不调 wake），200 条全部恰好跑一次，0 丢唤醒。
  - **S1 hub-core ② 评审修复（#361，12-09）**：屏障、插话来源、`run` 变更风暴等 13 条全修；`DispatcherInbox` 改为独立模型判据（128 例 × ≤ 100 步，含席位阶段 / holder、`can_start`、重启恢复、中断续跑、时钟回拨），注入 6 种缺陷（关屏障、插话不看来源、去掉席位阶段检查、去掉 holder 检查、恢复全部重跑、续跑放回全部历史）各自当场变红；定时 proptest 96 例 × ≤ 80 步，注入 3 种缺陷（不回拉、一次性失败即结束、done 被重新激活）各自变红。64 个每分钟 cron 漏跑 30 天补触发 24 ms（原 2.5 s，漏跑计数封顶 256）。节点事件不再每条写 `run` 变更（20 个事件 = 2 条）。调度器三条查询走 `inputs_received` 部分索引（EXPLAIN 断言）。
  - **S1 hub-core ② 第二轮修复（#361，12-09）**：场所只剩 `policy::venue_for_lane`（按 lane，认不出落 `Group`）；迁移段按「标记数 = 位置 + 1 = 段内 `user_version`」校验，v1/v2 段哈希冻结，`user_version` 在 `IMMEDIATE` 里读——4 进程 × 8 轮同时开新库全过（旧写法当场 `table already exists`；顺带发现切 WAL 撞锁直接回 `SQLITE_BUSY`，改为在忙等时限内重试）。坏 payload 只让那一条 `failed`，其他 lane 照跑。定时「没人接」按失败退避、满 5 次 `gave_up` 告警；定时 proptest 加「连续失败并推进时间」，注入「多失败一次才放弃」变红；`DispatcherInbox` 加插话活性判据和「epoch 已换、run 未围栏」窗口，注入「永不插话」「防线不查 epoch」各自变红。
  - **S1 relay-deploy ②③（12-09，`release-v030.yml` + `deploy/v030/ut-deploy`）**：`ut-deploy` release 513 KB（Mac arm64，stripped，依赖只有 `ed25519-dalek =3.0.0`、`sha2`、`hex`）；TempDir 端到端 6 条 2.1 s（健康窗测试里设 1.5 s：超时回滚耗满窗口、崩溃回滚不等窗口、`ut.db` 快照还原、篡改 / 错钥 / 冒名 tag 在切换前拒绝）；`install.sh` `--prefix` 演练（拒装、`--replace-ts`、重复装、`--rollback-to-ts`、篡改、错钥）进 CI。真 systemd 判活和第一次发版待真机。
  - **S1 relay-deploy ②③ 评审后（12-09）**：`ut-deploy` release 598 KB（Mac arm64，加 `serde_json`、`libc` 常量）；TempDir 端到端 18 条 5.3 s（健康窗 1.5 s、稳定 0.1–0.6 s），假 `systemctl`/`journalctl`/`curl` 跑生产 `Systemd`/`Https` 3 条 0.9 s；`install.sh` 真实路径（假系统命令、执行下载来的 0644 deployer）11 项过，含停 TS 后失败自动回滚。数据目录软链/硬链接 0 次被跟随；真 systemd、Ubuntu 22.04 OpenSSL 3.0.2 `-rawin` 待真机。
  - **S1 relay-deploy ②③ 第二轮（12-09）**：`ut-deploy` 18→21 条 TempDir 端到端（加：首版失败→修好→重试、已上线但停着/上次失败→手动重过健康关、最高版验不过依次试下一个、带后缀版本自动模式不拿、GitHub 不通时先拉起 hub、快照在切换前进 `pending`、起来过就不再还原）4.3 s；`install.sh` 用**真 deployer**（编译期烤一次性钥）17 项 7.6 s；root 端到端在 CI `sudo` 跑。`--sync-cmd` 钩子在停 TS 后、起新主前，钩子后再查数据。真 systemd 仍待真机。
  - **S1 `desktop`（`crates/ut-client` + `crates/ut-app`，5 个栈式 PR，12-09，假主 + 回环 Noise NK）**：`ut-client` 单测 90/90 + 回环 Noise NK/Ed25519 E2E 3/3 全过（含 4 MiB G3 后台流式上传与单次 `poll_events()` 分片上限确定性校验/不入 `cache.json`、`Refused` 终态全拦截与 `HubTransport::close()` 必填、已知/未知拒绝分流与连续 5 次未知拒绝升级终态、上传失败按线程草稿保存及独立「未发出」重发/放弃、`Reset` 同步不误判断线、冲突回执同版本状态单调保护、无实体失败条目即刻出队、Windows `\\?\<盘符>:\` 本地路径放行、N1–N11 与三/四轮全部复现项回归）；`ut-app` 单测 1/1 + `Headless` 17/17 界面流全过（涵盖主对话、项目四栏、巡检与一键动作、工具调用/Diff/并行多线程/HTML 系统浏览器转交、等你/发件箱预检改稿防错批与哈希校验/乐观锁冲突与过期横幅版本捕获/失败与结果不明清除/席位兜底与受阻只读、配对与多主隔离切换/G5 拒连/解绑终态防握手覆盖与禁用输入、托盘与全局快捷键聚焦桥接）；真机系统钥匙串与全局快捷键待真机验收。
  - **S1 `mcp`（12-09，`crates/ut-hub/src/{mcp,memory}/`，`rmcp =3.12.1` + `gix =0.91.0`）**：17 工具 + 手写 4×4 `OriginKind × Venue` 期望表全过；0700 Unix 套接字桥 + `rmcp` + HMAC + 活 run 联查 + SQLite 往返 p50 `0.16 ms`、p95 `0.20 ms`（n=20）。评审后：令牌随 run / 席位 epoch 失效（兜底 24 h）、`bridge.key` 持久化、`tools/list` 由主给 schema、消息 / 进度 / 等你按工作域收窄、`self/` 摘要只取显式 `summary:` 字段、记忆默认 owner、gix 先提交再落盘并启动对账。经真 `ut-node` 桥 + `fake-acp` 的端到端挪到跨包 PR。
  - **S1 relay ①a（`crates/ut-relay`，12-09，本机回环 `--release`）**：按 `hub_id`（`hub.key` 公钥指纹）+ `channel_id` 路由，一条主链路复用全部会话；握手 p50 `0.43 ms`（p95 `0.60 ms`，n=50）、1 MiB 往返 p50 `6.16 ms`（p95 `9.66 ms`，n=20，测时放开会话字节桶；默认桶 16 MB 突发/4 MB/s 下 22 MiB 连发 p95 `269 ms`，即限速生效）；抓包（双链路 TCP 全录）明文标记 0 命中；对端断线 30 s 内凭续接令牌回到同一 Noise 会话、主链路断 15 s 内重注册会话不丢；e2e 10/10，连跑 5 次无抖动。
  - **S1 relay ①a 评审后（#351，12-09，本机回环 `--release`）**：主链路改单一有序队列 + link 加信用帧（`Credit`/`Synced`）后，突发 200 条立即关闭 **0/20** 次有数据落在 `Close` 之后（评审时 20/20）；主连发 48 MiB 给 2 MiB/s 慢读对端 **48/48 MiB 到齐、24.0 s、会话不断**（评审时收 1 MiB 被断）；握手 p50 `0.59 ms`、1 MiB 往返 p50 `10.2 ms`，同机同时段跑旧版 `d00bb00` 为 `0.59 ms` / `11.0 ms`（机器今天比 ①a 记录时慢，非回退）；e2e 9 + 流控 10 + 单元 13（另 2 个按需探测），连跑 3 次无抖动。
  - **S1 relay ①a 第二轮评审后（#351，12-09，本机回环）**：主读 1 MiB/s、另一对端满速上传时新会话握手 **2.8 s 完成**（改前同测 6 s 首包超时 4408；评审复现 10 s 4408）——`hub_queue_frames` 256→32、首包计时从 `Open` 写出起算；慢对端（约 375 KiB/s）在主连发 30 帧后关闭，**30/30 帧到齐再收到 4001**（改前同测 23/30、无关闭码）——冲刷改逐帧计时；对端不回关闭帧时连接 4–8 s 内释放；停机等全部连接归零后返回、各端都收到 1001；续接已不存在的会话一律 4411（不再发新令牌）；回环无 `X-Real-IP` 不计速率；全 0 `channel_id` 404。e2e 9 + 流控 10 + 边界 7 + 单元 13。
  - **S1 relay ①a 第三轮评审后（#351，12-09，本机回环）**：非法信封扣的额度立即以 `Credit` 补回，8 帧窗口全花在非法信封上后马上回满 8、随后 8 条全到（改前不补，窗口永久缩小）；`101` 回 `x-ut-link-version` = 双方较小者（不带 / 1 / 7 → 1，`0`、`01`、`+2` 等 400）；首包时限 1.5 s 低于 `Open` 排队约 2 s，慢主下仍 2 s 内握手（计时改回接入起算即 4408）；慢对端 60 帧冲刷超过 5 s 拖延期且持续 ping，60/60 帧再收到 4001（拖延改回从决定关闭起算即丢尾）。三条新测试各自对变异变红；协议文档按「接入者照着写」补齐 D1–D9。e2e 9 + 流控 10 + 边界 9 + 单元 13。
  - **S1 relay ①a 第四轮 + CI 复现修复（#351，12-09，本机回环）**：Linux CI 两条失败（4408 @ 3.28 s、58/60 @ 9.50 s）复现定位为 `RelayServer::bind` 未限 `SO_SNDBUF`、Linux TCP 自动扩至 ~2 MiB（本机设 2 MiB 即同症状复现：4408 @ 3.47 s、58/60 @ 9.56 s）；监听 socket 限 `SO_SNDBUF = 128 KiB` 供 accept 继承并加宽 `new_session_handshakes_while_a_slow_hub_is_saturated` 队列/阈值（48 帧 / 2 s）后，C2 与 N6 变异仍各变红，5 并发 × 4 轮限优先级连跑 20/20 全绿；文档收口 A1–A4。
  - **S1 relay ①b G3 评审后（#353，12-09）**：块大小改为 `65,503 B`（8 字节偏移头 + 数据正好一个 Noise 分片），4 MiB 文件 65 个信封（原 64 KiB 块每块拆 2 个、共 129 个）；收端摘要 `finish` 必填（可随末块到达）、重发块逐字节比对；临时文件走 `tempfile`（0600、drop 即删、`persist` 原子落位）+ 启动清扫；经中继双向各 1 次 + 断线续接从 `written()` 续传 1 次全过，3/3。
  - **S1 relay ①b 第二轮评审后（#353，12-09）**：线格式改用 `/api/v1`·`/node/v1` 已有的 `BlobPut`/`BlobChunk`/`BlobAck`（JSON + base64），`spool` 降为两端本地工具、不进冻结协议；块 `46,080 B`（45 KiB，3 的倍数无填充），base64 后 61,440 B，一个 Noise 分片余 `4,071 B` 给 JSON 外壳——四种 blob 消息取各字段最宽值（`u64::MAX` 偏移、256 字符 op id）实测都封成 1 个信封且余量 ≥ 1 KiB；4 MiB 文件 92 块 = 92 信封；主→对端窗口 4 帧慢读对端，主多次等信用、3 MiB 一字节不丢；断线续接从第一个未答块重发 + 越过缺口回 `BlobAck { next_offset }` 再续，全过。
  - **S1 relay ①b 第三轮评审后（#353，12-09，本机回环）**：经中继连发 8 块、丢 1 块，节点照「回退一次、忽略不前进的 `BlobAck`」只回退 1 次、忽略 6 个、总共发 ≤ 块数 + 8，blob 收齐哈希对上（去掉「只回退一次」即重发风暴、测试变红）；`ChunkReader::open_at` 按偏移直接读、不算哈希；0 字节文件不产生块，调用方自发 `done = true`，收端 0 字节落盘。冻结文档不再引用 `spool` 常量（发端一条 blob 消息一个信封，收端接受到 `STREAM_CHUNK_BYTES`），`/api/v1` 越过缺口回第一个没回应的块、换新 `client_op_id`，不用 `conflict`。
  - **S1 relay ①b 第四轮评审后（#353，12-09，本机回环）**：`AckCursor::on_ack` 在 `Rewind` 时把基线降到 `next_offset`（B2，去掉即单测变红），确认 6 块后收端清空回 `Rewind(0)`、重放丢第 3 块再回退一次并收齐；`ChunkReader::digest(&self)` 支持末块发出前不消费 reader 自查文件变动（B3）；补齐 B1（回退首块再拒从 0 重试一次、0 再拒报错）、B3（收齐摘要不符同清零、同 blob 第二次打回 0 放弃、`/node/v1` 永久拒绝用已有错误结果表示）与 spool 按 `(设备/会话, blob)` 隔离文档。`spool` 单测 12/12、`relay_g3` 6/6。
  - **S1 飞书 ② 发件箱 + 审批（12-09，离线）**：`ApprovalOutbox` proptest 状态机 1500 例 21.7 s 0 失败（CI 默认 64 例）；S14 用假 `lark-cli` 脚本：230027 → `awaiting_auth` → `auth status --verify` 续期 → 同一 pass 补发，外发调用 2 次、送达 1 次；`lark-cli` 子进程环境只剩 PATH/HOME/LANG。发现 S0 `outbox` CHECK 在 `approved_hash IS NULL` 时不拦（NULL 比较），发送器 WHERE 守住，CHECK 待补。
  - **S1 飞书 ② 评审修复（#364，12-09）**：迁移 3 加 `outbox_lock_i/u` 触发器（NULL 显式拦，另要求这一版上生效的 approve），故意绕锁的 UPDATE / INSERT 当场报错；`ApprovalOutbox` 改为独立模型判据，2000 例 14.3 s 0 失败（CI 64 例），注入 6 种缺陷（去掉非本人守卫、去掉旧版本守卫、续期补发不计步骤 2、每轮都续期、去掉等授权上限、改稿不作废旧卡）各自当场变红；「续期说好但发送仍被拒」原来每 pass 发 2 次无上限，现在每 pass 每行最多续期补发 1 次、连续 4 次等授权后 `failed`（共 4 次外发）；缺权限 / 没装 CLI 0 次自动续期；目标显示名由发件箱按 `target_ref` 查并进哈希（`outbox_preimage_v2`），被注入的显示名不再上卡。
  - **S1 飞书 ② 第三轮（#364，12-09）**：迁移 3 原段加严（状态白名单、审批须本行 `send`/`approved`/同版、目标身份 meta 落库不变、正文只经改稿变），借别行已批卡、复用被取代卡、改正文不升版的 UPDATE 都当场报错（旧触发器全放行）；`ApprovalOutbox` 1000 例 10.6 s 0 失败，默认 64 例里「重试 × unknown」出现 12–18 次（原来约 0–2）；重名目标、`<at>` 标签、未批过期行重试均拒收。
  - **S1 飞书 ③ CardKit 流式 + 卡片 ack（12-09，离线）**：`StreamWriter` 默认间隔 100 ms ※（可配），假时钟下 500 ms 内 50 次推送合并成 ≤ 8 次更新、序号严格递增；限频回包时间隔翻倍重试同一段（300→600→1200 ms）；审批卡点击经本地假网关 ack 1.67–1.78 ms（n=3）并已落库为批准；处理超 2 s 先回「处理中」，后台照常落库。
  - **S1 飞书 ③ 评审修复（#366，12-09）**：超预算的点击结果不再丢：迟到的成功经消息 API 把卡换成结果卡，迟到的失败打 warn 并把卡换成「没处理成功，请再点一次」（审批卡保留按钮）；终稿重试到 `final_deadline`（默认 10 s ※，假时钟下 5 s 内重试 > 4 次），送不到用整卡替换兜底，`StreamStats` 记 `final_delivered` / `final_by_replace`；非限频错误同样退避（间隔 100→200→400 ms），成功后逐步回落；纯文本 429 归为限频；不 `finish` 直接丢弃也会关流式。
  - **S1 飞书 ③ 第三轮（#366，12-09）**：迟到结果按库里现状重渲染再贴（改稿批准后消息已挪到新卡也认）；非本审批卡消息一律不碰；CardKit 单次调用 5 s ※ 上限，终稿调用挂住时 3 s 期限到即整卡替换（假时钟下 ≤ 4 s）。
  - **S1 飞书 ④ 分拣（12-09，离线）**：S11 批次（11 条）用假 agent 固定 JSON 跑通：碎片合成 1 件、闲聊不立、本人已回的记为 done、提示词和摘要里 0 个内部 ID；「本人回过」改成按回复 / 同话题 / @ 对方 / 单聊算（只是在同一群里说话后发的不算，否则会把无关的事一起关掉）；Q10 离线评测脚手架 + 3 条虚构样例，50 条金标待补。
  - **S1 飞书 ④ 评审修复（#367，12-09）**：「回过」改为一条共用规则（线上、关单、Q10 评测直接调用）：直接回复（`parent_id`）硬关；单聊、同话题 / 回复链、精确 @（按 `mention_refs`）只在提问人之后没再发言时算；事项只认晚于最后一条消息的回复。迁移 4 加 `parent_ref` / `root_ref` / `mention_refs`，`thread_ref` 只放话题 id。保底：@ 本人和私聊提问模型漏了也立 `watch`；不认识的 level 往高取 `reply`；模型连续失败退避并把批次减半，假模型对一条坏消息 11 次调用内定位并跳过，其余照常分拣。评测金标加回复 / 话题 / @ 字段，must 事项 level 要对，代码关错（该开却关）计漏报。
  - **S1 飞书 ④ 第三轮（#367，12-09）**：分拣 agent 不可用 40 轮：6 条拍板消息 0 条被跳过，恢复后一轮 6 件 `decide` 全立；单条坏输出没有别的批次作证时 20 轮不放弃；放弃一律立 `watch` 引原话；@本人被定 `fyi` 抬到 `watch`，「@所有人」、回复本人消息的追问按 @ 处理；`reply`/`decide` 的本人回复交模型判，「收到，明天看」「稍后回」模型判了结也不关；评测 `must` 无级别要求 ≥ `reply`，「该关没关」单列。
  - **S1 hub-core ③ 评审修复（#365，12-09）**：`api::tests` 18 条 + `relay` Mux 7 条 + 事件流 proptest（独立模型：每实体最新 seq + 游标，256 例 × ≤ 80 步，批大小 1–7，断言不漏不重不乱序）全过；跨 2 批以上（1101 行）回放完整有序；伪造 20 万字符设备 id 与未知设备认证 0 行审计，已知设备错签 3 次只记 1 行；中继 4409、HTTP 401/403 停止重连且灯变红（2.5 s 内 0 次重连），429 退避下限 60 s；读空闲 50 s 判死、每 20 s ping。
  - **S1 hub-core ③④（`/api/v1` 服务端、`/node/v1` hub 侧，12-09）**：`api::tests` 14 条（真 socket + Noise NK + Ed25519，含假中继信用帧）0.48 s；`node::tests` 5 条（席位 proptest 48 例 × ≤ 60 步查 S1/S2/S4/S9/S13，假节点端到端）0.61 s；临时 home 起 `ut-hub` 3 s 内打出 `hub up`，`hub.key`、首台邀请 0600。E4/E5/E8（agent 健康、探针）牵出的转移待会话监工。
  - **S1 hub-core ④ 评审修复（#368，12-09）**：席位 proptest 换独立模型（按事实推导持有方 / slot、E1 只在静默超 60 s 时发生、E3/E5 只在轮边界、兜底期每 (lane, 仓库) 一条复核；生成器含主重启、探测变化、等待卡、旧 fence 事件、兜底期内新建 lane），96 例 × ≤ 80 步约 1 s，1024 例 9.1 s 全过；6 种注入缺陷（T6 / T4 不等轮边界、接管时限 ×2、删 `create_reviews`、交接一律重发原输入、不给新 lane 开段）各自变红；模型当场查出「连着但不心跳的节点仍算可接，刚被 E1 换下又被拿回」并已修。`node::tests` 15 条 1.1 s：未应答命令 400 ms 回队重发、两次心跳缺席续跑、会话空闲两拍收尾、中继 resync 立即回游标、`Fenced` 改投「继续」、过期 run 的事件只回一次 `Cancel`、48 个分块 0 次写库（下个非分块事件前落库）、无节点可接的 lane 退避 3 次后「等你」；按中继第三轮冻结契约：resync 时立即回 `HeartbeatAck` 游标并原 id 重发未回执命令，`Welcome` 也带游标；同毫秒造 id 改计数器后缀（随机 16 位在 proptest 里撞过一次 `ho_`）。
  - **S1 hub-core ⑤ D23 复核编排 + D22 标记（12-09）**：兜底期结束同事务按 (lane, 仓库) 起复核任务（`task:t<n>`、角色 review、绑 primary agent、提示词要求不改动、范围 `base..head`）；节点 `TurnEnded.changed_during_review` 存 `reviews.changed_json`（迁移 3），结论按 `VERDICT:` 行（缺省判「有问题」），出 `review` 卡并写明「复核期间改了这些文件」，不判失败、不回滚；复核自己报错 → `paused`（S7）。D22：轻活绑的 agent 关不掉原生工具时 run 记 `native_tools_open`（派发时按 agent 判 + 节点 `OneShot.native_tools_unrestricted`），`RunView` / `RolesView` 可见。新增 7 条测试（含假节点端到端），去掉起任务或去掉 TurnEnded 回调各自变红。\n  - **下一步**：S0 其余（12 §9.1）：P3 补测卡片点击、开始收回归样例 → S1。
  - **S1 `ut-node`（`crates/ut-node`，12-09，全离线 `fake-acp` + 回环 Noise NK 中继）**：5 个栈式 PR（ACP 正式化与 D21 自动允许 + 轻活一次性调用、§4.1 自动续跑与 §4.4/§4.5 版本上报锁版本、节点侧席位租约隔离与 §4.2 兜底复核/§4.6 本地快照、§4.3 用户级托管规则与 §4.7 上下文新会话续接、`/node/v1` Noise NK 经中继连主与 MCP 桥转发），`ut-node` 31 单测 + 35 端到端测试与 workspace 全门禁绿；真 `agy` + `claude-agent-acp`（Node 24）实测入口已写进 `crates/ut-node/examples/s1_live.rs`（待真机）。
  - **S1 `ut-node`（`crates/ut-node`，12-09，5 个栈式 PR #343/#345/#348/#350/#355，评审修复 + Mac 真机验证）**：全离线单测与端到端 + Mac 真机（`agy 1.5.25` + `claude-agent-acp 0.115.1` on Node `v25.8.1`，经本机回环 Noise NK 假主，零接触线上服务，`crates/ut-node/examples/s1_live.rs`）全过。真机数字：握手 `<1 ms`，连上主动上报 `Probes`（`agy 1.5.25`、`claude-agent-acp 0.115.1`）+ `Version`（`externals=2`）；F/G 权限隔离实证：`agy` 和 `pi-acp` 无可靠禁工具/只读参数（均拒绝担任轻活与只读角色），`claude-agent-acp` 通过 `_meta.claudeCode.options`（`tools: []` + `strictMcpConfig: true`）轻活读本机 canary 文件被拒（`8.78 s`，`canary_leaked=false`，回 `CANNOT_READ`），只读档（`tools: [Read,Glob,Grep]` + `disallowedTools` + `mode=plan`）读 `notes.txt` 成功、新建文件失败（`11.91 s`，`read_ok=true`、`unauthorized_created=false`）；真 `agy` 建会话 `2.57 s`，轮中非阻塞插话回执 `<1 ms`（轮结束前返回，整轮 `20.35 s` 期间心跳正常发出 `40` 次，落本地快照 `refs/ut/snap/console_main-<hash>/1/1`）；轮中 `Cancel` 命令回执 `<1 ms`、`TurnEnded{Cancelled}` `155 ms` 收轮；轮中主动断链离线 `4.20 s`（>`lease_ms=3 s`）由独立租约看门狗触发本地围栏，以 `Welcome{seat: None}` 重连后在 `AwaitingEpoch` 等首个 `HeartbeatAck{epoch: 1}` 立即补投 `TurnEnded{Fenced}`（`1 ms`）并解封，解封后继轮 `3.82 s` 正常完成（`RESUMED_OK`），`HeartbeatAck{epoch: 2}` 触发 `StaleReport(epoch=1, turns=2)` 并干净收尾。
  - **S1 接线（#373–#376 + e2e，12-09，真二进制、全回环、零接触线上）**：`crates/ut-client/tests/s1_wiring_e2e.rs` 起真 `ut-relay` + `ut-hub`（空 `UT_HOME`、无飞书）+ `ut-node`（agent=`fake-acp`）+ 无界面 `ut-client`，连跑 3 次 3/3 过：两端配对 0.25–0.31 s；席位 run 一轮（12 块 + MCP `tools/list`/`tools/call` 经节点桥 → 中继 → 主）3.31–3.44 s；1.5 MiB blob 经中继 G3 0.07–0.09 s 落盘且字节一致；轮中杀中继再起，3.08–4.74 s 收轮，12 块各恰好 1 次、有序；冻结席位节点超过接管时限，epoch 1→2→3，旧 epoch 末块未落库，回来后新 run 正常。接线中查出并修：主从未接 MCP、run 令牌验不过、规则哈希两边不同、主接受跳号 seq（游标补不了洞）、无工作目录的 lane 被节点拒收（主对话 run 永远回队）。
  - **S1 接线第二轮 + ⑥（#373–#378，12-10，同一套真二进制回环）**：全工作区测试 696→724 过（逐个 PR）；`s1_wiring_e2e` 4 条连跑 3 次全过：配对 0.26–0.31 s、一轮 3.35–3.36 s、1.5 MiB blob 0.09 s；杀中继再起到收轮 10.1–18.9 s（瓶颈是主自己的中继重连退避：重连在 +1.3 s、+3.6 s 被拒，下一次约在 +8 s；节点续接要等主重新注册），12 块各一次。真主上流式块 → 工具调用 → 收轮、中途重启主，都不丢不卡；非 `Full` 来源经真节点桥看不到也调不了 `self_profile`。
  - **下一步**：S0 其余（12 §9.1）：P3 补测卡片点击、开始收回归样例 → S1。
  - **现状**：现在在跑的 TS 主是 green VPS 上的 `ut-hub.service`（Mac 上的 local-hub 12-07 起已停）；P3 真机期间临时停过，测完已拉起。S1 切换同时把主搬到 Rust（12 §9.3）。
  - **S1 hub-boot（12-10，`crates/ut-hub/src/boot/` + 真二进制 e2e `tests/hub_boot_e2e.rs`）**：空 `UT_HOME` 起 `ut-hub` 到 `hub up` 575–632 ms（n=6，门槛 15 s）；`secrets.env` 0644 → 拒绝启动、不建库；带本地假飞书：私聊 ack 0.7–4.4 ms、落主对话 `kind=user`（`payload.data.message_row`）；强制断线后重连 < 1 ms（nonce 0），断线窗口补拉 54–57 ms 落库、起点 = 断线前 slack；发件箱卡点前 0 条外发，点后 ack 0.7–2.8 ms、53–56 ms 经 bot 发出并 `sent`；`RUST_LOG=debug` 下 stdout/stderr、`run/status.json`、`ut status` 无密钥值、租户令牌、WS ticket；3 轮 × 3 条全过。CardKit 流式需节点，库级测：更新间隔 ≥ `min_interval`、终稿取 `run_items`、计入副作用。
  - **S1 hub-boot 第二轮（12-10，rebase 到 `17021b0`）**：`hub up` 577–793 ms（n=6）；SIGTERM 后 1.5–2.1 ms 退出 0、飞书收到 close 帧、`run/status.json` 已删、`ut status` 立刻「not running」；他人私聊/群消息（含 owner 在群里）只进分拣、主对话 inputs 不变；非本人点卡被拒、0 外发；本人点卡 ack 2.2–2.4 ms、54–55 ms 发出；断线补拉 54–56 ms；`ut.db`(-wal/-shm) 0600、`UT_HOME` 0700、非终端日志无 ANSI；WS 突发 8 个 1 s 卡点 + 12 条消息每条 ack < 1.4 s（串行约 9.8 s）、同会话保序；`hub_boot_e2e` 与 `s1_wiring_e2e` 各 3 轮全过（2.4–2.6 s / 27.4–30.0 s）；工作区测试 783 过 0 败。
  - **飞书真机第一轮 F1/F2 修复（12-10）**：F1 首轮被判 `node_dropped_run` 的真因是节点进程跨主重启存活，按命令 id 去重的缓存还在，新主命令号又从 `c1` 起，`StartSession` 拿到旧命令的 `Ok`、会话根本没起（不是「先应答后注册」）；改为主的命令 id 带每次启动的标签 `c<n>.<tag>`，节点去重键改为 id + 命令体 SHA-256。F2 `native_tools_open` 原先只标轻活角色，改为凡关不掉原生工具的 agent（非 Claude 适配器）的 run 一律标，含 `main` 会话。回归测试 3 条，改前各自失败。

### 历史 TS 基线断点（`main`，2026-12-08 起冻结）

- 当前：W0 ② 探针除 P2、P4 安卓真机项外都已合。W1 完成（#35、#39、#43、#45、#46、#47）。W2 完成（#49–#52，验收 #56），只剩要公网中继、手机、飞书测试应用的三项。W3 完成（#55、#58、#60、#62，验收 #67）。W4 完成（#54、#61、#63、#64，验收 #66），只剩手机上的几项。W5 完成（#69–#73，验收 #74，收尾 #75），只剩 #54 安卓原生部分的真机项。
- 11-27 21:20 前后所有子线程同时死于「Claude API server error」（额度）。11-28 按你说的换 Gemini 4 Neon（magpie-us）续：W3c 做完合了；W3a、W4a 半路被 403 停掉（Google 停了那个账号的 Antigravity），这条路不能再用。半成品都存成本地 ref（没推）：`refs/wip/w3a-writes`、`refs/wip/w4a-hub`（换 Neon 前），`refs/wip/w3a-writes-neon`、`refs/wip/w4a-hub-neon`（Neon 做到的，含前者，基于 08985c2）。
- W6：`sbot import` 已合（W6a #76）；W6b 近 7 天演练跑完（见「各波」W6 和 08「W6 导入演练」），PR 等你合。
- W6b 已合 #77：Qwen bulk 路线和成本测量已落库。green VPS 的 SStudioBot 实例、快照、testhomes 和部署目录已按确认全部清空，SSH/系统保留；当前没有 live hub。
- W7：`deploy/hub/`（含空机 `--fresh` 模式、`deploy-hub.env.in`、`sbot-hub.service`、`sbot` CLI）、`sbot-deploy` workspace 布局、`sbot config edit`、`hub/src/release.ts`、增量导入和统一版 `11-cutover.md` 已在 `w7-hub-deploy` 补齐；Mac 桌面端 SSH 首装安全边界 + 回环 `ws://` CSP 支持 + Setup 页面在 PR #79（`mac-ssh-bootstrap-retry`）收口中；真正起线上服务和外发开关仍等你点头。
- 下一步：合入 `w7-hub-deploy` 和 PR #79，按 `11-cutover.md` 在清空的 Green-VPS 上从零跑起 Beta（`sbot-hub` + 回环 `sbot-relay` + Mac SSH 隧道配对）。客户端已发布首个测试版 `client-v0.1.0`（unsigned macOS DMG + 无 FCM debug Android APK）。

- 被打断时：`git ls-remote --heads origin 'probe/*' 'w0-probe-*' 'w1*' 'w2*' 'w3*' 'w4*' 'w5*'` 看哪些交了；子线程死了先看它的 worktree（`git worktree list`）里有没有半成品，有就在原线程里续，没有才按本表重开。

## 等你过目

- FCM 服务账号私钥 11-28 贴进过对话（你说照用）：之后在 Firebase 控制台换一把新的，写进 `secrets.env`，旧的删掉。
- 飞书后端定官方 SDK `@larksuiteoapi/node-sdk` 1.77.0（P9 ※，08）：11-28 用线上应用真测（没有单独的测试应用，你定的），没推翻。lark-cli 两项真不过：CardKit 每次约 2.9 s；`event consume` 独占，应用上已有长连接就拒绝启动。点击 50 次还要人，在 08 P9 的点击清单里（约 10 分钟）。
- CardKit 限频按应用计（P9 真测，08）：12 张卡同时各 2 次/秒，每张都恰好被限 22 次。同时流式的卡最多约 8 张，W7 前和旧核心共用；主的 CardStream 一次一个在途，约 1.3 次/秒，不改。
- 飞书断一下，最多约 1.5 分钟收不到（P9 真测：服务端下发重连间隔 90 s，恢复后 82 s 才连回）：私聊靠重连后 `catchUp` 补，点击算丢。SDK 遇到 `system_busy` 这类回码会永久放弃，主的 `SdkBackend` 改成自己隔 1–10 分钟重开（这个 PR）。
- `/tasks` 真测时（分支基于 #60 之前的 main）落到模型；W3a（#60）已把它做成确定性命令（`channels/commands.ts`），W7 前在线上应用上复测一次。
- 断网期间的卡片点击算丢（P9 ※，08）：飞书不重投回调，两个后端都一样；卡片还在，恢复后再点，审批也能在客户端批。
- user 身份读群、查已读、飞书邮箱、批准后以我名义发，照旧用主机器上的 lark-cli（P9 ※，03）：W1e 看过，SDK 的 user 令牌要自己做授权和续期，先不换，都关在 `feishu/user.ts` 一个文件里。
- SDK 默认日志会带出 `app_secret` 和令牌（P9 读源码发现）：飞书插件必须传自己的打码 logger，升级 SDK 要重跑那两条测试。
- 主和节点的 Noise 加密用 `node:crypto`（OpenSSL）而不是 noble（P1 定的 ※，02）：同一接口，快 5 倍，两个后端字节一致、互通。想全用 noble 说一声，改一行 `useCrypto`。
- 旧库只有约 11 天的消息；按实测，W6 全量重读的模型花费约 18 美元（30 美元的默认上限以内，04 §13）。正式 `import plan` 超 30 美元时我会停下来问。

- W1c 的 ※（#43、03、changelog）：放宽项新加了换管理群或工作台群、飞书 `shadow` → `live`、出口组加出口、换备份公钥、加备份推送节点、owner ID 新填或换掉；备份由 03:30 的 `backup` 任务跑，没公钥只通知不拦启动；`sbot restore` 本地跑，`--force` 是挪开不删；`daily_budget_usd` 和 `budgets.daily_cost` 都写时取小的；§寸8 补了 `breaker: 3`、`stuck_minutes: 20`、`tidy_wait_minutes: 30` 三个默认值。
- 恢复时 home 外已有的 `secrets.env`（线上布局）也算「不是空的」，要 `--force`，旧的复制进 `.pre-restore-…/`（审 #43 时我改的）。
- W1e 的 ※（#46、03），和 W1d 合在一起之后：
  - Linux 主上 command 源拒跑：`worker-exec` 还没有插件模式（`deploy/`，另开 PR），这期间明确报「这台主上还没接插件运行器」，不退回以主的身份跑。Mac、Windows 当主时同一用户跑。
  - Sentinel 告警、分拣提醒在 push 接上前都走 `notify.admin`（管理通知出口组）。
  - user 身份（读群、查已读、飞书邮箱、批准后以我名义发）用主机器上的 lark-cli，`HOME` 是 home 里的 `lark/`，测试 home 里没登录就什么都读不到。
  - 搬来的账本、timers、分拣模块用 `db/ambient.ts` 的全局 db（启动时 `setDb`，关时清掉），也从 `SBOT_HOME` 找 home；线上一直设着，测试里要设。
  - Sentinel 还不查异地备份，等备份同步到节点再加。
  - 长连接断开再连上后，待批的卡不重发、不刷新：断网期间点的算丢（P9），卡还在，再点一次或在客户端批。
  - 合并时定的：分拣开了，模型经代理（每次调用一个 light 令牌，用完吊销）；`runDraft` 还没接，draft 眼下都降成提醒；以我名义发时对不上审批行就 `retry:false`，不重试也不发；卡片点击由代码处理（审批 → `decide`，群开关 → `actions.ts`），不进 run。
- W4 验收的 ※（`smoke-w4`，05、08）：
  - Claude Code 插话改用 `priority: "now"`：CLI 截住这一轮、带着这句重开（会重读刚读过的文件，多花一点）；推几条就等几个 `result` 才算这一轮完。`"next"` 在 CLI 2.1.332 上不进本轮，复测见 08 P5。
  - Claude Code 的 sbot MCP 配置走 stdin（`mcpServersDelivery: "initialize"`）：节点上的 `claude` 不能比 SDK 自带的旧（2.1.261 以前起不来，报错明说），`node.yaml` 指向老 `claude` 的要升。
  - `deploy/node/install.sh` 换 `current` 用 `rename`（node 一行）而不是 `mv -f`：GNU 和 BSD 的 `mv -f` 遇到指向目录的链接都会把新链接放进旧版本目录里，第二次装不换版本。没在任何机器上装过。
  - 看一眼卡只带文字不带选项：`decide` 回 400（只有问我卡收自由文字）；「只说一句算拒」走的是卡开着时发消息 → 卡按 `code:owner_message` 拒、这句进本轮。节点一侧没选项一律算拒（`isReject`，单测）。
  - 连不上主的坏版本从起来到退回约 34 s（30 s 试用期 + 重启），起来就崩的约 6 s；09「30 秒内退回」按前者理解为试用期满就退。
  - Claude Code 的 usage 只记 `input_tokens`/`output_tokens`（不含缓存读写，`cost` 空）；要记缓存或 SDK 的 `total_cost_usd`，得在 `/node/v1` 的 usage 事件上加字段（只做加法）。
  - SDK 提示 `allowedTools` 里的 `mcp__sbot__*`（含 `send`、`reply`）不过 `canUseTool`：按设计闸门在主上（05），节点不再拦。

- 安卓客户端代码块折叠阈值 400 → 200 行，仍先显示前 80 行（P11 ※，08）：400 行整块一个 `<Text>` 时安卓 UI 线程卡 20 多秒。
- 节点上 Claude Code 的工作区信任默认不预记，只用用户级规则；按仓库开、默认关、走 `widening()`（P5–P8 ※，05）。预记会让仓库里 `.claude/` 的 hooks 和 MCP 配置生效，等于跑仓库里的代码。
- ACP 新 session 默认 `auto`、不发权限请求，节点建 session 后切到 `default`（P5–P8，05）。
- W1d 的 ※（PR 描述「等过目」有全表）：run 令牌放内存 credential store 不走环境变量；出网代理 7820–7828；连崩两次按 `inbox.tries`；熔断后非我输入直接 `failed`；找不到插件的发件标 `unrouted`；check 命令也过命令守卫；令牌不设 TTL；exec 每路输出留前 300 KB。
- W1d 审后的 ※（#45「审后修」）：稳住对方的两句键名 `hold_text`、`hold_timeout_text`；承诺检测最多等 60 秒，调不通、不成形、超时都按命中；他人会话的出错提示改发管理出口；`hub.sock` 挪到 `$SBOT_HOME/node/`（0750，属组 `SBOT_NODE_GROUP`），部署时 `$SBOT_HOME` 要给节点组 `x`（0710），W7 写进 `deploy/`。
- W1 验收的 ※（`w1-accept`）：
  - 只有我打字的 run（typed 列）流式出卡片；定时、系统、他人会话的 run 照旧整条回。卡片开出来就算回复，不再另发一条；没开成（`shadow`、出错）才退回普通回复；超长的余下部分分条补发。
  - 群草稿是 W1d 的 run：`role draft`、work 档、src `group:<chat>`（他人列）、只给他人列的只读工具、新 session、只带那一个群的上下文；turn 的渠道是 `draft`，没有插件接，写出的回复只会标 `unrouted`。草稿不进 inbox，跑到一半主挂了，这条草稿算丢（run 标 interrupted），下一轮分拣不重起。
  - 分拣的承诺检测换成 W1d 那一份（`proxyCommitChecker`，同一提示词，调不通按命中）；没接时退回原来的 `checkSystem()`。
  - 重启提示只数 `text` 行：流式卡片发出过的，提示里是「有过对外的动作」，不报条数。
  - `check` 在本机节点的默认工作目录跑，先过命令守卫；节点没连上就算 check 坏了（照常跑并告警一次）。
  - 每晚 `backup` 任务接上了 `runBackup`（之前 `do: backup` 没有处理函数）。

- W2b 的 ※（#50）：lane 只分 `personal`、`work`；正在流的文字推给每个连着的客户端；W3 之前 `/api/v1` 的写一律 404；不建 lane 索引。
- W2a 的 ※（#51 描述有全表）：
  - 中继只听 `127.0.0.1:7840`，`X-Real-IP` 只在对端是回环时认；域名 DNS 只解析，不过 CDN；自保默认值在 `relay.yaml` 里可改；v1 主密钥不轮换。
  - 认证限 10 秒；见过的公钥（删了的也算）不能再配；`authorize` 只认规范路径（`..`、空段、`%`、`\` 一律 403）。
  - 没见过的 IP 段按「通知」发，不按安全告警；W3 之前设备通知都走 `notify.admin`，设备的写只在 `hub-admin.sock`。
  - `relay.url` 要以 `/v1/hub` 结尾，`ws://` 只许回环；`relay.enabled` 启动时读。
  - 飞书 `/pair` 回的配对链接留在发件表里：10 分钟或用一次就作废，06 已写明这条路经过飞书的服务器（审 #51 时我认的）。
  - 审 #51 时记下没改的两处小毛病：中继拒绝日志里的路径没截长度；SIGHUP 重读不改心跳间隔。
- W2c 的 ※（#52 描述有全表）：设备上中继只认 `wss://`（`ws://` 只许回环）；每次配对一把新钥匙，「解除配对」连私钥一起删；桌面配对码只在主进程内存；`webRequest` 再拦一层，只放行连配对中继的 WebSocket；安卓 quick-crypto 自检不过就留 noble；`style-src` 带 `'unsafe-inline'`（RN web 要）；产物超基线 20% 只警告；clients job 暂不设必过。
- W3c 的 ※（#58）：
  - 配对二维码用 `uqr` 画成 View，默认收起，点了才显示。
  - 审批锁在屏幕上那一版 `draft_version`；草稿变了先点「看过了」才能批。改草稿撞上 409 时留着我打的字，不被主的版本盖掉。
  - 在场：30 秒节流；切视图 2 秒内合成一条；转到后台立刻发 `foreground:false`。
  - 推送：先用 `{token:null}` 探主的 `fcm_enabled`，开着才要通知权限和令牌；`personal` 的推只写「有一条私人的」；点开到 `/item/<ref>`。没有 `google-services.json` 时推送模块不动。
  - 桌面 HTML 预览按 `body` / `body.html` 认；`html.open` 校验 sha256、大小 ≤ 20 MiB，缓存目录不许是链接、属当前用户 0700，文件 0600，24 小时清。
  - 安卓的小偏好放 SharedPreferences（键 `[a-z_]{1,32}`、值 ≤ 200 字），不放钥匙。

- W3 验收的 ※（这个 PR）：
  - 告警（`alert_security`、`alert_ops`）的推就是消息本身：我在场也照发管理出口（§触1.1「管理通知出口照发，客户端同时计数」，在场时不发 FCM），发出去就 `done`，不算进「N 条」，也不带「（等你的共 N 条）」。
  - 我在客户端打的字，run 进行中会立刻插进这一轮（pi `steer`，§底1.2），所以 §触6.5「排队中的输入能看到、能撤回」几乎够不着：只有 run 起来、开始流之前那一下是 `received`。插进去的那句撤回回 409「已经在处理了；要停就停这一轮」；停止时没被看到的插话 `dropped`。飞书那边撤回一条在处理的消息等于停（`dispatch.ts`），客户端不这样。要「插进去的也能撤回，等于停这一轮」就说一声，没改。
  - 没修、要你定：到点的 follow-up（`Scheduler` 一次性定时）和 `quota: true` 的事件任务直接起 run、在私聊回，不进 `push_queue`。于是我定的 follow-up 没有 FCM（按 D1 该和飞书同发）、它自己的 follow-up 不占 `proactive_daily_cap`、落在夜里不挪到夜间结束，inbox 里的 `quota` 没人读。改的话要定 FCM 和 run 自己的那条回复怎么不说两遍。
  - `/job <名字>`（`runNow`）新主没接，seed 的 `jobs.yaml` 注释里还提着；冒烟里早报是把 `timers` 的 `due_at` 拨到现在触发的。

- W5 验收的 ※（`smoke-w5`，这个 PR）：
  - 修了：早报的事实读的是旧核心的 `tasks.question`，新主的 `tasks` 没有这一列，`morningText` 每次都抛错，早报任务一条都没进私聊。客户端「现在跑」也看不出来，因为 `POST /jobs/:name/run` 是 `void runNow().catch(() => {})`，错误被吞了（当时没改，收尾 PR 修了，见下）。改成不读这一列，任务在问的事本来就在上面的审批里列着，加了测试。
  - 修了：「处理过的」读 `GET /approvals?status=decided`（02、07 #7 都这么写，客户端也这么调），主却按字面查 `status = 'decided'`，永远是空的；新配的设备上这一页一条都没有。现在 `decided` 是「不是 pending、两天内定的」，只做加法。
  - 要你定（没改）：周复盘在我的私聊 lane 里跑。它跑着的时候我发一句，这句插进那一轮（03 插话），这一轮还算定时任务的：`self_page` 不给，`memory_read` 读 `self/` 被拒，连我这句要的也一样。R1 写的是「只在我亲手发消息的那一轮整份读」。要「我插进来的那句让这一轮变成我的」就说一声。冒烟里是等复盘跑完再发的。
  - 定时任务的 run 根本拿不到 `self_page`（`cols.system: false`）；`memory_read` 拿得到，读 `self/` 时守卫回「只在我亲手发消息的那一轮整份读……」。两条路都试了，都读不到整份。
- W5 各块的 ※：
  - #69：密钥写用同一个 `client_op_id` 换了值重发，回第一次的结果，不回 409（不存哈希）。
  - #69：提案回滚点一下直接生效；删一条习气候选同时记一条「不再提」。
  - #69：体检文件一份最多 32 MiB，时间线一次最多 93 天；加了 `/overview`、`/runs` 两条路由。
  - #70：B 级提案只按 `TUNABLE` 查目标，不查措辞；C 级两周回看用 PR 的 head sha；C 级的 PR 链接是新发一条，不回在卡的话题里。
  - #70：`RELAY_TOKEN` 只能在主机器上改。
  - #70：C 级能改的目标审查时收窄了（钥匙、link、升级、权限回答、工具登记表、飞书 user 和 actions、outbox 不让动），它只是第一道筛，每个 C 级 PR 都等我合。
  - #71：群在「它自己」下单独一个入口；`self/` 页撞版本给「用我的覆盖它」或「用它的」；安卓上看不了 gzip 的完整请求链路。
  - #72：定时任务的 run 可以追加冻结的前瞻、互参和候选（§读5.1 加了一句）；复盘任务不在默认任务里；互参没有自己的任务，不占主动消息配额。
  - #72：体检原件在 `<home>/private/body/`，删就是真删。
  - #73：镜头解读只在主自己节点的 Claude Code 里跑（设计写的是 pi）；真的断网 Claude Code session 没测过（只用假 `query`）。
  - #73：dream 跑在 work 档，不再写 `self/` 的 lens-notes、guidance-notes（R1）；紫占的事盘性别固定按男。
  - #73：镜头的 `kb_read` 回答不缓存进 kv；普通任务的工具回答（`task.tc:*`）从 W4 起一直留着，没有清理。
- W5 收尾的 ※（#75）：
  - 现在跑失败：定时页带一行打过码的原因，管理通知只说任务名；算已经告过警，Sentinel 隔天的复报照旧带原因；既没处理函数又不是事件的任务现在跑记 `failed`。
  - 看到了、没改：停用的任务点现在跑回 `queued: true`，实际什么都不做。
  - 修了：命盘页「整份」链到事实盘的目录，主回 400，打不开；改成逐个文件打开（列表取自「我的页」，最多最新的 500 个）。
- W6b 的 ※（这个 PR，数字在 08「W6 导入演练」）：
  - 导入期间 Sentinel 告警和代理告警线都不发，压进 `import.held`、`import status` 列出来；Sentinel 的模型错误率不算导入的调用。09 原来写的是「代理自己的每日提醒线照常」，改了：第一次演练里导入的失败调用把错误率顶过线，测试 home 发了「模型调用失败」（`shadow`，只进日志）。
  - 可选的 `tiers.bulk`：只有导入的历史分拣用，没配就是 light；在线分拣照旧 light，run 和任务选不到它，light 令牌要它 403。Qwen 只配在演练 home 里，线上配置没动。
  - 档上可选的 `thinking_budget`：配了，代理替没带 `thinking` 的请求开思考、加输出余量。Qwen 3.8 Flash Next 不配就把大批次的输出全花在思考上：C 88% 按规则分，D（2048）1.2%。
  - Qwen 的价网关没列，按 0.05 / 0.4 美元每百万 token 假定；`plan` 的每条 token 数换成 D 的实测（65 入 / 38 出，含思考）。按这个，近 7 天 0.12 美元，全量 341,584 条约 6.3 美元；light 按种子价是 615，按网关列的价是 61。
  - 分拣质量没有 Claude 的对照：演练时网关的 Claude 登录过期（线上也受影响），A 几乎全按规则分。改和旧核心当时的分拣比：D 动作一样 51%、要不要起事件一样 72%（规则 32%、23%）。建议全量用 Qwen 分，再用 light 复查 Qwen 判成 notify 或 draft 的那部分（D 里 474 / 1254，约四成；全量按种子价约 230 美元，按网关列价约 23，都要先 plan），登录恢复后先在 7 天窗口上试一次再定。
  - 演练 home 里 `groups.yaml` 没 review，Observer 每 30 s 经共用的 user 身份重拉整个群列表（四个 home 共 1024 次），卡没发出去。改成一天最多一次；B、C、D 的主跑完就停了，home 都留着。
  - 探测网关时我写了一份多余的 Qwen 密钥副本，当场删了；我早先探测的 404 在探测 home P 里触发过一次 Sentinel 告警（`shadow`，P 的 outbox、push 各有行，没发出去）。
  - 旧库的消息有 196 条新拉的没有（138 条是机器人发的，多半是旧核心自己的回复），原因没查正文 ※。
- W7 备忘：线上的 `secrets.env` 属主可能是别的账号，客户端存密钥可能失败，W7 时查。

## 等你准备

| 什么 | 卡住哪几项 | 没有时怎么走 |
|---|---|---|
| 安卓手机连上 adb | P1 Hermes 速度、P2、P4 安卓、P11 安卓项 | 先用安卓模拟器测能测的，真机项标「待测」 |
| Firebase 项目、`google-services.json`、FCM 服务账号 | P2 FCM、W3 推 | 服务账号 11-28 已写进服务器 `secrets.env`；还缺 `google-services.json`（放 `~/.config/sbot/`）和真机。没有时 `fcm.enabled` 关着，推走飞书 |
| 你在飞书里点约 10 分钟（08 P9 点击清单；不用单独的测试应用了，用线上应用 + 测试群「sbot 测试」） | P9 卡片点击、卡片回调帧类型、W1 真入站私聊和亲手批卡、断线补回；别人点被拒待第二个人；以我名义真发要一次 user 登录 | 不要人的几项 11-28 已真测（08 P9「真测」） |
| 中继域名（DNS 只解析）、nginx 一段、`relay.enabled` 开 | W2 验收里经中继真连的各项（手机扫码连上、中继抓包、20 连接实测在线上） | 中继在服务器本机 127.0.0.1 上测；`deploy/relay/` 写好不装，开不开你定 |
| 备份用的 age 公钥 | W1 备份加密的真机验收 | 测试 home 里用临时生成的一对 |

## 各波

### W0 预备

| 项 | 状态 | PR / 结果 |
|---|---|---|
| ① `sbot-deploy` 按树 hash | 已合、已装 | #32。服务器上 `install.sh` 跑完：合并 #32 那次记了 `unchanged`，核心 PID 没变 |
| 验收：只改 `docs/` 的合并不重启 | 过 | #33 合并后 timer 记 `4f6cef6 unchanged`，核心 PID、启动时间没变 |
| 验收：只改 `core/` 的合并照常上线 | 过（测试） | `deploy/core/test/sbot-deploy.test.sh` 的「core change goes live」「broken core rolls back」；`core/` 冻结，不为验收造真改动 |
| ② 探针 | 除安卓真机项外完成（P10 #37、P1 #38、P9 #40、P3/P4e/P11 #42、P5–P8 #44） | 子线程：P1（Opus，分支 `probe/p1`）、P5–P8（Sonnet，`probe/p5-p8`）、P3 + P4 桌面 + P11（Opus，`probe/p11`）、P10（Sonnet，`probe/p10`）、P9（Sonnet，`probe/p9`，没有测试应用，只做静态部分和测试架子）；P2、P4 安卓等手机 |
| ③ 旧库实测 W0-1…6 | 完成 | 04 §13「W0 实测结果」 |
| ④ 旧库清点（W6 基线） | 完成 | 服务器 `/srv/data/sbot/rebuild/w0/w0-baseline.json`；仓库只记聚合数（04 §13）。脚本在 `probe/w0-db` |

### W1 主的骨架 + 飞书

拆成几块，各一个 PR，按顺序合（后一块依赖前一块的目录和约定）：

| 块 | 内容 | 谁写 | 状态 |
|---|---|---|---|
| W1a 骨架 | 根 workspace、tsconfig、`protocol/` 的 frames（含分片）、envelope、version、第一批 schema 和登记表；`import-check`、`protocol-check`；CI 的 server、protocol 步骤；`CLAUDE.md` 依赖方向 | 我 | 已合 #35 |
| W1b Noise | 从 `probe/p1` 搬 `protocol/noise/`，过 cacophony 向量 | 我（照搬 + 逐行审） | 已合 #39 |
| W1c 主的基座 | config（zod、`widening()`、表单描述、唯一写路径、`config_changes`、seed 同步）、db（04 全部表、`change_log` 触发器、清理）、cli 骨架、backup + restore、`hub/test/test-home.sh` | 子线程（Opus），我审 | 已合 #43（审后我改了 restore 对 home 外 `secrets.env` 的处理、`self.yaml` 不进 `config_changes`；部署机冒烟 22/22） |
| W1d 跑起来 | inbox、runner（pi 嵌入，换模型按 P10）、tools（三列表 + `readOnly` + 守卫 + 打码）、approvals、outbox + 出口组、proxy、egress、本机节点最小件（exec、fs、check，经 `hub.sock`） | 子线程（Opus），我逐行审（闸门、审批、代理、守卫） | 已合 #45 |
| W1e 渠道和账本 | channels（ChannelPlugin + 飞书，`shadow`，后端按 P9）、sources、triage、ledgers、memory、timers + Sentinel | 子线程（Opus），我审 | 已合 #46（rebase 到 W1d 上合在一起：一个渠道注册表、W1d 的 `SendResult`/`OutboxRow`、启动接在 outbox 前、分拣经代理） |
| W1 验收 | 09 W1 验收清单在测试 home 上逐条跑 | 子线程（Opus） | 已合 #47。补了 `runDraft`、私聊流式卡片、check 接节点、`backup` 任务接线；部署机冒烟 `smoke-w1` 33/33、`smoke-w1d` 17/17、`smoke-w1e` 11/11。逐项：私聊流式卡片 测试过（假后端），11-28 真卡过（线上应用，`live-feishu.ts auto`，08 P9）；群 @我 → 草稿 → 审批 → 发 测试和冒烟过（`shadow`），11-28 真审批卡、真 PATCH「已批」过，以我名义的发送到假 lark-cli 正好是批过的那句；亲手点批、真入站私聊在点击清单，以我名义真发要一次 user 登录（没做）；我自己回了卡作废 过；中途 kill 过；self/ 守卫 过；来源标签 过；代理 401/403/只告警 过；check 三种结果 过；Y11 对齐 过（测试）；seed 不碰线上配置 过（测试）；备份 + 恢复 过 |

### W2 连接、设备、只读客户端

| 块 | 内容 | 谁写 | 状态 |
|---|---|---|---|
| W2b 只读 API | `protocol/api` schema；`change_log` pump、bootstrap、stream、视图函数、只读 `/api/v1` | 子线程（Opus），我审授权入口 | 已合 #49、#50（我 rebase 到 #49 上；冒烟 `smoke-w2b` 18/18） |
| W2a 中继和配对 | `relay/`、主密钥、经中继的 Noise 会话、配对、设备、角色、`deploy/relay/` | 子线程（Opus），我逐行审 | 已合 #51（服务器冒烟 20/20：20 台同时配对 138 ms，往返 p95 43 ms，删设备到断开 6 ms）。`deploy/relay/` 没装；unit 的系统调用过滤在服务器上用 `systemd-run --user` 试过，node 能起、反向对照被拦 |
| W2c 客户端只读 | 连接状态机、store、渲染、页面、Electron 壳、安卓密钥模块、CI clients job | 子线程（Opus），我逐行审（设备密钥、配对、不可信渲染） | 已合 #52（clients 68/68，桌面 selftest 在 GitHub 的 Linux 上也过了）。合并前查过：服务器上的 `sbot-deploy` 和 `main` 一致，按树判断 |
| W2 验收 | 09 W2 验收清单，中继在服务器回环上 | 子线程（Opus） | 已合 #56（`smoke-w2` 56/56，服务器 7829）。过：三条配对路、私聊流式（14 段，首段比整条早 1.5 s）、工具开始结束实时、连断 5 次不重不缺、切 thread 不发请求、中继抓包 2108 条无明文、错主公钥 4404/4401、重放 4401/4400、node 四条 403、20 连接（配对 p95 157 ms、请求 p95 22 ms、一行推 20 条流最多 97 ms）、删设备 5–6 ms 断开、外部请求 0、只改 `clients/` 不重启核心（PID 没变）。待：手机扫码（手机）、公网中继抓包（公网入口）。飞书真发 11-28 过了机器人一侧（真卡片流式、测试群话题回复、审批卡和改卡，08 P9「真测」）；我真在飞书私聊说一句、经长连接进来那一步在点击清单 1。顺手修了流式打码：中文整条才出来 → 在非 ASCII 字符后也可切；私钥块分几段来时中间会漏出 → 不在块里切（我逐行审过） |


### W3 写、审批、推送

| 块 | 内容 | 谁写 | 状态 |
|---|---|---|---|
| W3 schema | 写路由、`client_ops`、审批决定、看一眼和问我、thread、在场、已读、FCM 令牌、省心 | 我 | 已合 #55 |
| W3a 主的写 | `/api/v1` 写路由、`client_ops` 幂等、审批经 `decide`、草稿和重写、thread 操作 | 子线程，我逐行审（审批、闸门、鉴权） | 已合 #60 |
| W3b 推送 | 推送通道、FCM（`fcm.enabled` 关）、在场和已读、省心 | 子线程，我审 | 已合 #62 |
| W3c 客户端 | 写层（离线排队、同一 `client_op_id` 重发、乐观覆盖、409/410 取主的）、审批卡、在场、安卓推送、桌面 `html.open` | 子线程（Opus → Neon），我逐行审 | 已合 #58（clients 95/95，根 230/230）。e2e 等 W3a |
| W3 验收 | 09 W3 验收清单，中继在服务器回环上；飞书 `shadow`；FCM 只在测试 home 里开，真发送器（JWT、错误码）对假的上游；客户端是 app 自己的 Connection、Store、Writes、Presence、PushRegistrar（`clients/app/test/smoke-client.ts`，子进程）经真中继 | 子线程（Opus） | 已合 #67（`smoke-w3` 55/55，服务器 7829，home `hub-smoke-w3-1129041401`，约 30 s；根 308/308，clients 110/110 和 typecheck 在服务器 Node 24 上过）。过：飞书和手机同时点同一张卡 6 轮（3 手机、3 飞书），每轮一个决定、最多一发，手机（409 取主的）、桌面、飞书卡一致；决定的回包丢了重发，存着的 200、一发。断网重试不重复：消息回包丢了同一 op 重发（2 次），一条 input、一个 run、一条回复；断网改名先显示、排着、联网一次。流式 17 段 / 2 s；run 进行中我再打的一句「排队」后插进这一轮（03 插话），同一个 run 接着答；停止停在 20/91 字，之后不再长，插进去没被看到的那句 `dropped`、模型没见过；插进去的那句撤回 409 取主的。正看着的 thread 和卡：直接算看过，飞书、FCM 都不响；在场看别处只计数；两端都到后台：FCM 给手机、飞书不响（D15）。令牌失效（假上游回 `UNREGISTERED`）：清令牌、记 `device_audit`、手机 store 变 `push: false`，这条和下一条改推飞书；Firebase 给了新令牌（`onToken`）后又走 FCM、飞书不响。紧急类 FCM 和飞书同发：审批、等你回、安全告警；`personal` 手机只显示「有一条私人的」、飞书只「客户端有新消息」。夜间：卡和通知只记（`night`），我的 follow-up（`night_allow`）照发两路；夜过了白天也不推，早报的事实块带上，那几行 `done`（via morning），从没单独推过。三条开着时第三条说「等你的共 3 条」（飞书和 FCM 正文一致），桌面看过一条、飞书批掉一条后，下一条说 2 条。省心：手机一键开、桌面 store 跟着、一行 `config_changes`；整理卡 `void` 不推，等你回照推两路，早报顶上「省心中 · 第 1 天」「有 1 条待整理」。`proactive_daily_cap` 设成今天已用 + 2：两条通知发、第三条进早报，审批不受限，outbox 里的 41 行不算。令牌不在任何日志行、`change_log`、`client_ops`、`outbox` 里。修了：Sentinel 告警一直走 `notify.admin` 没进 push（安全告警没有 FCM、运维告警夜里照发）→ 每条告警进 `push_queue`；流游标停在客户端收不到的行上时（`setEase` 的 `config_changes`）主要等 20 秒心跳、客户端收到心跳也不通知写层，省心按钮一直「处理中」到下一条随便什么事件 → 主当场补 `beat`、store 在 `beat` 前进时通知（各带测试）。`test-home.sh` 加 `SBOT_SRC`（用自己的一份代码，不碰共用的 `~/sbot-dev/app`）。待测（手机）：真 FCM 到手机、通知点开；飞书真点卡（点击清单） |

### W4 任务和节点

| 块 | 内容 | 谁写 | 状态 |
|---|---|---|---|
| W4 schema | `/node/v1` 的会话、统一事件、权限、工具调用、CI、worktree；客户端的任务、节点实体 | 我 | 已合 #54 |
| W4a 主的任务和节点 | 任务、节点登记、会话、权限转审批 | 子线程，我逐行审（节点权限） | 已合 #61 |
| W4b 节点 | `node/`、ACP、沙箱、`deploy/node/`（写好不装） | 子线程，我逐行审 | 已合 #64（服务器冒烟 `smoke-w4b` 33/33，7830）。`deploy/node/` 没装 |
| W4 客户端 | 任务 thread、步骤、diff、节点页 | 子线程，我审 | 已合 #63 |
| W4 验收 | 09 W4 验收清单：真节点 CLI + 假 Codex/pi/ACP + 假 `gh`，中继在服务器回环上；真 agent 是 Mac 上的 Claude Code | 子线程（Opus） | 已合 #66（`smoke-w4` 66/66，服务器 7829，home `hub-smoke-w4-1129040701`；`smoke-w4-live` 14/14，7831，home `hub-smoke-w4-live-1129040322`）。过：派活后步骤、运行中 diff、定稿 diff 实时到客户端（客户端经中继拉 blob）；权限 → 看一眼卡（只有「这次」）→ 我答「这次可以」生效、「不行」生效、卡开着只发一句话算拒（`code:owner_message`）且这句插进本轮；插话 Codex、pi 本轮生效，ACP 回 `{applied:false, queued:true}`、`queued_steers` 1、下一轮带上；杀节点（跑着、卡开着各一次）→ `waiting_node` → 重启 → `interrupted`「需要你处理」、卡作废 → 我说一句同一 session 续上；PR CI 换 3 个 head 连红 → 同一 session 醒 3 次、第 3 次进 push_queue 通知、同一 head 不再醒；额度 → 排到重置时刻、主自己的调度器到点续同一 session 并通知；主换 sha → 节点自己拉、验在 main 上、建、自检、换、过 30 s 试用期；起来就崩的版本 6 s 退回、连不上主的 30 s 试用期满退回（共 34 s）、管理通知、不再试；不在 main 上的拒升；节点钥匙打 `/api/v1` 6 条全 403、冒充 client 被拒（4401）；临时起的 sbot MCP 没钥匙 403；`usage.source = node`（11 行）；中继抓包 1132 条无明文。真 Claude Code（Mac，sonnet，临时目录和临时 `CLAUDE_CONFIG_DIR`，`ssh -L` 进 7831，没装服务、没碰本机 Claude 配置，完了停进程删钥匙）：派活、Read/Edit 步骤实时、两张 Edit 卡答「这次可以」、插话本轮生效（diff 里有插的那句）、定稿 diff +6 行、`usage.source = node`、收尾后没有悬着的卡和步骤。修了：Claude 插话（`"next"` 压到轮末、主收尾后自己再跑一轮、卡悬着 → `"now"` + 按欠的 `result` 收轮）；sbot MCP 的会话钥匙上了 Claude Code 命令行 → `mcpServersDelivery: "initialize"`；`deploy/node/install.sh` 重装不换版本（`mv -f` 跟进了目标链接）。待测（手机）：手机上派活、答卡、插话（没有 adb；同一套 `Connection`/`Store`/`makeActions` 在 Mac 上经真中继走过） |

### W5 读参觉改、它自己

| 块 | 内容 | 谁写 | 状态 |
|---|---|---|---|
| W5 schema | 读参觉改、它自己的 `/api/v1`，P5 功能对照清单，主模块表 | 我 | 已合 #69 |
| W5a 主的读参觉改 | 账本路由、R1 守卫、身体三条输入、镜头和复盘的任务 | 子线程 | 已合 #72 |
| W5b 主的它自己 | 学到的和否决、improve 提案、两周回看和回滚、状态和设置、配置和密钥编辑 | 子线程 | 已合 #70 |
| W5c 客户端 | 读参觉改和它自己的页（P5 55 行） | 子线程 | 已合 #71 |
| W5d | 镜头运行器、dream、体检报告解析 | 子线程 | 已合 #73 |
| W5 验收 | 09 W5 验收清单，中继在服务器回环上；飞书 `shadow`；假模型上游；客户端是 app 自己的 Connection、Store、Writes 和 `src/w5/`（`smoke-client.ts` 子进程，手机、桌面两台）经真中继 | 子线程（Opus） | 已合 #74。当时 `smoke-w5` 50 步：过 46、等 W5d 3、待测（真机）1、✗ 0，服务器 7829，home `hub-smoke-w5-1129063514`，约 1 分钟；根 349/349（服务器上 348，`hub boots` 那条撞上已占的 7811，和本 PR 无关），clients 133/133 和 typecheck 在服务器 Node 24 上过。P5 55 行：50 行过，#28、#30、#33、#47 各有一部分等 W5d（问一卦出结果、排盘、dream 本身、今日一卦），#54 的解析等 W5d、安卓原生部分待测（真机），逐行见 07 表。P6：一句话立刻入账；PDF 1.2 MB 三片经中继上传，原件在 0700 的私有区，确认前不进 `self/body/`，确认后入账；Health Connect 默认关，关着 0 次要权限、0 次读、主拒 `sync/days`、0 行；开后 14 天、再同步不加行、关后不再读。R1：定时任务起的周复盘（src `job@review_week`），`memory_read self/practice.md` 被守卫拒，`self_page` 不给，请求里没有整份；我的飞书私聊、客户端线程同一个 `self_page` 读到整份。学到的：否决前在主对话提示里；手机否决，桌面跟上，写不回来；之后 3 个请求（线程两轮、私聊一轮）都没有，`learnedSection` 各组合都没有。提案：B 级卡到客户端，手机批，上线，agent-home 改了；时钟拨到 +14 天出复查卡（早一分钟不出），手机一键回滚，文件复原。密钥：客户端 PUT 后只在 `secrets.env`（0600，带引号写）；home 里其余每个文件（含 db、WAL、shm）、每张表、主和中继日志、管理通知（只有名字）、两台客户端的 store 和写层，都找不到那个虚构值；清掉生效。修了早报抛错、`status=decided` 两处（见 ※） |
| W5 收尾 | 补跑等 W5d 的 #28、#30、#33、#47、#54（解析）；现在跑失败看得见；命盘页「整份」 | 子线程 | 待合 #75。`smoke-w5` 50 步：过 49、待测（真机）1、✗ 0，服务器 7829，home `hub-smoke-w5-1129070153`；根 359/359（本机），clients 134/134 和 typecheck 在服务器 Node 24 上过。起卦、排盘用插件的脚本，模型和 Claude Code 是替身。P5 55 行里只剩 #54 的安卓原生部分待测（真机） |

### W6 重建演练

| 块 | 内容 | 谁写 | 状态 |
|---|---|---|---|
| W6a 导入 | `sbot import config --pick`、`plan`、`run`、`verify`，全程 `system@import` 静默 | 子线程 | 已合 #76 |
| W6b 演练 | 近 7 天窗口：`--pick` 不留 outbox 行、`verify` 按窗口对、导入期间告警压住、`tiers.bulk`、`thinking_budget`、plan 按实测估、Observer 不再每 30 s 拉群列表 | 子线程（Opus） | 待合（这个 PR）。服务器上四个一次性 home（A light、B 不跑、C Qwen 不限思考、D Qwen 预算 2048），同一份旧库副本，`shadow`，任务全关。D：plan 6528 条、估 0.75（旧先验），实际 0.12 美元，1254 条分拣只 15 条按规则，276 次调用 0 次空，run 49 分钟；C 88% 按规则；A 网关 Claude 登录过期，几乎全按规则。C、D 的 outbox、push_queue run 前后都是 0；`shadow` 日志只有群开关卡（已修）。对账 ✗ 三行：消息条数（新的多，13 个会话少 196 条）、旧库开着的要我回（D 47 条对上 42）、花费（先验 -84%，换实测后 0%）。逐行见 08。根测试、`tsc`、leak-guard 过 |
