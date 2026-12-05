// The app's web build has no WebView; the desktop (clients/web) hands agent HTML to the system browser.
import { Text, View } from 'react-native'

export function HtmlView(_: { html: string; baseUrl: string }) {
  return (
    <View testID="html-view" className="flex-1 items-center justify-center p-6">
      <Text className="text-muted-foreground text-sm">网页版里不内嵌网页文件；点上面的「用浏览器打开」。</Text>
    </View>
  )
}

export function SvgView(_: { svg: string }) {
  return (
    <View testID="svg-view" className="flex-1 items-center justify-center p-6">
      <Text className="text-muted-foreground text-sm">网页版里不内嵌 SVG；点上面的「用浏览器打开」。</Text>
    </View>
  )
}
