import { SettingsPageHeader, SettingsRow, SettingsSection } from '../../../components/ui.tsx'

// ── 2. Shortcuts Pane ────────────────────────────────────────────────────────────────────────────────────

export function ShortcutsPane() {
  const groups: { title: string; items: [string, string][] }[] = [
    {
      title: '全局导航',
      items: [
        ['⌘K', '打开快速命令面板（搜索对话、事项、设置与主题）'],
        ['⌘1 ~ ⌘5', '直达五大工作台：对话 / 办事 / 回看 / 自己 / 知识'],
        ['⌘,', '打开设置中心'],
      ],
    },
    {
      title: '工作台布局',
      items: [
        ['⌘B', '折叠 / 展开左侧导航栏（折叠后贴左边缘悬浮预览）'],
        ['⌘\\', '显示 / 隐藏右侧实时检查器'],
        ['⌘N', '新建一条对话线程'],
        ['ESC', '关闭浮层、清空右侧选中项或退出命令面板'],
      ],
    },
    {
      title: '对话与编辑',
      items: [
        ['Enter / ⌘Enter', '按外观偏好发送当前消息（自动跳过中文输入法选词）'],
        ['⇧Enter', '在输入框内插入换行'],
      ],
    },
  ]

  return (
    <div className="flex flex-col gap-6">
      <SettingsPageHeader
        title="快捷键与操作"
        description="全键盘工作流支持；双击左右分栏拖拽线可瞬间恢复默认栏宽。"
      />
      {groups.map((g) => (
        <SettingsSection key={g.title} title={g.title}>
          {g.items.map(([k, desc]) => (
            <SettingsRow key={k} title={desc} control={<kbd className="ut-kbd">{k}</kbd>} />
          ))}
        </SettingsSection>
      ))}
    </div>
  )
}
