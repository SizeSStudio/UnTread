const fs = require('node:fs')
const path = require('node:path')
const { withAndroidManifest, withDangerousMod } = require('@expo/config-plugins')

// A release build talks to its relay over wss:// only, with one exception the protocol allows: ws:// on loopback
// (protocol/pair.ts), which is how the e2e bench reaches the phone through `adb reverse`. Android refuses all
// cleartext in a release build, so without this the release APK cannot pair with the bench at all. Cleartext stays
// refused for every other host. A debug build keeps what it has today (cleartext anywhere, for Metro on the LAN)
// through a debug-only copy of the same resource.
const RELEASE = `<?xml version="1.0" encoding="utf-8"?>
<network-security-config>
  <base-config cleartextTrafficPermitted="false" />
  <domain-config cleartextTrafficPermitted="true">
    <domain includeSubdomains="false">127.0.0.1</domain>
    <domain includeSubdomains="false">localhost</domain>
  </domain-config>
</network-security-config>
`
const DEBUG = `<?xml version="1.0" encoding="utf-8"?>
<network-security-config>
  <base-config cleartextTrafficPermitted="true" />
</network-security-config>
`

module.exports = function withLoopbackCleartext(config) {
  config = withDangerousMod(config, ['android', (mod) => {
    const src = path.join(mod.modRequest.platformProjectRoot, 'app/src')
    for (const [set, xml] of [['main', RELEASE], ['debug', DEBUG]]) {
      const dir = path.join(src, set, 'res/xml')
      fs.mkdirSync(dir, { recursive: true })
      fs.writeFileSync(path.join(dir, 'network_security_config.xml'), xml)
    }
    return mod
  }])
  return withAndroidManifest(config, (mod) => {
    const app = mod.modResults.manifest.application?.[0]
    if (app) app.$['android:networkSecurityConfig'] = '@xml/network_security_config'
    return mod
  })
}
