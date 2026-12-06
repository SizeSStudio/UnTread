// The real relay + hub + fake node of scripts/clients-e2e-hub.ts, one child process per test (clients/ may not
// import hub/ or relay/). Fictional data only, a throwaway home, a loopback port the OS picks: never the user's
// running instance.
import { spawn, type ChildProcessWithoutNullStreams } from 'node:child_process'
import { createInterface } from 'node:readline'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const repo = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../../..')
export type CtlAnswer = Record<string, unknown>

export class Hub {
  readonly port: number
  readonly #proc: ChildProcessWithoutNullStreams
  readonly #waiters = new Map<number, (v: CtlAnswer) => void>()
  readonly #log: string[]
  #id = 0

  private constructor(proc: ChildProcessWithoutNullStreams, port: number, log: string[]) {
    this.#proc = proc
    this.port = port
    this.#log = log
    createInterface({ input: proc.stdout }).on('line', (line) => {
      let v: CtlAnswer
      try { v = JSON.parse(line) } catch { return }
      if (typeof v.id === 'number') { this.#waiters.get(v.id)?.(v); this.#waiters.delete(v.id) }
    })
  }

  static start(ms = 30_000): Promise<Hub> {
    const proc = spawn(process.execPath, [path.join(repo, 'scripts/clients-e2e-hub.ts')], { stdio: ['pipe', 'pipe', 'pipe'] })
    const log: string[] = []
    proc.stderr.on('data', (d: Buffer) => { log.push(d.toString()); if (log.length > 60) log.shift() })
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => { proc.kill(); reject(new Error(`hub harness not ready in ${ms} ms\n${log.join('')}`)) }, ms)
      const rl = createInterface({ input: proc.stdout })
      rl.once('line', (line) => {
        clearTimeout(timer)
        rl.close()
        let v: CtlAnswer
        try { v = JSON.parse(line) } catch { proc.kill(); reject(new Error(`hub harness said ${line}`)); return }
        if (!v.ready) { proc.kill(); reject(new Error(`hub harness said ${line}`)); return }
        resolve(new Hub(proc, Number(v.port), log))
      })
      proc.once('exit', (code) => { clearTimeout(timer); reject(new Error(`hub harness exited ${code}\n${log.join('')}`)) })
    })
  }

  /** The relay URL a device reaches the hub on (06: ws:// only on loopback). */
  get relay(): string { return `ws://127.0.0.1:${this.port}/v1/peer` }

  /** The last stderr lines of the harness, for a failing test's report. */
  log(): string { return this.#log.join('') }

  /** One harness command (scripts/clients-e2e-hub.ts `control`); rejects on its error or after `ms`. */
  ctl(cmd: string, args: Record<string, unknown> = {}, ms = 15_000): Promise<CtlAnswer> {
    // `id` and `cmd` are the protocol's own; an argument by either name would be lost
    if ('id' in args || 'cmd' in args) return Promise.reject(new Error(`hub harness: ${cmd}: arguments may not be named id or cmd`))
    return new Promise((resolve, reject) => {
      const id = ++this.#id
      const timer = setTimeout(() => { this.#waiters.delete(id); reject(new Error(`hub harness didn't answer ${cmd} in ${ms} ms\n${this.log()}`)) }, ms)
      this.#waiters.set(id, (v) => {
        clearTimeout(timer)
        if (typeof v.error === 'string') reject(new Error(`hub harness: ${cmd}: ${v.error}`))
        else resolve(v)
      })
      this.#proc.stdin.write(JSON.stringify({ id, cmd, ...args }) + '\n')
    })
  }

  /** A fresh single-use pairing link (untread://pair?... ) for a client device. */
  async invite(): Promise<string> { return String((await this.ctl('invite')).link) }

  async state(): Promise<{ online: boolean; threads: { id: string; lane: string }[]; devices: { id: string; name: string; platform: string }[]; invites_used: number }> {
    return (await this.ctl('state')) as never
  }

  async stop(): Promise<void> {
    if (this.#proc.exitCode !== null) return
    const exited = new Promise<void>((r) => this.#proc.once('exit', () => r()))
    this.#proc.stdin.write(JSON.stringify({ id: ++this.#id, cmd: 'quit' }) + '\n')
    const t = setTimeout(() => this.#proc.kill(), 3000)
    await exited
    clearTimeout(t)
  }
}
