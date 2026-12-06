import { useEffect, useMemo, useRef, useState } from 'react'
import type { z } from 'zod'
import type { FormPayload } from '../../../../protocol/api/config-form.ts'
import type { ConfigListRes } from '../../../../protocol/api/itself.ts'
import { conn, useConn } from '../conn/client.ts'
import { Icon, type IconName } from '../lib/icons.tsx'
import { useViewing } from '../lib/runtime.tsx'
import { fieldPlace, fieldPlaceShort, indexFormFields, matchFields, type FieldHit } from '../lib/settings-search.ts'
import { useHubGet, type InspectorSelection, type OpenSettingsHandler, type SettingsPane } from '../lib/workbench.ts'
import { ConnectorsPane } from './settings/ConnectorsPane.tsx'
import { JobsPane, MemoryPane } from './settings/JobsMemoryPane.tsx'
import { ModelsPane } from './settings/ModelsPane.tsx'
import { ProfilePane } from './settings/ProfilePane.tsx'
import {
  AppearancePane,
  ConfigPane,
  DevicesPane,
  SecretsPane,
  ShortcutsPane,
  StatusPane,
} from './settings/SystemPanes.tsx'
import type { ConfigFocus } from './settings/system/ConfigPane.tsx'

type PaneDef = {
  id: SettingsPane
  group: '客户端偏好' | '接入与能力' | '安全与主节点'
  label: string
  keywords: string
  icon: IconName
}

const PANES: PaneDef[] = [
  { id: 'profile', group: '客户端偏好', label: '个人资料与初始化', keywords: '初始化 init 个人资料 身份 名字 people.yaml self.yaml 出生 命盘 视角 profile', icon: 'self' },
  { id: 'appearance', group: '客户端偏好', label: '外观与排版', keywords: '主题 浅色 深色 素瓷 寒山 字号 密度 发送键 预览 更新', icon: 'sun' },
  { id: 'shortcuts', group: '客户端偏好', label: '快捷键', keywords: '键盘 快捷键 command shortcut', icon: 'keyboard' },
  { id: 'connectors', group: '接入与能力', label: '接入源与通道插件', keywords: '飞书 feishu 微信 wechat 插件 邮箱 mail git 群聊 信息源 sources groups', icon: 'plug' },
  { id: 'models', group: '接入与能力', label: '模型与档位', keywords: '模型 档位 model tier chat work light expert bulk agy 思考 深度 执行器 供应商 endpoint', icon: 'cpu' },
  { id: 'jobs', group: '接入与能力', label: '定时任务与整理', keywords: '定时 jobs cron dream 做梦 夜间整理 早报', icon: 'clock' },
  { id: 'memory', group: '接入与能力', label: '记忆库与审计', keywords: '记忆 memory wiki search 搜索 git diff 回滚', icon: 'book' },
  { id: 'secrets', group: '安全与主节点', label: '密钥管理', keywords: '密钥 secret api key token 只写', icon: 'key' },
  { id: 'devices', group: '安全与主节点', label: '主节点与常驻迁移', keywords: '主节点 本机 开箱 迁移 常驻 vps ssh 隧道 设备 device node 节点 配对 pair 邀请', icon: 'shield' },
  { id: 'status', group: '安全与主节点', label: '运行状态与周体检', keywords: '状态 status overview 用量 usage 费用 健康 health', icon: 'server' },
  { id: 'config', group: '安全与主节点', label: '高级配置 (YAML)', keywords: '配置 config yaml models.yaml self.yaml sources.yaml jobs.yaml 命盘 视角', icon: 'sliders' },
]

const GROUPS: PaneDef['group'][] = ['客户端偏好', '接入与能力', '安全与主节点']

/**
 * Field names of every structured config form, fetched the first time the search box is used. self.yaml (owner
 * profile, birth data) is never fetched for this: it is edited from 读 › 命盘, not searched from here.
 */
