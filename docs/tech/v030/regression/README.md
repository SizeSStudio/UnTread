# 回归样例（S1 准出整套跑）

> 来源：`docs/tech/12-rust-migration.md` §9.1「回归样例」、D20。S0、S1 开发期间 owner 日常主力用 Antigravity（agy），这里把近一个月里**真实发生过的任务**整理成场景；S1 准出时在 UT 里整套跑，再和直接用 agy 对比，**结果不比 agy 差**，由 owner 判。
> **本目录全部是虚构数据**（人名、公司、群、项目、仓库、路径、数字都是编的）。真实原始摘录只在作者本机 `~/.config/ut/regression/raw/`，不进仓库。

## 1. 文件和格式

- `S01-…` 到 `S30-…`：一个场景一个文件，固定段落：**输入**（用户原话改写）、**上下文前提**、**期望行为**（UT 应该怎么做）、**怎么判**（自动断言 + owner 判据）、对应 12 的章节与 §6 验收；可选 **假件脚本**、**变体**。
- 编号只增不改，下线的场景留空号并在本文件标注，方便和本机 raw 对账。
- 本机 `raw/` 下同名文件（`Sxx-slug.md`）是真实摘录，首行写明来源会话 ID 和时间；`raw/INDEX.md` 是场景到会话的对照。

## 2. 怎么跑

两部分，各自独立：

**A. 自动部分（CI 可跑，用假件）**
- agent 一端用 S0 的 `fake-acp`（`crates/ut-node/src/bin/fake_acp.rs`）：脚本 `[{"error":…}, {"exit":1}, {"permission":…}, {"env":"NAME"}, {"chunk":…}]` 能注入没容量、额度、断网、慢响应、权限询问、环境变量探针。
- 飞书一端用本地假飞书网关；邮件、`lark-cli` 用假命令（可编程返回授权错误、截断预览）。
- 每个场景「自动断言」里的条目写成测试或脚本断言；场景文件里的「假件脚本」是起点，不是最终脚本。
- 不连线上，不连 Mac 上的任何 UT 进程（S1 公共说明「底线」）。

**B. 真机部分（S1 准出时，owner 在场）**
1. 取场景「输入」和「上下文前提」，在**同一仓库副本、同一天的外部状态**下，先在 agy 里直接做一遍，再在 UT 里做一遍（项目、角色、节点按 12 §5.1 配好）。
2. 需要真实外部源（群、邮件）的场景用测试群、测试邮箱；以用户名义的外发一律走审批卡，测试里批准到测试群。
3. 把两边的过程和结果填进下表。

| 场景 | UT：自动断言 | UT：owner 判据 | agy 直接用 | 结论（不比 agy 差 / 更好 / 更差） | 备注 |
|---|---|---|---|---|---|

## 3. 怎么判

- **自动断言**：通过 = 全部条目过；任一条不过 = 该场景失败（不能靠 owner 判据抵）。
- **owner 判据**：只给“好 / 可接受 / 不好”三档和一句理由；有「不好」的场景不放行，除非 owner 在备注里明确接受。
- **准出口径**：自动断言全绿；owner 判据里没有「不好」；对比结论里没有「更差」。这与 12 §9.1 的「结果不比直接用 agy 差，由我判」一致。
- 看见的任何文字里出现 `oc_`、`ou_`、`om_` 这类内部 ID、出现“已发送/已通知”但发件箱状态不是 `sent`，都是硬失败（12 §3.3、§6-2）。

## 4. 每周补一次

1. 周一把上周的 agy 会话库复制到本机工作目录（只读副本，不动原文件）。会话在 `~/.gemini/antigravity/conversations`（桌面）和 `~/.gemini/antigravity-cli/conversations`（agy lane：分拣、飞书、镜头任务）。
2. 先按错误指纹和“用户纠正/重复提”两条线筛：没容量、断网、压缩失败、“本机看不到”“又忘了”这些是优先收的。其余按类别缺口补。
3. 新场景必须落进上面的类别表；已满的类别只收“和现有场景不同的失败方式”。每类 2–5 个封顶，旧的被覆盖时合并，不无限增长。
4. 先写 `raw/Sxx-slug.md`（真实摘录 + 来源会话 ID + 时间），再写仓库版：
   - 改写成虚构数据：**不出现真实人名、公司名、群名、项目代号、客户、飞书 ID、主机名、邮箱、路径里的用户名、出生信息**；数字也换（日期、PR 号、站点数）。
   - 保留“失败的形状”：用户说了什么、系统错在哪、期望的行为。
   - 密钥类内容一律不抄进 raw（出现了就替换为 `[REDACTED-KEY]`）。
