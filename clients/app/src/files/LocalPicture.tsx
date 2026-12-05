// A local image in a reply or in a markdown file (08 §触6.4 「看文件」): a thumbnail pulled over the connection
// (local-image like the desktop; local-file inside a task, so a file on another node says so), tap for full screen.
// The Image only ever gets a file:// URI of the device's own cache or a data: URI of bytes already pulled.
import { Image, Pressable, Text, View } from 'react-native'
import { useRouter } from 'expo-router'
import type { LocalFileRef } from '../../../shared/src/files/refs.ts'
import { paramsOfRef, fileHref, taskOfLane, useFileOrigin } from './open.ts'
import { useFile } from './useFile.ts'

export function LocalPicture({ refOf, alt }: { refOf: LocalFileRef; alt: string }) {
  const origin = useFileOrigin()
  const router = useRouter()
  const task = origin ? taskOfLane(origin.lane) : undefined
  const svg = refOf.path.toLowerCase().endsWith('.svg')
  const f = useFile(svg ? null : task ? { via: 'file', path: refOf.path, task } : { via: 'image', path: refOf.path }, origin?.personal ?? false)
  const open = () => router.push(fileHref(paramsOfRef(refOf, origin)) as never)
  return (
    <Pressable testID="local-picture" accessibilityRole="imagebutton" accessibilityLabel={alt || refOf.name} onPress={open}
      className="my-1.5 rounded-xl border border-border bg-secondary overflow-hidden self-start" style={{ maxWidth: 320 }}>
      {svg ? (
        <Text className="text-muted-foreground text-xs p-3">SVG 图 · {refOf.name} · 点开看</Text>
      ) : f.s === 'ok' ? (
        <Image testID="local-picture-img" source={{ uri: f.uri }} resizeMode="contain" style={{ width: 300, height: 180 }} />
      ) : f.s === 'loading' ? (
        // the thumbnail's own size, so the conversation doesn't jump (and move what I'm about to tap) when it arrives
        <View style={{ width: 300, height: 180 }} className="items-center justify-center">
          <Text className="text-muted-foreground text-xs p-3">正在拉图片 {refOf.name}…</Text>
        </View>
      ) : (
        <View className="p-3 gap-1">
          <Text testID="local-picture-error" className="text-destructive text-xs">{f.error}</Text>
          <Text className="text-muted-foreground text-[11px]" numberOfLines={2}>{refOf.path}</Text>
          {f.code !== 'remote_node' && f.code !== 'refused' ? <Text onPress={f.retry} className="text-foreground text-xs underline">重试</Text> : null}
        </View>
      )}
    </Pressable>
  )
}