function useConfigFieldIndex(enabled: boolean): { index: FieldHit[]; failed: string[] } {
  const c = useConn()
  const [wanted, setWanted] = useState(false)
  useEffect(() => {
    if (enabled) setWanted(true)
  }, [enabled])
  const { data: list, error: listError } = useHubGet<z.infer<typeof ConfigListRes>>(wanted ? '/api/v1/config' : null)
  const [state, setState] = useState<{ index: FieldHit[]; failed: string[] }>({ index: [], failed: [] })
  const filesKey = (list?.files ?? []).filter((f) => f.form && !f.owner).map((f) => f.file).join('\n')
  useEffect(() => {
    if (!filesKey || c.s !== 'live') return
    let active = true
    const files = filesKey.split('\n')
    void Promise.all(
      files.map(async (file) => {
        try {
          const r = await conn.request('GET', `/api/v1/config/${encodeURIComponent(file)}/form`)
          return r.status === 200 ? { file, hits: indexFormFields((r.body as FormPayload).spec) } : { file, hits: null }
        } catch {
          return { file, hits: null }
        }
      }),
    ).then((rs) => {
      if (!active) return
      setState({
        index: rs.flatMap((r) => r.hits ?? []),
        failed: rs.filter((r) => r.hits === null).map((r) => r.file),
      })
    })
    return () => {
      active = false
    }
  }, [filesKey, c.s])
  return listError ? { index: state.index, failed: ['配置文件列表'] } : state
}