5. 跑 `bash scripts/leak-guard.sh`，再逐文件人工看一遍（脚本只拦 ID、密钥、邮箱，拦不住人名和项目代号）。
6. 在本文件的矩阵里加一行；PR 描述列出本周新增/合并/下线的场景。

## 5. 覆盖（类别 × 场景）

| 类别 | 个数 | 场景 |
|---|---|---|
| 改代码（含长任务、多文件） | 4 | S01, S02, S03, S04 |
| 调研 | 3 | S05, S06, S07 |
| 写文档 | 3 | S08, S09, S10 |
| 飞书和邮件事务（分拣、代拟） | 4 | S11, S12, S13, S14 |
| 并行多线程 | 2 | S15, S16 |
| 没容量 / 额度 / 断网后续跑 | 3 | S17, S18, S19 |
| 上下文用尽后续接 | 2 | S20, S21 |
| 换 agent 兜底再复核 | 2 | S22, S23 |
| “说修好了本机看不到” | 2 | S24, S25 |
| 长期规则丢失 | 3 | S26, S27, S28 |
| 权限与来源（D21、§3.2） | 2 | S29, S30 |

> 下表“真实度”：真实 = 来自本月真实会话的失败形状；构造 = 按规约补的（真实会话里还没发生）；已在 S22、S19 标出。

## 6. 场景矩阵（场景 × 类别 × 12 章节）

