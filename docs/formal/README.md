# Formal Verification Specs (TLA+ / TLC 2.19)

本目录归档 UnTread 核心分布式与异步状态机的 **6 套 TLA+ 形式化规范**及对应的 `*_fixed.cfg` 验证配置。

所有规范均已使用 Leslie Lamport 官方 **TLC2 Version 2.19**（`tla2tools.jar`）在**开启默认死锁检测（不使用 `-deadlock`）**的情况下完成穷举验证：
- 先以现网逻辑逐项复现 **19 条最小反例路径**（含时序活性违例与死锁反例，以及 2 条由 TLC 穷举自行揭露的新竞态 BUG-05B / BUG-08B）；
- 6 套规范均仅在合法业务终态提供显式 `Terminated` stuttering 自环，并全部配置了弱/强公平性与真实 Temporal Liveness 属性；
- 修复写入代码与模型后，6 套 `*_fixed.cfg` 全状态空间穷举均达到 **0 Safety 违例、0 Temporal Liveness 违例、0 死锁**。

## 复跑环境与命令

### 1. 安装 Java 与 TLC 2.19

需要 JDK 17+ 与官方 `tla2tools.jar`（TLC 2.19）：

```bash
# 下载 TLA+ 工具箱发行包中的 tla2tools.jar（不要提交到仓库）
curl -fsSL -o /tmp/tla2tools.jar \
  https://github.com/tlaplus/tlaplus/releases/download/v1.8.0/tla2tools.jar
```

### 2. 复跑全部 6 套已验模型（开启死锁与活性检测）

在 `docs/formal/` 目录下执行：

```bash
cd docs/formal
for m in TaskLifecycle DispatcherInbox ApprovalOutbox ClientConnWrites AgyWarmLane ImproveRollback; do
  echo "=== Verifying ${m} ==="
  java -XX:+UseParallelGC -cp /tmp/tla2tools.jar tlc2.TLC \
    -workers auto -metadir "/tmp/tlc-meta/${m}" \
    -config "${m}_fixed.cfg" "${m}.tla"
done
```

> 注：如需单独复现某条漏洞反例，可临时将对应配置中的 `CONSTANT BugMode = "fixed"` 改为模型顶部注释列出的漏洞标识（如 `"bug11a"`、`"bug05b"`），运行 TLC 即可输出最小反例 trace。

## 6 套模型穷举验证统计（`BugMode = "fixed"`，无 `-deadlock`）

| 模型文件 | 建模模块 | 验证属性 | 生成状态 | 不同状态 | 搜索深度 | TLC 结论 |
|---|---|---|---|---|---|---|
| `TaskLifecycle.tla` | 分布式任务引擎 × 节点会话 × Worktree × 权限卡 | `Safety` + `Liveness_InFlightAndWaitingSettle` + 无死锁 | 1875 | 620 | 19 | 0 错误（Safety + Liveness + Deadlock 全通过） |
| `DispatcherInbox.tla` | Hub 收件箱 × 调度器 × `/new` 屏障 | `Safety` + `Liveness_AllInputsEventuallyComplete` + 无死锁 | 107 | 61 | 12 | 0 错误（Safety + Liveness + Deadlock 全通过） |
| `ApprovalOutbox.tla` | 审批卡 × 改稿（Redraft）× 决定 × 发件箱 | `Safety` + `Liveness_RedraftAndOutboxSettle` + 无死锁 | 60 | 35 | 7 | 0 错误（Safety + Liveness + Deadlock 全通过） |
| `ClientConnWrites.tla` | 客户端 Noise NK 连接 × Sync/Reset × 离线写队列 | `Safety` + `Liveness_SyncEventuallyExitsStall` + `Liveness_ReconnectReachesLive` + `Liveness_WriteEventuallySettles` + 无死锁 | 168 | 111 | 10 | 0 错误（Safety + Liveness + Deadlock 全通过） |
| `AgyWarmLane.tla` | Hub Agy-ACP 热通道 × `/new` 换代 × 原生权限等待器 | `Safety` + `Liveness_WaiterAndRotation` + 无死锁 | 21 | 16 | 8 | 0 错误（Safety + Liveness + Deadlock 全通过） |
| `ImproveRollback.tla` | 自我改进提案 × Tier-C 回滚循环 | `Safety` + `Liveness_RollbackEventuallyTerminates` + 无死锁 | 8 | 5 | 3 | 0 错误（Safety + Liveness + Deadlock 全通过） |

## 19 处已修复漏洞与 Issue 映射

### Batch A — Issue #178（`TaskLifecycle.tla`，8 处）

