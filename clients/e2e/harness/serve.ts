// Serves the built web/dist on a loopback port the OS picks (module scripts don't load from file://). Unknown paths
// get index.html, as the desktop's app:// protocol does for the SPA's routes.
import { createServer } from 'node:http'
import { existsSync } from 'node:fs'
import { readFile, stat } from 'node:fs/promises'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

export const DIST = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../../web/dist')

const MIME: Record<string, string> = {
  '.html': 'text/html; charset=utf-8', '.js': 'text/javascript; charset=utf-8', '.css': 'text/css; charset=utf-8',
  '.json': 'application/json', '.svg': 'image/svg+xml', '.png': 'image/png', '.jpg': 'image/jpeg', '.jpeg': 'image/jpeg',
  '.webp': 'image/webp', '.ico': 'image/x-icon', '.woff2': 'font/woff2', '.woff': 'font/woff', '.ttf': 'font/ttf',
  '.txt': 'text/plain; charset=utf-8', '.map': 'application/json',
}

export async function serveDist(dir = DIST): Promise<{ origin: string; close(): Promise<void> }> {
  if (!existsSync(path.join(dir, 'index.html'))) throw new Error(`no ${dir}/index.html: build it first (npm run web, or npm run e2e which builds)`)
  const server = createServer(async (req, res) => {
    try {
      const url = new URL(req.url ?? '/', 'http://127.0.0.1')
      let file = path.join(dir, decodeURIComponent(url.pathname))
      if (!file.startsWith(dir + path.sep) && file !== dir) { res.writeHead(403).end(); return }
      if (!(await stat(file).then((s) => s.isFile(), () => false))) file = path.join(dir, 'index.html')
      res.writeHead(200, { 'content-type': MIME[path.extname(file).toLowerCase()] ?? 'application/octet-stream', 'cache-control': 'no-store' })
      res.end(await readFile(file))
    } catch (e) {
      res.writeHead(500).end(String((e as Error).message))
    }
  })
  await new Promise<void>((r) => server.listen(0, '127.0.0.1', r))
  const port = (server.address() as { port: number }).port
  return {
    origin: `http://127.0.0.1:${port}`,
    close: () => new Promise((r) => { server.closeAllConnections(); server.close(() => r()) }),
  }
}
