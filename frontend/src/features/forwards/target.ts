import type { ForwardInfo, ForwardTarget } from '@/api/types'

function unknownKind(t: never): never {
  throw new Error(`unknown forward target ${JSON.stringify(t)}`)
}

/** Where a forward reaches inside the sandbox, e.g. `127.0.0.1:8080`. */
export function describeTarget(t: ForwardTarget): string {
  switch (t.kind) {
    case 'tcp':
      return t.target_host.includes(':')
        ? `[${t.target_host}]:${t.target_port}`
        : `${t.target_host}:${t.target_port}`
    case 'ssh':
      return 'SSH'
    default:
      return unknownKind(t)
  }
}

/** The local URL to open, or null once the forward has ended (its port is closed). */
export function localUrl(f: ForwardInfo): string | null {
  if (f.ended_at) return null
  switch (f.target.kind) {
    case 'tcp':
      return `http://${f.local_addr}`
    case 'ssh':
      return null
    default:
      return unknownKind(f.target)
  }
}

/** The command that reaches an SSH port, e.g. `ssh -p 41022 sandbox@127.0.0.1`. */
export function sshCommand(f: ForwardInfo): string {
  const port = f.local_addr.slice(f.local_addr.lastIndexOf(':') + 1)
  return `ssh -p ${port} sandbox@127.0.0.1`
}
