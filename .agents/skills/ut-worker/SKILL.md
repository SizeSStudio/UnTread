---
name: ut-worker
description: 一次性 Worker 会话规范：在独立 .ut-work/issue-<N> worktree 中完成单条 Issue 的实现、门禁验证与 PR 提交，严禁自合 PR 或触碰主目录，完工后用 agentapi send-message 回告 Pin 3 调度官。
---

# UT · Issue Worker（一次性执行会话）

## 铁律（开工前必读）
1. **严格 Worktree 隔离**：所有读写、构建、测试、提交**只允许**在调度官分配的 `.ut-work/issue-<N>`（分支 `ut/issue-<N>`）内进行。**严禁**在仓库主目录修改文件、切分支或操作 `.ut-work/living/`。
2. **写合分离**：**严禁**自己合并 PR、严禁删除自己的 worktree、严禁自行归档会话。收口由 Pin 3 调度官串行完成。
3. **遵守仓库与愿景红线**：开工前读 `.ut-work/living/decisions.md`、`AGENTS.md` 与对应 `docs/design/` 章节；若实现该 Issue 必须触碰 D 级权限/审批/鉴权/沙箱/LLM 代理，先如实评估并在 PR 描述最开头单独标出。

## 标准执行步骤
1. **建/进入独立 Worktree**（v0.30 Rust 重构期默认基线分支 `<base-branch>` 为 `origin/refactor/rust-v030`）：
   ```bash
   git fetch origin refactor/rust-v030
   git worktree add -b ut/issue-<N> .ut-work/issue-<N> origin/refactor/rust-v030
   cd .ut-work/issue-<N>
   ```
2. **读取上下文**：先读 `CLAUDE.md` 与 `docs/tech/12-rust-migration.md`（重点核对十大工程护栏 `G1`–`G10` 与所属 Crate 编译期边界），再 `gh issue view <N>`，定位全部相关文件与现有单测。
3. **最小完备实现**：
   - **纯 Rust 主栈（`crates/ut-*`）**：严格只修改分配给本任务的 Crate 目录，不擅自打破 `12-rust-migration.md` §3 的编译期依赖方向（`ut-hub` 仅经 `readonly` feature 用 `ut-kb`）；SQLite 严守单写 Actor + 只读池（`G3`）；大载荷走 64KiB 临时文件流式读写（`G4`）；对应 TLA+ 不变量落成状态机单测。
   - **共存期 TS 兼容**：R7 删旧前不得破坏现有 TS 测试；若维护 TS 文件仍遵守 Node >= 24 可擦除 TS 约束。
   - **公开仓铁律**：严禁写入任何真实实例 ID、邮箱、主机名、密钥或个人资料，测试一律用虚构数据。
   - 若改动了设计行为，在同一 PR 内同步更新对应 `docs/design/` 章节、`docs/DESIGN.md` 索引与 `docs/design/changelog.md`。
4. **全量门禁验证**（一组改动全部写完再统一跑）：
   ```bash
   cargo check --workspace --all-targets
   cargo test --workspace
   cargo clippy --workspace --all-targets -- -D warnings
   bash scripts/leak-guard.sh
   bash scripts/check-migrations-frozen.sh
   ```
   若触碰了 `protocol/`、`scripts/` 或既有 TS 目录，加跑：
   ```bash
   npm run typecheck && npm test && npm run import-check && npm run protocol-check
   ```
   若动了 `ut-app` 视觉或交互组件，必须补 `nsh_testing::Headless` 测试并在桌面/模拟环境实测验证范围。
5. **提交并开 PR（指向 `refactor/rust-v030`）**：
   - 整理干净 commit，push 到 `origin ut/issue-<N>`。
   - 执行 `gh pr create --base refactor/rust-v030`（**严禁在 R7 前误提向 `main`**），PR 描述写清：关联 `Closes #<N>`、对应波次与护栏、实跑验证命令与结果、是否触碰安全/D 级红线。
6. **回告调度官并待命**：
   ```bash
   agentapi send-message --title="Worker #<N> PR Ready" "<dispatcher-conversation-id>" \
     "Issue #<N> 已完成并提 PR #<PR_NUM> (<PR_URL>)。分支 ut/issue-<N>，worktree .ut-work/issue-<N>，门禁全绿，D 级红线触碰：<是/否>。"
   ```
   若调度官打回整改，在同一 worktree 和同一 PR 上继续修并再次回告。
