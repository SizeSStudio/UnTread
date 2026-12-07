// Top-level full-width Knowledge Workbench view (`⌘5` / left-nav `知识`).
// Keeps `ReflectView` › `知识工作台` rendering the same `KbWorkbench` so all existing flows stay intact.
import { useViewing } from '../lib/runtime.tsx'
import { KbWorkbench } from './kb/KbWorkbench.tsx'

export function KbView({ onOpenMatter }: { onOpenMatter?: (id: string) => void }) {
  useViewing('kb')
  return (
    <div data-testid="kb-top-view" className="h-full w-full min-h-0 flex flex-col overflow-hidden bg-[var(--bg-canvas)]">
      <KbWorkbench onOpenMatter={onOpenMatter} />
    </div>
  )
}
