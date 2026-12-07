import {
  AlignLeft,
  Archive,
  ArrowDown,
  ArrowRight,
  ArrowUp,
  Bell,
  Book,
  Briefcase,
  Check,
  ChevronDown,
  ChevronRight,
  Clock,
  Copy,
  Cpu,
  ExternalLink,
  File,
  Folder,
  FolderInput,
  FolderOpen,
  FolderPlus,
  GitBranch,
  Globe,
  Heart,
  Image,
  Inbox,
  KeyRound,
  Keyboard,
  Leaf,
  Mail,
  MessageCircle,
  Moon,
  MoreHorizontal,
  PanelLeft,
  PanelRight,
  Paperclip,
  Pencil,
  Pin,
  Play,
  Plug,
  Plus,
  RefreshCw,
  Search,
  Server,
  Settings,
  Shield,
  SlidersHorizontal,
  Sparkle,
  Square,
  SquareCheck,
  Sun,
  Terminal,
  Trash2,
  TriangleAlert,
  X,
  type LucideIcon,
} from 'lucide-react'
import { useTheme } from './theme.ts'

export type IconName =
  | 'chat' | 'work' | 'reflect' | 'self' | 'settings'
  | 'sidebar' | 'inspector' | 'search' | 'plus' | 'send' | 'stop'
  | 'copy' | 'check' | 'chevron' | 'chevronDown' | 'close'
  | 'sun' | 'moon' | 'bell' | 'tasks' | 'thread' | 'shield'
  | 'key' | 'server' | 'refresh' | 'external' | 'alert' | 'sparkle'
  | 'arrowDown' | 'sliders' | 'pin' | 'edit' | 'trash'
  | 'plug' | 'cpu' | 'clock' | 'book' | 'play' | 'globe' | 'mail' | 'git' | 'terminal' | 'keyboard' | 'heart'
  | 'paperclip' | 'file' | 'image' | 'feishu'
  | 'folder' | 'folderOpen' | 'folderPlus' | 'folderInput' | 'more' | 'inbox' | 'archive' | 'arrowRight'

// Named lucide-react imports keep Vite tree-shaking tight while preserving the app-wide <Icon name={...} /> API.
const LUCIDE_ICONS: Record<Exclude<IconName, 'feishu'>, LucideIcon> = {
  chat: MessageCircle,
  work: Briefcase,
  reflect: Clock,
  self: Leaf,
  settings: Settings,
  sidebar: PanelLeft,
  inspector: PanelRight,
  search: Search,
  plus: Plus,
  send: ArrowUp,
  stop: Square,
  copy: Copy,
  check: Check,
  chevron: ChevronRight,
  chevronDown: ChevronDown,
  close: X,
  sun: Sun,
  moon: Moon,
  bell: Bell,
  tasks: SquareCheck,
  thread: AlignLeft,
  shield: Shield,
  key: KeyRound,
  server: Server,
  refresh: RefreshCw,
  external: ExternalLink,
  alert: TriangleAlert,
  sparkle: Sparkle,
  arrowDown: ArrowDown,
  sliders: SlidersHorizontal,
  pin: Pin,
  edit: Pencil,
  trash: Trash2,
  plug: Plug,
  cpu: Cpu,
  clock: Clock,
  book: Book,
  play: Play,
  globe: Globe,
  mail: Mail,
  git: GitBranch,
  terminal: Terminal,
  keyboard: Keyboard,
  heart: Heart,
  paperclip: Paperclip,
  file: File,
  image: Image,
  folder: Folder,
  folderOpen: FolderOpen,
  folderPlus: FolderPlus,
  folderInput: FolderInput,
  more: MoreHorizontal,
  inbox: Inbox,
  archive: Archive,
  arrowRight: ArrowRight,
}

export function Icon({ name, size = 16, strokeWidth = 1.7, className }: {
  name: IconName; size?: number; strokeWidth?: number; className?: string
}) {
  if (name === 'feishu') {
    return (
      <svg
        width={size}
        height={size}
        viewBox="0 0 24 24"
        fill="none"
        stroke="currentColor"
        strokeWidth={strokeWidth}
        strokeLinecap="round"
        strokeLinejoin="round"
        aria-hidden="true"
        className={className}
        style={{ display: 'block', flexShrink: 0 }}
      >
        <path d="M21 5L3.5 11.5l6 2.5L21 5Z" />
        <path d="M9.5 14l2.5 5.5L21 5" />
      </svg>
    )
  }
  const Glyph = LUCIDE_ICONS[name]
  return (
    <Glyph
      size={size}
      strokeWidth={strokeWidth}
      aria-hidden="true"
      className={className}
      style={{ display: 'block', flexShrink: 0 }}
    />
  )
}

const E3_TOP = 'M 59.40 161.52 C 62 96, 110 62, 169.51 62.95 C 172.8 62.6, 173.4 58.1, 170.15 57.22 C 102 44, 49 92, 53.63 162.13 C 54.4 165.4, 58.9 165.1, 59.40 161.52 Z'
const E3_BOT = 'M 93.04 230.39 C 148 266, 224 246, 244.78 172.15 C 245.2 168.7, 240.3 167.4, 239.11 170.94 C 216 238, 152 250, 96.45 225.70 C 93.2 224.2, 90.4 227.9, 93.04 230.39 Z'
const E3_RISE = 'M 80.14 209.00 C 122 208, 148 170, 170 130 C 192 92, 218 72, 247.42 60.48 C 252.2 58.4, 250.3 50.8, 244.58 51.52 C 206 62, 176 92, 151.68 129.33 C 130 168, 112 198, 79.86 203.00 C 76.2 203.7, 76.4 208.9, 80.14 209.00 Z'

export function BrandMark({ size = 26 }: { size?: number }) {
  const { resolved } = useTheme()
  const dark = resolved === 'dark'
  return (
    <svg width={size} height={size} viewBox="0 0 300 300" fill="none" aria-hidden="true" style={{ display: 'block', flexShrink: 0 }}>
      <rect x="2" y="2" width="296" height="296" rx="68" fill={dark ? '#121519' : '#F0F2F4'} stroke={dark ? '#26303B' : '#D8DEE3'} strokeWidth="6" />
      <path d={E3_TOP} fill={dark ? '#485968' : '#8E9AA4'} />
      <path d={E3_BOT} fill={dark ? '#485968' : '#8E9AA4'} />
      <path d={E3_RISE} fill={dark ? '#E4EBF1' : '#1B4B6B'} />
    </svg>
  )
}
