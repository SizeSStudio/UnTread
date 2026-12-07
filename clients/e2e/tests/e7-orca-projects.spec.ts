// E7 PD-08 M2 (#308): Orca / T3 Code 3-block desktop sidebar (Pinned / Projects / Ungrouped),
// Project creation + side-by-side discussion & background Agent threads, full-canvas steer,
// cross-project unified 「等你」 jump, and WorkView free of Kanban/DAG chrome. Fictional data.
import { test, expect } from '../harness/fixtures.ts'
import { seedSendCard } from '../harness/seed.ts'

test('E7-1 3 块侧栏 + 新建项目 + 项目下并行开主 Agent 线程与后台执行器线程，后台线程直入主画布可插话', async ({ paired, hub }) => {
  await hub.ctl('node_hello', { steer: true })

  // 1. Sidebar exposes strictly 3 blocks and zero legacy Eta drawers
  await expect(paired.getByTestId('sidebar-core-section')).toBeVisible()
  await expect(paired.getByTestId('sidebar-waiting-entry')).toBeVisible()
  await expect(paired.getByTestId('sidebar-projects-section')).toBeVisible()
  await expect(paired.getByTestId('sidebar-ungrouped-section')).toBeVisible()
  await expect(paired.getByTestId('sidebar-rooms-section')).toHaveCount(0)
  await expect(paired.getByTestId('sidebar-specialists-section')).toHaveCount(0)
  await expect(paired.getByTestId('sidebar-tasks-section')).toHaveCount(0)

  // Default sidebar width is ~276px (not legacy 248px)
  const sbWidth = await paired.getByTestId('left-sidebar').evaluate((el) => Math.round(el.getBoundingClientRect().width))
  expect(sbWidth).toBeGreaterThanOrEqual(268)
  expect(sbWidth).toBeLessThanOrEqual(286)

  // 2. Create a Project container from the Projects block
  await paired.getByTestId('sidebar-new-project-btn').click()
  await paired.getByTestId('project-name-input').fill('演示客户端重构')
  await paired.getByTestId('project-submit-btn').click()

  const projGroup = paired.locator('[data-testid^="project-group-"]').first()
  await expect(projGroup).toBeVisible({ timeout: 10_000 })
  await expect(projGroup).toContainText('演示客户端重构')
  const projId = (await projGroup.getAttribute('data-testid'))!.replace('project-group-', '')

  // 3. Create a Main Agent discussion thread inside the Project
  await paired.getByTestId(`project-header-${projId}`).hover()
  await paired.getByTestId(`project-new-thread-${projId}`).click()
  await paired.getByTestId('project-thread-title-input').fill('交互方案评审')
  await paired.getByTestId('project-thread-submit-btn').click()
  await expect(projGroup).toContainText('交互方案评审', { timeout: 10_000 })

  // 4. Create a background Agent thread (Claude) inside the same Project -> opens full-canvas directly
  await paired.getByTestId(`project-header-${projId}`).hover()
  await paired.getByTestId(`project-new-thread-${projId}`).click()
  await paired.getByTestId('project-thread-executor-select').selectOption('agent:claude')
  await paired.getByTestId('project-thread-title-input').fill('补齐侧栏与主画布端到端用例')
  await paired.getByTestId('project-thread-submit-btn').click()

  await expect(paired.getByTestId('task-canvas-header')).toBeVisible({ timeout: 10_000 })
  await expect(paired.getByTestId('task-canvas-title')).toContainText('补齐侧栏与主画布端到端用例')
  const taskId = (await paired.getByTestId('task-canvas-header').getAttribute('data-task-id'))!

  // Both discussion thread and background Agent thread sit side-by-side under the Project
  await expect(projGroup.getByTestId(`sidebar-task-row-${taskId}`)).toBeVisible()
  await expect(projGroup.getByTestId(`sidebar-task-row-${taskId}`)).toContainText('Claude')

  // 5. Steer the background Agent directly from the main canvas composer
  const composer = paired.getByTestId('chat-composer')
  await composer.fill('顺便检查暗色主题对比度')
  await paired.getByTestId('chat-send').click()
  await expect(composer).toHaveValue('')
  await expect(paired.getByTestId('queued-steer-feedback')).toBeVisible({ timeout: 10_000 })

  // 6. Trigger an ask card on this Project's task + an extra send card -> pinned 等你 shows unified queue & jumps straight back
  const askRes = await hub.ctl('node_permission', {
    task: taskId,
    kind: 'ask',
    request_id: 'ask-e7-1',
    title: '确认是否更新截图基线',
    detail: { questions: [{ question: '是否更新？', options: [{ label: '更新' }, { label: '暂不' }] }] },
    options: [],
  })
  expect(askRes.status).toBe(200)
  await seedSendCard(hub)

  await expect(paired.getByTestId('sidebar-waiting-badge')).toContainText('2')
  await paired.getByTestId('sidebar-waiting-entry').click()
  await expect(paired.getByTestId('waiting-queue-canvas')).toBeVisible()
  await expect(paired.getByTestId('waiting-queue-canvas')).toContainText('演示客户端重构')
  await paired.getByTestId(`waiting-jump-approval:${askRes.approval_id}`).click()
  await expect(paired.getByTestId('task-canvas-header')).toBeVisible()
  await expect(paired.getByTestId('task-canvas-title')).toContainText('补齐侧栏与主画布端到端用例')

  // 7. WorkView focuses on 「等你点头」 & 「在办的事」 without heavy Kanban / Plan DAG switchers
  await paired.getByTestId('nav-work').click()
  await paired.getByTestId('work-tab-matters').click()
  await expect(paired.getByTestId('matters-view-switcher')).toHaveCount(0)
  await paired.getByTestId('work-tab-tasks').click()
  await expect(paired.getByTestId('tasks-view-switcher')).toHaveCount(0)
})