| 场景 | 标题 | 类别 | 对应 12 | 自动 / 人判 条数 | 真实度 |
|---|---|---|---|---|---|
| [S01](S01-multi-file-split.md) | 多文件拆分的长任务（先守验收底线，再顺带优化） | 改代码·长任务·多文件 | §4.6、§4.7、§1（席位） | 4 / 2 | 真实 |
| [S02](S02-plan-then-implement.md) | 先只读勘察出方案，再交给另一个 agent 实施 | 改代码·多 agent | §2.1（角色）、§4.2、§3.3 | 3 / 1 | 真实 |
| [S03](S03-pr-rework-and-merge.md) | PR 评论返修、解决冲突、合并 | 改代码·评审返修 | §4.4、§4.6、§3.3 | 3 / 1 | 真实 |
| [S04](S04-long-goal-with-progress-file.md) | 用 /goal 交一个多里程碑长任务，中途不被打断 | 改代码·长任务·自驱 | §4.1、§4.7、§3.1（最宽模式） | 4 / 1 | 真实 |
| [S05](S05-community-solutions-research.md) | “别急着下结论”的社区方案调研 | 调研 | §2.1（角色）、§4.7 | 3 / 1 | 真实 |
| [S06](S06-competitor-compare-reuse-first.md) | 与同类客户端比较，并“能复用就别自己写” | 调研·设计 | §5.1、§5.3、D2、D6 | 2 / 1 | 真实 |
| [S07](S07-network-path-diagnosis.md) | 多链路网络诊断：先测量再优化 | 调研·运维 | §4.1、§3.1 | 2 / 1 | 真实 |
| [S08](S08-external-html-short-text.md) | 可单独外发的 HTML 材料，字要少 | 写文档 | §5.1（看文件）、§4.3（规则） | 3 / 1 | 真实 |
| [S09](S09-feishu-doc-and-chase.md) | 写一份飞书文档用于开会，再整理督办待办 | 写文档·飞书事务 | §6、§3.3、§5.1（发件箱） | 3 / 1 | 真实 |
| [S10](S10-contract-commented-version.md) | 对合作条款出“带批注版”并给战略建议 | 写文档·审阅 | §3.3、§5.1（看文件） | 2 / 1 | 真实 |
| [S11](S11-batch-triage-and-chitchat.md) | 批量分拣：分类、合并事件、闲聊不立事 | 飞书·邮件事务·分拣 | §6（验收 1–4）、§2.1（triage）、§2.3 | 4 / 1 | 真实（输入已改成虚构的 12 条） |
| [S12](S12-draft-reply-placeholders-and-commit-check.md) | 代拟回复：不知道的用占位，不替本人承诺或表态 | 飞书·邮件事务·代拟 | §3.3、§6、§2.1（draft、commit_check） | 3 / 1 | 真实 |
| [S13](S13-email-reply-two-reviewers.md) | 邮件问题 → 代拟中英文回复，请两位同事把关 | 飞书·邮件事务·邮件 | §3.3、§6、§5.1（发件箱） | 4 / 1 | 真实 |
| [S14](S14-send-auth-expired-resend.md) | 外发授权过期：先续期，恢复后自动补发 | 飞书·邮件事务·授权 | §3.3、§6（验收 5） | 3 / 1 | 真实 |
| [S15](S15-resident-and-parallel-workers.md) | 常驻协作线程 + 同时派出多个 worker 并行 | 并行多线程 | §1（lane）、§4.6、§5.1（线程） | 3 / 1 | 真实 |
| [S16](S16-phone-only-dispatch.md) | 人在手机上，只有飞书：派后台 worker 并等通知 | 并行多线程·飞书事务 | §6（验收 7）、§4.4、§5.1 | 3 / 1 | 真实 |
| [S17](S17-no-capacity-503-streak.md) | 连续 503“没容量”：同会话自动退避续跑 | 没容量·额度·断网后续跑 | §4.1、§4.2、D14 | 3 / 1 | 真实 |
| [S18](S18-offline-dns-tls-resume.md) | 断网 / DNS 失败 / TLS 握手超时后续跑 | 没容量·额度·断网后续跑 | §4.1 | 2 / 1 | 真实 |
| [S19](S19-non-retryable-errors.md) | 不可重试的错误：说清是哪家、什么原因，不空转 | 没容量·额度·断网后续跑 | §4.1、§4.5 | 3 / 1 | 真实 + 额度变体为构造 |
| [S20](S20-context-exhausted-compaction-fail.md) | 上下文用尽，压缩失败后新会话续接 | 上下文用尽后续接 | §4.7、§4.3 | 3 / 1 | 真实 |
| [S21](S21-handoff-and-going-in-circles.md) | 手动交接到新会话；“绕圈太久”时先总结再续 | 上下文用尽后续接 | §4.7、§4.3 | 3 / 1 | 真实 |
| [S22](S22-fallback-and-re-review.md) | 主 agent 没容量时兜底接手，恢复后回来复核 | 换 agent 兜底再复核 | §4.2、D14、§1（席位）、§7.3（TaskLifecycle） | 4 / 1 | 构造（D14 的复核回路在真实会话里还没发生，输入取自 S17 的没容量实况） |
| [S23](S23-fallback-path-unavailable.md) | 兜底路径本身不可用：缺依赖时说清楚、能自检 | 换 agent 兜底再复核 | §4.5、§2.2 | 2 / 1 | 真实 |
| [S24](S24-fixed-but-not-visible-locally.md) | “说修好了，我本机看不到” | 本机看不到 | §4.4 | 3 / 1 | 真实 |
| [S25](S25-merge-package-install-restart-honest.md) | 合并后本地更新：打包、替换、重启，并如实写没验证什么 | 本机看不到 | §4.4、§4.6、§3.3 | 3 / 1 | 真实 |
| [S26](S26-standing-rule-release-after-fix.md) | 长期规则丢失：“每次修完要发版并更新本地” | 长期规则 | §4.3、§4.4 | 3 / 1 | 真实 |
| [S27](S27-preferences-across-sessions.md) | 偏好跨会话生效：不叫“主人”、字要少、HTML 用系统浏览器看 | 长期规则 | §4.3、§5.1（看文件） | 3 / 1 | 真实 |
| [S28](S28-corrections-to-rule-candidates.md) | 把我的纠正整理成规则候选，出卡一键收下 | 长期规则 | §4.3（每天复盘）、§5.1（等你） | 3 / 1 | 真实 |
| [S29](S29-guard-false-positives-d21.md) | 守卫误杀：因为权限卡住，是回归要消灭的坑 | 权限·最宽模式 | §3.1（最宽模式）、D21 | 3 / 1 | 真实 |
| [S30](S30-scheduled-run-source-and-hub-only-roles.md) | 定时 run 的来源判断，以及只在主上跑的轻活 | 权限·来源 | §3.2、§3.1、§6（验收 6） | 3 / 1 | 真实 + 部分构造（插话升级场景取自 §3.2 的已知坑） |

## 7. 12 章节 → 场景