export function SettingsView({
  activePane,
  onSelectPane,
  selection = null,
  onSelect,
  initialConfigFile = null,
}: {
  activePane: SettingsPane
  onSelectPane: (p: SettingsPane) => void
  selection?: InspectorSelection
  onSelect?: (sel: InspectorSelection) => void
  initialConfigFile?: string | null
}) {
  useViewing(`settings:${activePane}`)
  const [search, setSearch] = useState('')
  const [highlightSecret, setHighlightSecret] = useState<string | null>(null)
  const [targetConfigFile, setTargetConfigFile] = useState<string | null>(initialConfigFile)
  const [configFocus, setConfigFocus] = useState<ConfigFocus | null>(null)
  const focusN = useRef(0)
  const fieldIndex = useConfigFieldIndex(search.trim() !== '')

  // A search target lives only while 高级配置 stays open; otherwise reopening it (or a jump to another file from
  // another pane) would be pulled back to the old field.
  useEffect(() => {
    if (activePane !== 'config') setConfigFocus(null)
  }, [activePane])

  useEffect(() => {
    if (initialConfigFile) setTargetConfigFile(initialConfigFile)
  }, [initialConfigFile])

  const openSettings: OpenSettingsHandler = (pane, opts) => {
    if (opts?.configFile) setTargetConfigFile(opts.configFile)
    onSelectPane(pane)
  }

  const filtered = useMemo(() => {
    const q = search.trim().toLowerCase()
    if (!q) return PANES
    return PANES.filter(
      (p) =>
        p.label.toLowerCase().includes(q) ||
        p.group.toLowerCase().includes(q) ||
        p.keywords.toLowerCase().includes(q),
    )
  }, [search])
  const fieldHits = useMemo(() => matchFields(fieldIndex.index, search), [fieldIndex.index, search])

  const jumpToField = (hit: FieldHit) => {
    focusN.current += 1
    setTargetConfigFile(hit.file)
    setConfigFocus({ file: hit.file, pk: hit.pk, label: hit.label, advanced: hit.advanced, n: focusN.current })
    onSelectPane('config')
  }

  const jumpToSecret = (name: string) => {
    setHighlightSecret(name)
    onSelectPane('secrets')
  }

  const jumpToConfig = (file: string) => {
    setTargetConfigFile(file)
    onSelectPane('config')
  }

  return (
    <div className="h-full flex overflow-hidden bg-[var(--bg-canvas)]">
      {/* Grouped Left Settings Nav + Live Search */}
      <aside className="w-[248px] shrink-0 border-r border-[var(--border-subtle)] bg-[var(--bg-rail)]/55 flex flex-col overflow-hidden select-none">
        <div className="p-3 pb-2 shrink-0">
          <div className="flex items-center gap-2 px-3 py-2 rounded-[var(--r-inset)] border border-[var(--border-subtle)] bg-[var(--bg-surface)] focus-within:border-[var(--accent)] transition-colors">
            <Icon name="search" size={15} className="text-[var(--ink-tertiary)]" />
            <input
              type="text"
              data-testid="settings-search"
              value={search}
              onChange={(e) => setSearch(e.target.value)}
              placeholder="搜索设置项…"
              className="flex-1 min-w-0 bg-transparent text-[13px] text-[var(--ink-primary)] placeholder:text-[var(--ink-tertiary)] focus:outline-none"
            />
            {search ? (
              <button
                type="button"
                aria-label="清除搜索"
                onClick={() => setSearch('')}
                className="text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)]"
              >
                <Icon name="close" size={14} />
              </button>
            ) : null}
          </div>
        </div>

        <nav className="flex-1 overflow-y-auto px-2.5 pb-4 flex flex-col gap-4" aria-label="设置导航">
          {filtered.length === 0 && fieldHits.length === 0 ? (
            <div className="px-2.5 py-4 text-[13px] text-[var(--ink-tertiary)] text-center">无匹配设置项</div>
          ) : (
            GROUPS.map((group) => {
              const items = filtered.filter((p) => p.group === group)
              if (items.length === 0) return null
              return (
                <div key={group} className="flex flex-col gap-1">
                  <div className="px-2.5 pt-2 pb-1 text-xs font-medium text-[var(--ink-tertiary)]">
                    {group}
                  </div>
                  {items.map((p) => {
                    const active = activePane === p.id
                    return (
                      <button
                        key={p.id}
                        type="button"
                        data-testid={`settings-pane-${p.id}`}
                        onClick={() => onSelectPane(p.id)}
                        className={`w-full text-left px-3 py-2 rounded-[var(--r-inset)] transition-colors flex items-center gap-2.5 text-sm ${
                          active
                            ? 'bg-[var(--bg-surface)] text-[var(--ink-primary)] font-medium shadow-[var(--shadow-sm)] border border-[var(--border-subtle)]'
                            : 'text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)] hover:text-[var(--ink-primary)] border border-transparent'
                        }`}
                      >
                        <Icon
                          name={p.icon}
                          size={16}
                          className={active ? 'text-[var(--accent)]' : 'text-[var(--ink-tertiary)]'}
                        />
                        <span className="truncate">{p.label}</span>
                      </button>
                    )
                  })}
                </div>
              )
            })
          )}
          {fieldHits.length > 0 ? (
            <div className="flex flex-col gap-1" data-testid="settings-field-hits">
              <div className="px-2.5 pt-2 pb-1 text-xs font-medium text-[var(--ink-tertiary)]">配置项</div>
              {fieldHits.map((h) => (
                <button
                  key={`${h.file}:${h.pk}`}
                  type="button"
                  data-testid={`settings-field-hit-${h.file}:${h.pk}`}
                  title={`${fieldPlace(h)} › ${h.label}`}
                  onClick={() => jumpToField(h)}
                  className="w-full text-left px-3 py-1.5 rounded-[var(--r-inset)] border border-transparent text-[var(--ink-secondary)] hover:bg-[var(--bg-subtle)] hover:text-[var(--ink-primary)] transition-colors flex flex-col gap-0.5"
                >
                  <span className="text-sm text-[var(--ink-primary)] truncate">{h.label}</span>
                  <span className="text-xs text-[var(--ink-tertiary)] truncate">{fieldPlaceShort(h)}</span>
                </button>
              ))}
            </div>
          ) : null}
          {search.trim() && fieldIndex.failed.length > 0 ? (
            <div className="px-2.5 text-xs text-[var(--status-warn)]" data-testid="settings-field-index-failed">
              没读到 {fieldIndex.failed.join('、')} 的字段，这几个文件的配置项搜不到
            </div>
          ) : null}
        </nav>
      </aside>

      {/* Spacious Single-Focus Settings Stage (never squished by right Inspector!) */}
      <div className="flex-1 min-w-0 overflow-y-auto px-8 py-6">
        <div className="max-w-[860px] mx-auto pb-8">
          {activePane === 'profile' ? (
            <ProfilePane onSelectPane={onSelectPane} onJumpConfig={jumpToConfig} />
          ) : null}
          {activePane === 'appearance' ? <AppearancePane /> : null}
          {activePane === 'shortcuts' ? <ShortcutsPane /> : null}
          {activePane === 'connectors' ? (
            <ConnectorsPane onJumpSecret={jumpToSecret} onJumpConfig={jumpToConfig} />
          ) : null}
          {activePane === 'models' ? (
            <ModelsPane onJumpSecret={jumpToSecret} onJumpConfig={jumpToConfig} />
          ) : null}
          {activePane === 'jobs' ? <JobsPane onJumpConfig={jumpToConfig} /> : null}
          {activePane === 'memory' ? <MemoryPane /> : null}
          {activePane === 'secrets' ? <SecretsPane highlightSecret={highlightSecret} /> : null}
          {activePane === 'devices' ? <DevicesPane /> : null}
          {activePane === 'status' ? (
            <StatusPane selection={selection} onSelect={onSelect} onOpenSettings={openSettings} />
          ) : null}
          {activePane === 'config' ? <ConfigPane initialFile={targetConfigFile} focus={configFocus} /> : null}
        </div>
      </div>
    </div>
  )
}
