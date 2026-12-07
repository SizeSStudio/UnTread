// Thin export wrapper delegating directly to the Wave 2-C 3-Pane Project Knowledge Workbench
// (`clients/web/src/views/kb/KbWorkbench.tsx`), replacing the legacy 6-column Claims Kanban.
import { KbWorkbench, type KbWorkbenchProps } from '../views/kb/KbWorkbench.tsx'

export type KbWorkbenchPanelProps = KbWorkbenchProps

export function KbWorkbenchPanel(props: KbWorkbenchPanelProps) {
  return <KbWorkbench {...props} />
}