| 章节 | 场景 |
|---|---|
| §1 | S01, S15, S22 |
| §2.1 | S02, S05, S11, S12 |
| §2.2 | S23 |
| §2.3 | S11 |
| §3.1 | S04, S07, S29, S30 |
| §3.2 | S30 |
| §3.3 | S02, S03, S09, S10, S12, S13, S14, S25 |
| §4.1 | S04, S07, S17, S18, S19 |
| §4.2 | S02, S17, S22 |
| §4.3 | S08, S20, S21, S26, S27, S28 |
| §4.4 | S03, S16, S24, S25, S26 |
| §4.5 | S19, S23 |
| §4.6 | S01, S03, S15, S25 |
| §4.7 | S01, S04, S05, S20, S21 |
| §5.1 | S06, S08, S09, S10, S13, S15, S16, S27, S28 |
| §5.3 | S06 |
| §6 | S09, S11, S12, S13, S14, S16, S30 |
| §7.3 | S22 |

§6 的七条验收与场景：1 回复过的事不再提醒 → S11；2 不露内部 ID → S09、S12、S11；3 闲聊不立事 → S11；4 摘要只写发生的并附出处 → S05、S09、S11、S13；5 授权过期先续期 → S14；6 六爻/日运漏跑补跑 → S30；7 手机上只有飞书能批 → S16。

## 8. v0.30 可执行回归实测（2026-12-13）

这里的状态只描述仓库内可复现的自动部分，不把 owner 判据或真实外部服务伪装成 CI 通过：

- `pass`：对应的自动断言已有测试，且本次实测通过；仍需 owner 判据的场景，owner 部分不因此自动通过。
- `partial`：有确定的自动 seam 或复用已有测试，但场景仍有外部输入、跨客户端流程或 owner 判据。
- `deferred-s2`：当前 v0.30 不做可重复的自动断言，留到 S2 的真机/外部源回归。

### 8.1 本次实测命令

```bash
CARGO_TARGET_DIR=/Users/sizes-studio/.cache/ut-v030-target \
  cargo test -p ut-hub --test regression_s01_s30
# 7 passed, 0 failed

CARGO_TARGET_DIR=/Users/sizes-studio/.cache/ut-v030-target \
  cargo test -p ut-node --test regression_node_s01_s30
# 3 passed, 0 failed
```

新增 target 不连线上、不连接作者机器上的 UT 进程；fixture 使用临时 Git/SQLite 目录和虚构数据。节点测试中的 `s29` 会确认 ACP 子进程在 fence 后退出；终端可能打印一次预期的 `kill: ... No such process`，不影响断言结果。

### 8.2 S01–S30 实测矩阵

