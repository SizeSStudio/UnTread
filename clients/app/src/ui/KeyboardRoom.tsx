// The timeline + composer of a conversation, kept above the soft keyboard. The app is edge-to-edge on Android
// (edgeToEdgeEnabled), where windowSoftInputMode=adjustResize no longer shrinks the window, so without this the
// keyboard covers the composer and I type blind. On the web it is a plain flex column.
//
// KeyboardAvoidingView compares its own frame (relative to its parent) with the keyboard's top (relative to the
// window), so under a header it pads too little by exactly the header's height and the send button stays under the
// keyboard. The room measures where it starts in the window and hands that over as the offset.
import { useRef, useState, type ComponentRef, type ReactNode } from 'react'
import { KeyboardAvoidingView, Platform, View } from 'react-native'

export function KeyboardRoom({ children }: { children: ReactNode }) {
  const box = useRef<ComponentRef<typeof View>>(null)
  const [top, setTop] = useState(0)
  if (Platform.OS === 'web') return <View style={{ flex: 1 }}>{children}</View>
  return (
    <View ref={box} style={{ flex: 1 }} onLayout={() => box.current?.measureInWindow((_x: number, y: number) => setTop(Math.max(0, Math.round(y))))}>
      <KeyboardAvoidingView testID="keyboard-room" behavior="padding" keyboardVerticalOffset={top} style={{ flex: 1 }}>{children}</KeyboardAvoidingView>
    </View>
  )
}
