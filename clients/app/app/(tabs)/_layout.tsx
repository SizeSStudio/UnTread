// UnTread 4-Tab IA: 对话 · 办事 · 回看 · 自己 (du / can / threads / waiting / tasks remain mounted as hidden routes
// with no button in the bar, so all deep links, push notifications, and sub-page routes keep working).
// On desktop (>= 840px) DesktopShell renders the left sidebar and hides this bottom bar.
import { useWindowDimensions } from 'react-native'
import { useSafeAreaInsets } from 'react-native-safe-area-context'
import { Tabs } from 'expo-router'
import { useUniwind } from 'uniwind'
import { DESKTOP_BREAKPOINT } from '../../src/ui/DesktopShell.tsx'
import { Icon } from '../../src/ui/Icon'

const str = (c: unknown) => (typeof c === 'string' ? c : undefined)

// Routes that are tabs but get no button in the bar. Not `href: null`: since expo-router 58 that marks the route
// hidden, and navigating to a hidden tab redirects to the first one, so 等你 / 任务 / 线程 opened the main chat.
const OFF_BAR = { tabBarButton: () => null, tabBarItemStyle: { display: 'none' as const } }

export default function TabsLayout() {
  const { width } = useWindowDimensions()
  const insets = useSafeAreaInsets()
  const { theme } = useUniwind()
  const desktop = width >= DESKTOP_BREAKPOINT
  const dark = theme === 'dark'

  const bg = dark ? '#11151a' : '#ffffff'
  const border = dark ? '#242d37' : '#dce3e8'
  const active = dark ? '#63ace0' : '#1b4b6b'
  const inactive = dark ? '#8b99a7' : '#526474'
  const sceneBg = dark ? '#0e1115' : '#f4f6f8'

  return (
    <Tabs
      screenOptions={{
        headerShown: false,
        sceneStyle: { backgroundColor: sceneBg },
        tabBarActiveTintColor: active,
        tabBarInactiveTintColor: inactive,
        tabBarStyle: desktop
          ? { display: 'none' }
          : {
              backgroundColor: bg,
              borderTopColor: border,
              borderTopWidth: 1,
              height: 64 + insets.bottom,
              paddingTop: 4,
              paddingBottom: Math.max(8, insets.bottom),
            },
        tabBarItemStyle: { paddingVertical: 2 },
        tabBarLabelStyle: { fontSize: 11, fontWeight: '500', lineHeight: 14, marginTop: 1 },
      }}
    >
      <Tabs.Screen name="index" options={{ title: '对话', tabBarIcon: ({ color }) => <Icon name="chat" size={18} color={str(color)} /> }} />
      <Tabs.Screen name="ban" options={{ title: '办事', tabBarIcon: ({ color }) => <Icon name="ban" size={18} color={str(color)} /> }} />
      <Tabs.Screen name="jue" options={{ title: '回看', tabBarIcon: ({ color }) => <Icon name="jue" size={18} color={str(color)} /> }} />
      <Tabs.Screen name="gai" options={{ title: '自己', tabBarIcon: ({ color }) => <Icon name="gai" size={18} color={str(color)} /> }} />
      <Tabs.Screen name="du" options={{ title: '读', ...OFF_BAR }} />
      <Tabs.Screen name="can" options={{ title: '参', ...OFF_BAR }} />
      <Tabs.Screen name="threads" options={{ title: '线程', ...OFF_BAR }} />
      <Tabs.Screen name="waiting" options={{ title: '等你', ...OFF_BAR }} />
      <Tabs.Screen name="tasks" options={{ title: '任务', ...OFF_BAR }} />
    </Tabs>
  )
}
