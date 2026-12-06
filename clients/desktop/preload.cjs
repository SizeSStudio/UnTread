// A sandboxed preload has to be CommonJS. The whole bridge (07): the page can ask for the public key and a signature,
// hand over a pairing code, keep its pairing, open a link, or hand agent HTML bytes to the system browser. The private
// key never comes across.
const { contextBridge, ipcRenderer } = require('electron')

contextBridge.exposeInMainWorld('ut', {
  device: {
    publicKey: () => ipcRenderer.invoke('device.publicKey'),
    sign: (handshakeHash, challenge, purpose) => ipcRenderer.invoke('device.sign', String(handshakeHash), String(challenge), String(purpose)),
  },
  pair: {
    accept: (link) => ipcRenderer.invoke('pair.accept', String(link)),
    pending: () => ipcRenderer.invoke('pair.pending'),
    cancel: () => ipcRenderer.invoke('pair.cancel'),
    save: (p) => ipcRenderer.invoke('pair.save', {
      hub_pk: String(p.hub_pk),
      relay: String(p.relay),
      device_id: String(p.device_id),
      role: String(p.role),
      ...(p.mode === 'local' || p.mode === 'remote' ? { mode: p.mode } : {}),
      ...(typeof p.host === 'string' && p.host ? { host: p.host } : {}),
    }),
    current: () => ipcRenderer.invoke('pair.current'),
    forget: () => ipcRenderer.invoke('pair.forget'),
    // an untread://pair or sstudiobot://pair link from the OS: main keeps it until the page takes it
    onLink: (cb) => {
      const take = () => ipcRenderer.invoke('pair.takeLink').then((l) => { if (l) cb(String(l)) })
      ipcRenderer.on('pair.link', take)
      void take()
    },
  },
  link: { open: (url) => ipcRenderer.invoke('link.open', String(url)) },
  app: {
    info: () => ipcRenderer.invoke('app.info'),
    openDataDir: (scope) =>
      ipcRenderer.invoke('app.openDataDir', scope === 'local-hub' || scope === 'userData' ? scope : undefined),
  },
  html: { open: (sha, bytes) => ipcRenderer.invoke('html.open', String(sha), bytes) },
  artifact: {
    stageSite: (req) =>
      ipcRenderer.invoke('artifact.stageSite', {
        id: String(req?.id ?? ''),
        ...(req?.version !== undefined ? { version: req.version } : {}),
        ...(typeof req?.entry === 'string' ? { entry: req.entry } : {}),
        files: Array.isArray(req?.files)
          ? req.files.map((f) => ({
              path: String(f?.path ?? ''),
              ...(f?.bytes != null && ArrayBuffer.isView(f.bytes) ? { bytes: f.bytes } : {}),
              ...(typeof f?.base64 === 'string' ? { base64: f.base64 } : {}),
              ...(typeof f?.mime === 'string' ? { mime: f.mime } : {}),
            }))
          : [],
        ...(typeof req?.allowNetwork === 'boolean' ? { allowNetwork: req.allowNetwork } : {}),
      }),
    stageWidget: (req) =>
      ipcRenderer.invoke('artifact.stageWidget', {
        id: String(req?.id ?? ''),
        html: String(req?.html ?? ''),
        ...(req?.themeVars && typeof req.themeVars === 'object'
          ? {
              themeVars: Object.fromEntries(
                Object.entries(req.themeVars).map(([k, v]) => [String(k), String(v)]),
              ),
            }
          : {}),
        ...(req?.theme === 'light' || req?.theme === 'dark' ? { theme: req.theme } : {}),
        ...(typeof req?.allowNetwork === 'boolean' ? { allowNetwork: req.allowNetwork } : {}),
      }),
    setNetwork: (token, allowNetwork) => ipcRenderer.invoke('artifact.setNetwork', String(token ?? ''), Boolean(allowNetwork)),
    revoke: (token) => ipcRenderer.invoke('artifact.revoke', String(token ?? '')),
  },
  bootstrap: {
    preflight: (target) => ipcRenderer.invoke('bootstrap.preflight', { host: String(target?.host ?? '') }),
    initialize: (target, confirmation) => ipcRenderer.invoke('bootstrap.initialize', { host: String(target?.host ?? '') }, String(confirmation ?? '')),
    provision: (target, confirmation) => ipcRenderer.invoke('bootstrap.provision', { host: String(target?.host ?? '') }, String(confirmation ?? '')),
    connectExisting: (target) => ipcRenderer.invoke('bootstrap.connectExisting', { host: String(target?.host ?? '') }),
    migrateLocal: (target) => ipcRenderer.invoke('bootstrap.migrateLocal', { host: String(target?.host ?? '') }),
    upgrade: (target) => ipcRenderer.invoke('bootstrap.upgrade', { host: String(target?.host ?? '') }),
    restart: (target) => ipcRenderer.invoke('bootstrap.restart', { host: String(target?.host ?? '') }),
    tunnelStatus: () => ipcRenderer.invoke('bootstrap.tunnelStatus'),
    onTunnelStatus: (cb) => {
      const fn = (_e, st) => cb(st)
      ipcRenderer.on('bootstrap.tunnelStatus', fn)
      return () => ipcRenderer.removeListener('bootstrap.tunnelStatus', fn)
    },
    onProgress: (cb) => {
      const fn = (_e, step) => cb(String(step))
      ipcRenderer.on('bootstrap.progress', fn)
      return () => ipcRenderer.removeListener('bootstrap.progress', fn)
    },
  },
  localHub: {
    status: () => ipcRenderer.invoke('localHub.status'),
    startAndPair: () => ipcRenderer.invoke('localHub.startAndPair'),
    restart: () => ipcRenderer.invoke('localHub.restart'),
    stop: () => ipcRenderer.invoke('localHub.stop'),
    onStatus: (cb) => {
      const fn = (_e, st) => cb(st)
      ipcRenderer.on('localHub.statusChanged', fn)
      return () => ipcRenderer.removeListener('localHub.statusChanged', fn)
    },
    onProgress: (cb) => {
      const fn = (_e, step) => cb(String(step))
      ipcRenderer.on('localHub.progress', fn)
      return () => ipcRenderer.removeListener('localHub.progress', fn)
    },
  },
  notify: {
    show: (opts) =>
      ipcRenderer.invoke('notify.show', {
        title: String(opts?.title ?? ''),
        body: String(opts?.body ?? ''),
        ...(opts?.ref != null ? { ref: String(opts.ref) } : {}),
      }),
    badge: (count) => ipcRenderer.invoke('notify.badge', Number(count) || 0),
    onClick: (cb) => {
      const fn = (_e, ref) => cb(String(ref))
      ipcRenderer.on('notify.click', fn)
      return () => ipcRenderer.removeListener('notify.click', fn)
    },
  },
  updater: {
    state: () => ipcRenderer.invoke('updater.state'),
    check: () => ipcRenderer.invoke('updater.check'),
    download: () => ipcRenderer.invoke('updater.download'),
    quitAndInstall: () => ipcRenderer.invoke('updater.quitAndInstall'),
    onStatus: (cb) => {
      const fn = (_e, st) => cb(st)
      ipcRenderer.on('updater.status', fn)
      return () => ipcRenderer.removeListener('updater.status', fn)
    },
  },
  modelVault: {
    list: () => ipcRenderer.invoke('modelVault.list'),
    save: (profile) =>
      ipcRenderer.invoke('modelVault.save', {
        ...(typeof profile?.label === 'string' ? { label: profile.label } : {}),
        endpoints: Array.isArray(profile?.endpoints)
          ? profile.endpoints.map((ep) => ({
              name: String(ep?.name ?? ''),
              base_url: String(ep?.base_url ?? ''),
              auth: ep?.auth === 'x-api-key' ? 'x-api-key' : 'bearer',
              key_ref: String(ep?.key_ref ?? ''),
              ...(ep?.api === 'openai' || ep?.api === 'anthropic' ? { api: ep.api } : {}),
              ...(typeof ep?.api_key === 'string' && ep.api_key ? { api_key: ep.api_key } : {}),
            }))
          : [],
        tiers:
          profile?.tiers && typeof profile.tiers === 'object'
            ? Object.fromEntries(
                Object.entries(profile.tiers).map(([k, v]) => [
                  String(k),
                  {
                    endpoint: String(v?.endpoint ?? ''),
                    model: String(v?.model ?? ''),
                    ...(v?.price && typeof v.price === 'object' ? { price: v.price } : {}),
                    ...(typeof v?.thinking_budget === 'number' ? { thinking_budget: v.thinking_budget } : {}),
                  },
                ]),
              )
            : {},
      }),
    restoreToLocalHub: (id) => ipcRenderer.invoke('modelVault.restoreToLocalHub', String(id ?? '')),
    remove: (id) => ipcRenderer.invoke('modelVault.remove', String(id ?? '')),
  },
  localKb: {
    info: () => ipcRenderer.invoke('localKb.info'),
    addMount: (domain) => ipcRenderer.invoke('localKb.addMount', typeof domain === 'string' ? domain : undefined),
    removeMount: (dirPath) => ipcRenderer.invoke('localKb.removeMount', String(dirPath ?? '')),
    ingestNow: () => ipcRenderer.invoke('localKb.ingestNow'),
    openInspector: () => ipcRenderer.invoke('localKb.openInspector'),
  },
})
