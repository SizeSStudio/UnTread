// Agent HTML inside the app (2026-12-06, user: 「html 呀肯定是要可以在安卓上直接看和审阅的呀」; replaces D14's
// "never rendered in the app"). The page runs as in a desktop browser and nothing more:
// - JS on; localStorage on, under one stable https origin per file (htmlBaseUrl), kept across closing and reopening;
// - no bridge to the app: no onMessage (so no window.ReactNativeWebView), no injected script, nothing it can call;
// - no file:// or content:// access, no mixed content, no popups or new windows, no shared or third-party cookies;
// - its absolute https resources (CDN chart libraries) load like in a browser; leaving the page goes through the
//   link gate to the system browser instead.
// It runs in the WebView's own renderer process: the app's keys and connection are not reachable from it.
import { useMemo } from 'react'
import { WebView, type WebViewNavigation } from 'react-native-webview'
import type { ShouldStartLoadRequest } from 'react-native-webview/lib/WebViewTypes'
import { classifyLink } from '../render/links.ts'
import { useLinkGate } from '../ui/linkGate.tsx'

export function HtmlView({ html, baseUrl }: { html: string; baseUrl: string }) {
  const gate = useLinkGate()
  // a new source object would make the WebView load the page again (and lose what the page was showing)
  const source = useMemo(() => ({ html, baseUrl }), [html, baseUrl])
  const stay = (req: ShouldStartLoadRequest | WebViewNavigation) => {
    const u = req.url
    // the page itself, its #anchors, about:blank / srcdoc and subframes (embedded charts, maps) load in place
    if (u === baseUrl || u.startsWith(baseUrl + '#') || u.startsWith('about:') || u.startsWith('data:') || ('isTopFrame' in req && req.isTopFrame === false)) return true
    gate(classifyLink(u))
    return false
  }
  return (
    <WebView
      testID="html-view"
      source={source}
      originWhitelist={['https://*', 'http://*', 'about:*', 'data:*', 'blob:*']}
      onShouldStartLoadWithRequest={stay}
      javaScriptEnabled
      domStorageEnabled
      incognito={false}
      cacheEnabled
      allowFileAccess={false}
      allowFileAccessFromFileURLs={false}
      allowUniversalAccessFromFileURLs={false}
      mixedContentMode="never"
      setSupportMultipleWindows={false}
      javaScriptCanOpenWindowsAutomatically={false}
      thirdPartyCookiesEnabled={false}
      sharedCookiesEnabled={false}
      geolocationEnabled={false}
      mediaPlaybackRequiresUserAction
      allowsBackForwardNavigationGestures={false}
      style={{ flex: 1, backgroundColor: '#ffffff' }}
    />
  )
}

/**
 * An SVG file, drawn by the WebView with JavaScript off (RN's Image can't draw SVG). The hub's SVG audit already refused
 * scripts, event handlers and external references, so there is nothing in it to run or fetch; navigation stays put.
 */
const svgPage = (svg: string) =>
  `<!doctype html><meta name="viewport" content="width=device-width,initial-scale=1"><style>html,body{margin:0;height:100%;background:#fff}body{display:flex;align-items:center;justify-content:center}svg{max-width:100%;max-height:100%;height:auto}</style>${svg}`

export function SvgView({ svg }: { svg: string }) {
  const source = useMemo(() => ({ html: svgPage(svg), baseUrl: 'about:blank' }), [svg])
  return (
    <WebView
      testID="svg-view"
      source={source}
      originWhitelist={['about:*']}
      onShouldStartLoadWithRequest={(r) => r.url.startsWith('about:')}
      javaScriptEnabled={false}
      domStorageEnabled={false}
      allowFileAccess={false}
      allowFileAccessFromFileURLs={false}
      allowUniversalAccessFromFileURLs={false}
      setSupportMultipleWindows={false}
      style={{ flex: 1, backgroundColor: '#ffffff' }}
    />
  )
}
