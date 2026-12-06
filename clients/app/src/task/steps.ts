// A task's live plan steps (#195, protocol/plan.ts) in the words the phone shows: "3/5 步 · 正在：跑测试". The hub
// already normalized them; this normalizes again because the list is untrusted and may come from an older hub.
import { normalizePlanSteps, type PlanStep } from '../../../../protocol/plan.ts'

export interface StepsSummary { steps: PlanStep[]; done: number; total: number; current: string | null; failed: number; line: string }

export function summarizeSteps(raw: unknown): StepsSummary | null {
  const steps = normalizePlanSteps(raw)
  if (!steps.length) return null
  const done = steps.filter((s) => s.status === 'done' || s.status === 'skipped').length
  const failed = steps.filter((s) => s.status === 'failed').length
  const current = steps.find((s) => s.status === 'in_progress')?.title ?? null
  const head = `${done}/${steps.length} 步`
  const line = current ? `${head} · 正在：${current}` : failed ? `${head} · ${failed} 步没成` : done === steps.length ? `${head} · 都做完了` : head
  return { steps, done, total: steps.length, current, failed, line }
}

export const STEP_MARK: Record<PlanStep['status'], string> = { pending: '○', in_progress: '◐', done: '●', failed: '✕', skipped: '–' }
