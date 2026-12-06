import { Toast } from '@base-ui/react/toast'
import { Icon, type IconName } from '../lib/icons.tsx'

export type ToastTone = 'default' | 'success' | 'error' | 'warning'

export type ToastActionOption = {
  label: string
  onClick: () => void
}

export type ToastCallOptions = {
  description?: string
  timeout?: number
  id?: string
  action?: ToastActionOption
}

type ToastMeta = {
  tone: ToastTone
  action?: ToastActionOption
}

// Single global @base-ui/react toast manager: zero runtime <style> injection (strict CSP safe)
// and strictly plain-text payloads (never raw HTML).
export const toastManager = Toast.createToastManager<ToastMeta>()

function pushToast(tone: ToastTone, message: string, opts?: ToastCallOptions): string {
  const title = String(message ?? '').trim()
  if (!title) return ''
  const description = opts?.description ? String(opts.description).trim() : undefined
  const rawAction = opts?.action
  let action: ToastActionOption | undefined
  if (rawAction && typeof rawAction.onClick === 'function') {
    const label = String(rawAction.label ?? '').trim()
    if (label) {
      let invoked = false
      action = {
        label,
        onClick: () => {
          if (invoked) return
          invoked = true
          rawAction.onClick()
        },
      }
    }
  }
  return toastManager.add({
    id: opts?.id,
    title,
    description,
    type: tone,
    timeout: opts?.timeout ?? (action ? 6000 : tone === 'error' ? 6000 : 3800),
    priority: tone === 'error' ? 'high' : 'low',
    data: { tone, ...(action ? { action } : {}) },
  })
}

export const toast = {
  message: (message: string, opts?: ToastCallOptions) => pushToast('default', message, opts),
  success: (message: string, opts?: ToastCallOptions) => pushToast('success', message, opts),
  warning: (message: string, opts?: ToastCallOptions) => pushToast('warning', message, opts),
  error: (message: string, opts?: ToastCallOptions) => pushToast('error', message, opts),
  dismiss: (id?: string) => toastManager.close(id),
}

const TONE_META: Record<ToastTone, { icon: IconName; badgeCls: string; borderCls: string }> = {
  default: {
    icon: 'bell',
    badgeCls: 'bg-[var(--accent-soft)] text-[var(--accent)]',
    borderCls: 'border-[var(--border-strong)]',
  },
  success: {
    icon: 'check',
    badgeCls: 'bg-[var(--status-online-bg)] text-[var(--status-ok)]',
    borderCls: 'border-[var(--status-ok)]/30',
  },
  warning: {
    icon: 'alert',
    badgeCls: 'bg-[var(--status-pending-bg)] text-[var(--status-warn)]',
    borderCls: 'border-[var(--status-warn)]/35',
  },
  error: {
    icon: 'alert',
    badgeCls: 'bg-[var(--status-danger-bg)] text-[var(--status-danger)]',
    borderCls: 'border-[var(--status-danger)]/35',
  },
}

function ToastList() {
  const { toasts } = Toast.useToastManager<ToastMeta>()
  return (
    <Toast.Portal>
      <Toast.Viewport
        data-testid="app-toast-viewport"
        aria-label="通知"
        className="ut-toast-viewport fixed right-4 bottom-4 z-[60] flex flex-col items-end pointer-events-none outline-none"
      >
        {toasts.map((item) => {
          const tone: ToastTone =
            item.data?.tone ??
            (item.type === 'success' || item.type === 'error' || item.type === 'warning' ? item.type : 'default')
          const meta = TONE_META[tone]
          const action = item.data?.action
          return (
            <Toast.Root
              key={item.id}
              toast={item}
              data-testid={`app-toast-${tone}`}
              swipeDirection={['right', 'down']}
              className={`ut-toast pointer-events-auto w-[min(368px,calc(100vw-32px))] rounded-[var(--r-card)] border ${meta.borderCls} bg-[var(--bg-elevated)] text-[var(--ink-primary)] shadow-[var(--shadow-lg)] px-3.5 py-2.5 select-none`}
            >
              <Toast.Content className="flex items-start gap-2.5 min-w-0">
                <span
                  className={`mt-0.5 w-5 h-5 rounded-full flex items-center justify-center shrink-0 ${meta.badgeCls}`}
                >
                  <Icon name={meta.icon} size={12} strokeWidth={2.1} />
                </span>
                <div className="min-w-0 flex-1">
                  {item.title ? (
                    <Toast.Title className="text-[13px] font-medium text-[var(--ink-primary)] leading-snug break-words" />
                  ) : null}
                  {item.description ? (
                    <Toast.Description className="text-xs text-[var(--ink-secondary)] mt-0.5 leading-relaxed break-words" />
                  ) : null}
                </div>
                {action ? (
                  <Toast.Action
                    data-testid="app-toast-action"
                    onClick={() => {
                      toastManager.close(item.id)
                      action.onClick()
                    }}
                    className="ut-btn-sec px-2 py-1 text-xs font-medium text-[var(--accent)] shrink-0 self-center"
                  >
                    {action.label}
                  </Toast.Action>
                ) : null}
                <Toast.Close
                  aria-label="关闭通知"
                  className="p-1 -mr-1 -mt-0.5 rounded-[var(--r-micro)] text-[var(--ink-tertiary)] hover:text-[var(--ink-primary)] hover:bg-[var(--bg-subtle)] transition-colors shrink-0"
                >
                  <Icon name="close" size={13} />
                </Toast.Close>
              </Toast.Content>
            </Toast.Root>
          )
        })}
      </Toast.Viewport>
    </Toast.Portal>
  )
}

/** Global @base-ui/react Toast provider + themed viewport (follows :root light/dark CSS tokens automatically). */
export function AppToaster({
  timeout = 4000,
  limit = 4,
}: {
  timeout?: number
  limit?: number
} = {}) {
  return (
    <Toast.Provider toastManager={toastManager} timeout={timeout} limit={limit}>
      <ToastList />
    </Toast.Provider>
  )
}