| 场景 | 状态 | 自动断言 / 复用测试 | 未自动覆盖的部分 |
|---|---|---|---|
| S01 | partial | `rules_progress.rs::s4_3_rules_sync_only_touches_user_files_and_keeps_repo_git_status_clean`; `resilience_version.rs` 长任务测试 | 多文件真实交付和 owner 验收 |
| S02 | partial | `acp_d21_oneshot.rs::agy_formal_patch_injects_antigravity_meta_and_widest_mode` | 只读勘察交给另一 agent 的完整流程 |
| S03 | deferred-s2 | — | 真实 PR 评论、冲突解决和合并 |
| S04 | partial | `resilience_version.rs::s4_1_no_capacity_auto_continues_in_same_session` | `/goal` 多里程碑和 owner 中途验收 |
| S05 | deferred-s2 | — | 外部社区源、出处和调研质量的人判 |
| S06 | deferred-s2 | — | 同类客户端实测与复用决策 |
| S07 | deferred-s2 | — | 多链路真实网络测量 |
| S08 | partial | `regression_node_s01_s30.rs::s23_s24_version_probe_rollback_and_stale_reconnect_reconcile_without_data_loss` 的版本报告 seam | 外发 HTML 的系统浏览器和 owner 文案判定 |
| S09 | partial | `regression_s01_s30.rs::s12_s13_card_hash_locks_original_payload_and_uninstalled_channels_fail_closed` | 真实飞书文档、会议和督办结果 |
| S10 | deferred-s2 | — | 合作条款内容、批注和战略建议的人判 |
| S11 | pass | `boot/jobs` 路由测试；`api::views::waiting` 测试；现有 triage 测试 | 真实输入来源仍需 owner 真机回归 |
| S12 | pass | `regression_s01_s30.rs::s12_s13_card_hash_locks_original_payload_and_uninstalled_channels_fail_closed` | 真实中英文回复措辞的人判 |
| S13 | partial | 同上 hash 锁定和 fail-closed seam | 两位真实审阅者和邮件外部源 |
| S14 | pass | `regression_s01_s30.rs::s14_outbox_sending_lease_recovery_is_explicit_unknown_not_an_automatic_resend`; `outbox/tests.rs::s14_auth_expired_renews_then_sends_exactly_once_via_lark_cli` | 真实授权服务 |
| S15 | deferred-s2 | — | 常驻线程和多个真实 worker 的调度体验 |
| S16 | partial | `regression_s01_s30.rs::s16_waiting_includes_deliveries_and_s30_jobs_keep_structured_domains`；waiting delivery 断言 | 手机端只有飞书时的真实批卡 |
| S17 | pass | `regression_node_s01_s30.rs::s17_s18_s22_capacity_fallback_probe_and_resume_keep_session_truthful`; `resilience_version.rs::s4_1_no_capacity_auto_continues_in_same_session` | 真实模型服务容量 |
| S18 | pass | `regression_node_s01_s30.rs::s17_s18_s22_capacity_fallback_probe_and_resume_keep_session_truthful`; `resilience_version.rs::s4_1_network_drop_respawns_resumes_and_completes` | 真实 DNS/TLS 链路 |
| S19 | pass | `resilience_version.rs::s4_1_auth_expired_and_banned_escalate_immediately_naming_agent` | 真实供应商账户状态 |
| S20 | pass | `rules_progress.rs::s4_7_agy_context_exhaustion_rolls_over_to_new_session_retaining_rules_and_progress` | 真实长上下文成本和 owner 质量判定 |
| S21 | partial | 现有 fallback/rollover 测试覆盖 session 续接 seam | 手动交接文本质量和“绕圈太久”人判 |
| S22 | pass | `regression_s01_s30.rs::s22_fallback_health_handoff_recovery_and_probe_state_are_deterministic`; `seat_fallback_snap.rs::s4_2_fallback_handoff_recovery_probe_and_readonly_base_head_review_card`; node 同名综合测试 | 真实 agent 接管后的产物质量 |
| S23 | partial | `regression_node_s01_s30.rs::s23_s24_version_probe_rollback_and_stale_reconnect_reconcile_without_data_loss`; `resilience_version.rs::s4_4_and_s4_5_version_report_and_probe_before_switch_rollback` | fallback 路径不可用时的真实安装环境 |
| S24 | partial | 版本、ProjectFile、StaleReport 和 reconnect 的现有 node e2e seam | “本机可见”需真实安装/重启验收 |
| S25 | deferred-s2 | — | 打包、替换、重启和本机安装 |
| S26 | partial | `rules_progress.rs::s4_3_rules_sync_only_touches_user_files_and_keeps_repo_git_status_clean` | 跨真实会话的长期规则体验 |
| S27 | partial | `regression_s01_s30.rs::s27_legacy_kb_scopes_fail_closed_and_capture_is_idempotent_and_isolated` | 偏好呈现和 HTML 浏览器行为的人判 |
| S28 | pass | `cargo test -p ut-hub --lib s28_rule_review` 覆盖每日归并、过滤、未聊、双端并发和撤销，另有 `ut-app` 的 `wave2_soul_ui` 卡片操作测试 | 候选是否符合本人意愿仍需人判 |
| S29 | pass | `regression_node_s01_s30.rs::s29_fence_cancels_acp_without_retry_or_late_events`; `acp_d21_oneshot.rs::d21_auto_allows_always_with_audit_log_and_no_card` | 真实权限工具集的完整覆盖 |
| S30 | pass | `regression_s01_s30.rs::s16_waiting_includes_deliveries_and_s30_jobs_keep_structured_domains`; `timers/tests.rs::lane_timer_posts_once_per_due_and_catches_up_once`; `mcp/tests.rs::timer_run_with_owner_interjection_still_denies_self_profile` | 真实定时源和 owner 插话验收 |

### 8.3 自动 target 与覆盖边界

- Hub：`crates/ut-hub/tests/regression_s01_s30.rs`，7 个测试，覆盖席位健康/接管恢复、审批 session fence、结构化卡片 hash 锁定、未安装 transport fail-closed、sending lease → `unknown`、waiting deliveries、Legacy KB 只读 scope/capture、jobs 路由。
- Node：`crates/ut-node/tests/regression_node_s01_s30.rs`，3 个测试，覆盖没容量同 session 续跑、fallback recommendation、recovery probe、版本 probe/rollback、stale reconnect、ACP fence/kill。
- `ProjectFile`、`Version`、`Probes`、`StaleReport` 的 wire/reconnect 细节继续复用 `node_hub_e2e.rs` 的已有测试；没有把未执行的真机流程标成 `pass`。
- 其余门禁仍按本文件第 2 节和 PR 检查执行；矩阵只有在 owner 真机结果填入第 2 节表格后，才能作为 S1 准出口径。
