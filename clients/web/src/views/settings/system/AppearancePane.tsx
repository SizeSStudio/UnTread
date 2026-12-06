import { bridge } from '../../../../../shared/src/bridge.ts'
import {
  SegmentedControl,
  SettingsPageHeader,
  SettingsRow,
  SettingsSection,
  StatusPill,
} from '../../../components/ui.tsx'
import { Icon } from '../../../lib/icons.tsx'
import { setPrefs, usePrefs, type DensityPref, type FontSizePref, type SendKeyPref } from '../../../lib/prefs.ts'
import { useDesktopUpdater } from '../../../lib/runtime.tsx'
import { useTheme, type ThemePref } from '../../../lib/theme.ts'

// ── 1. Appearance Pane (with Cindy/Paseo Live Interactive Mini-Chat Preview) ─────────────────────────────

export function AppearancePane() {
  const { pref, resolved, setPref } = useTheme()
  const prefs = usePrefs()
  const upd = useDesktopUpdater()

  const themes: { id: ThemePref; title: string; subtitle: string; previewBg: string; previewAccent: string }[] = [
    { id: 'light', title: '素瓷靛水（浅色）', subtitle: '清净瓷白画布 · 靛青墨色强调', previewBg: '#F4F6F8', previewAccent: '#1B4B6B' },
    { id: 'dark', title: '寒山银墨（深色）', subtitle: '低眩寒墨画布 · 银霜青强调', previewBg: '#0E1115', previewAccent: '#63ACE0' },
    { id: 'system', title: '跟随系统', subtitle: '自动同步 macOS 外观模式', previewBg: 'linear-gradient(135deg, #F4F6F8 50%, #0E1115 50%)', previewAccent: '#1B4B6B' },
  ]

  // mirrors --fs-chat in styles/workbench.css; the preview itself uses the real token (text-chat)
  const chatPx = prefs.fontSize === 'compact' ? '15px' : prefs.fontSize === 'comfortable' ? '17.5px' : '16px'
  const previewGap = prefs.density === 'compact' ? 'gap-2' : 'gap-3'

  return (
    <div className="flex flex-col gap-6">
      <SettingsPageHeader
        title="外观与排版"
        description="实时预览并调整 UnTread 桌面工作台的主题色板、界面字号、排版密度与消息发送方式"
      />

      {/* Live Interactive Mini-Chat Preview */}
      <div className="ut-card overflow-hidden">
        <div className="px-4 py-2.5 border-b border-[var(--border-subtle)] bg-[var(--bg-rail)]/80 flex items-center justify-between text-xs text-[var(--ink-secondary)]">
          <span>实时界面预览 · {resolved === 'dark' ? '寒山银墨' : '素瓷靛水'}</span>
          <span className="font-mono ut-num">
            正文 {chatPx} · {prefs.density} · {prefs.sendKey === 'enter' ? 'Enter 发送' : '⌘Enter 发送'}
          </span>
        </div>
        <div className={`p-4 bg-[var(--bg-canvas)] flex flex-col ${previewGap}`}>
          <div className="flex justify-end">
            <div
              style={{
                background: 'var(--user-bubble-bg)',
                color: 'var(--user-bubble-ink)',
                borderColor: 'var(--user-bubble-border)',
              }}
              className="px-4 py-2.5 rounded-[18px] rounded-br-md border max-w-[78%] text-chat"
            >
              帮我把飞书群聊里的跟进事项归到这周主线里，先别对外回复。
            </div>
          </div>
          <div className="text-chat text-[var(--ink-primary)] max-w-[85%]">
            已经归入「本周主线」，待回复的 2 条草稿已放进 <strong className="font-medium">办事 · 等你点头</strong>，等你确认后再发出。
          </div>
          <div className="ut-composer px-3.5 py-2 flex items-center justify-between text-xs text-[var(--ink-secondary)]">
            <span>说一句当下要办的事…</span>
            <span className="ut-kbd">{prefs.sendKey === 'enter' ? '↵' : '⌘↵'}</span>
          </div>
        </div>
      </div>

      {/* Theme Selector */}
      <SettingsSection title="主题配色" description="基于 UnTread Visual Spec v1.1 阴阳相济双模色板">
        <div className="p-4 grid grid-cols-1 sm:grid-cols-3 gap-3">
          {themes.map((t) => {
            const active = pref === t.id
            return (
              <button
                key={t.id}
                type="button"
                data-testid={`theme-card-${t.id}`}
                onClick={() => setPref(t.id)}
                className={`rounded-[var(--r-card)] border p-3.5 text-left flex flex-col gap-2.5 transition-[border-color,background-color] ${
                  active
                    ? 'border-[var(--accent)] bg-[var(--accent-soft)]/35 ring-1 ring-[var(--accent)]/30'
                    : 'border-[var(--border-subtle)] bg-[var(--bg-surface)] hover:border-[var(--border-strong)]'
                }`}
              >
                <div
                  className="h-12 rounded-[var(--r-inset)] border border-[var(--border-subtle)] p-2 flex items-end justify-between"
                  style={{ background: t.previewBg }}
                >
                  <span className="w-8 h-2 rounded-full" style={{ background: t.previewAccent }} />
                  {active ? (
                    <span className="w-5 h-5 rounded-full bg-[var(--accent)] text-[var(--accent-fg)] flex items-center justify-center">
                      <Icon name="check" size={12} />
                    </span>
                  ) : null}
                </div>
                <div>
                  <div className="text-sm font-medium text-[var(--ink-primary)]">{t.title}</div>
                  <div className="text-xs text-[var(--ink-secondary)] mt-0.5">{t.subtitle}</div>
                </div>
              </button>
            )
          })}
        </div>
      </SettingsSection>

      {/* Typography & Interaction Rows */}
      <SettingsSection title="排版与输入习惯">
        <SettingsRow
          title="界面与正文字号"
          description="对话正文、按钮与说明文字一起放大缩小（标准档正文 16px、说明 13px）"
          control={
            <SegmentedControl<FontSizePref>
              value={prefs.fontSize}
              onChange={(fontSize) => setPrefs({ fontSize })}
              options={[
                { value: 'compact', label: '紧凑' },
                { value: 'default', label: '标准' },
                { value: 'comfortable', label: '舒展' },
              ]}
            />
          }
        />
        <SettingsRow
          title="界面密度"
          description="紧凑模式在同屏展示更多消息与条目；舒展模式留白更柔和。"
          control={
            <SegmentedControl<DensityPref>
              value={prefs.density}
              onChange={(density) => setPrefs({ density })}
              options={[
                { value: 'compact', label: '紧凑' },
                { value: 'comfortable', label: '舒展' },
              ]}
            />
          }
        />
        <SettingsRow
          title="发送快捷键"
          description="均已内置中文输入法（IME）防误触保护，选词回车不会误发。"
          control={
            <SegmentedControl<SendKeyPref>
              value={prefs.sendKey}
              onChange={(sendKey) => setPrefs({ sendKey })}
              options={[
                { value: 'enter', label: 'Enter 发送' },
                { value: 'mod-enter', label: '⌘Enter 发送' },
              ]}
            />
          }
        />
      </SettingsSection>

      {/* Desktop Updater */}
      {bridge?.updater ? (
        <SettingsSection title="应用更新">
          <SettingsRow
            icon="refresh"
            title="桌面客户端版本"
            badge={upd.state ? <StatusPill tone="neutral">v{upd.state.currentVersion}</StatusPill> : null}
            description={
              upd.state
                ? `当前状态：${upd.state.status} · 更新包经 SHA-256 校验后在本地替换`
                : '从 GitHub Releases 检查签名与 SHA-256 校验包'
            }
            control={
              <button type="button" onClick={upd.check} className="ut-btn-sec px-3 py-1.5 text-xs">
                检查更新
              </button>
            }
          />
        </SettingsSection>
      ) : null}
    </div>
  )
}
