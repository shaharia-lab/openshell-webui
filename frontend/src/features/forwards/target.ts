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
    default:
      return unknownKind(t.kind)
  }
}

/** The local URL to open, or null once the forward has ended (its port is closed). */
export function localUrl(f: ForwardInfo): string | null {
  if (f.ended_at) return null
  switch (f.target.kind) {
    case 'tcp':
      return `http://${f.local_addr}`
    default:
      return unknownKind(f.target.kind)
  }
}