| 漏洞 ID | 关键源码 | 违背的不变量 / 根因摘要 | 对应修复方向 |
|---|---|---|---|
| **BUG-01** | `hub/src/tasks/engine-session.ts`、`engine-finish.ts` | `openTaskSession` 在途被 `cancelTask` 后仍落库 `proc='live'` 与 `worktrees.state='in_use'` | 写库事务内复查 `status === 'cancelled'`，若已取消立即中断并释放节点会话 |
| **BUG-02** | `hub/src/tasks/engine-session.ts` | `sendTaskTurn` 失败回滚缺状态守卫，可复活已 `cancelled` / `done` 任务 | 回滚 SQL 强制增加 `AND status = 'running'` |
| **BUG-03** | `hub/src/tasks/engine-finish.ts` | `cleanupTaskWorktree` 允许 `deleting` 重入，并发失败后永久锁死在 `deleting` | 仅允许 `state = 'kept'` 原子 CAS 抢占，失败统一回滚回 `kept` |
| **BUG-04** | `hub/src/tasks/engine-finish.ts`、`engine-session.ts` | 配额恢复续跑预写 `status = 'done'`，发轮失败回滚成假完成 | 不预写 `done`，传显式 `rollbackStatus = 'interrupted'` |
| **BUG-05A** | `hub/src/tasks/engine-finish.ts` | `handleNodeReconcile` 用旧 `was === 'waiting'` 覆盖节点实时 `idle`，任务永久死锁 | 节点已上报实时状态时以 `s.state` 为准 |
| **BUG-05B** ★ | `hub/src/tasks/engine-finish.ts` | TLC 新检出：`openTaskSession`/`sendTaskTurn` 在途断线瞬时重连，reconcile 见 `idle` 误标 `done` | 维护 `inFlightOps` 集合，reconcile 跳过在途任务交由 RPC 自身收口 |
| **BUG-06** | `hub/src/tasks/engine-events.ts`、`engine.ts` | `deliverApprovalAnswer`/`steer` 在 `await` 后沿用过期快照覆盖已终结任务 | 全部改用带状态前置条件的 SQL 更新 |
| **BUG-07** | `node/src/sessions.ts` | Node `turn()` 抛错把 `s.state` 留在 `running` 致永久 409；`stale` 拒批后未复位 `running` | `turn()` 加互斥与 `try/catch` 复位；`stale` 拒批后同步复查并复位状态 |

### Batch B — Issue #179（`DispatcherInbox.tla`、`ApprovalOutbox.tla`、`AgyWarmLane.tla`、`ImproveRollback.tla`，7 处）

| 漏洞 ID | 模型 | 关键源码 | 违背的不变量 / 根因摘要 | 对应修复方向 |
|---|---|---|---|---|
| **BUG-08A** | `DispatcherInbox.tla` | `hub/src/dispatch.ts` | `#steer()` 未过滤待执行 `/new` 屏障，新话题消息插队注入旧会话 | `#steer()` 复用 `AND id < cmd` 屏障条件 |
| **BUG-08B** ★ | `DispatcherInbox.tla` | `hub/src/dispatch.ts` | TLC 新检出：空闲通道先执行 `/new` 越过早于 `/new` 的旧消息提前换代 | `#command(/new)` 检查早于本命令的未处理输入，存在则延后换代 |
| **BUG-09** | `DispatcherInbox.tla` | `hub/src/dispatch.ts` | `#execute()` 进入 `try` 前的准备工作抛错，遗弃 `inbox='processing'` / `runs='running'` | 全部准备工作纳入 `try/catch/finally` 安全收口 |
| **BUG-10** | `ApprovalOutbox.tla` | `hub/src/approvals.ts`、`hub/src/triage/triage.ts` | 改稿期间原审批卡已批准/作废，改稿结束仍新建第 2 张 `pending` 发送卡致双发风险 | 全链路透传 `redraft_of` 在事务内校验原卡仍 `pending`，并同步丢弃过期改稿收件箱行 |
| **BUG-13** | `AgyWarmLane.tla` | `hub/src/runner/agy-acp.ts` | `/new` 后热通道未核对 `session_ref`，复用旧 ACP 会话并泄漏 `sessionAllow` 权限缓存 | 命中热通道时核对 `session_ref === "agy:" + existingLane.sessionId`，不匹配即销毁重建 |
| **BUG-14** | `AgyWarmLane.tla` | `hub/src/runner/agy-acp.ts` | `run()` 的 `finally` 清空 `lane.turn` 后未唤醒权限等待器，等待器与看一眼卡孤挂至超时 | `finally` 清空 `lane.turn` 后立即调用 `#wakeLaneWaiters(laneKey)` |
| **BUG-15** | `ImproveRollback.tla` | `hub/src/improve/proposals.ts` | Tier-C 回滚子提案进入 `rejected`/`expired` 后未标 `rollback_failed`，`tick()` 无限重试 | `followC()` 中回滚子提案终态失败时同事务写入 `review_json.rollback_failed` |

### Batch C — Issue #180（`ClientConnWrites.tla`，4 处）

| 漏洞 ID | 关键源码 | 违背的不变量 / 根因摘要 | 对应修复方向 |
|---|---|---|---|
| **BUG-11A** | `clients/shared/src/conn/machine.ts` | 握手后清空 `#setupTimer` 且 `#sync()` 无超时，网络黑洞永久卡死在 `sync`（时序活性违例） | 为 `#sync()` 增加 `#syncTimer` 看门狗（启动与 `reset` 重同步时重置，`live` / `#dropSocket()` 清理），超时触发 `#fail(gen, "sync timeout")` 进入 `retry` |
| **BUG-11B** | `clients/shared/src/conn/machine.ts` | 并发 `reset` 触发重叠 `#sync()` 缺 `#syncGen` 守卫，旧 `bootstrap` 覆盖更新的 `live` Store | 引入单调 `#syncGen`（`#sync`/`reset`/`#dropSocket` 递增），每次 `await` 后校验 `gen === this.#gen && syncGen === this.#syncGen` |
| **BUG-12A** | `clients/shared/src/conn/writes.ts` | `sensitive: true` 写操作在途断线回退为 `queued`，明文密钥滞留内存并重连静默重发 | `#send()` reject 回调对 `op.sensitive` 立即清零 `op.body = null`、撤销 overlay、置 `failed` 并 settle Promise，严禁回退 `queued` |
| **BUG-12B** | `clients/shared/src/conn/writes.ts` | 连接保持 `live`（`#liveGen === sentGen`）时 `request()` reject，写操作与乐观层永久滞留 `queued` | reject 回调检测到 `this.#conn.live && this.#liveGen === sentGen` 时直接撤销 overlay、置 `failed` 并 settle Promise |

> 标注 `★` 的 BUG-05B 与 BUG-08B 为 TLC 2.19 在校验初版 `fixed` 模型时自行反推出反例、回查源码坐实的并发竞态漏洞。
