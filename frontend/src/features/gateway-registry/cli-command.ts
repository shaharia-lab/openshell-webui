import type { AddGatewayRequest } from '@/api/types'

/** The client ID the CLI uses when none is given. */
export const DEFAULT_OIDC_CLIENT_ID = 'openshell-cli'

const SAFE = /^[A-Za-z0-9._:/@%+=,-]+$/

/** A value as one POSIX shell word: bare when safe, else single-quoted. */
export function shellQuote(v: string): string {
  return SAFE.test(v) ? v : `'${v.replaceAll("'", "'\\''")}'`
}

/** As the CLI: trimmed, with `https://` when there is no scheme. */
export function normalizeEndpoint(raw: string): string {
  const v = raw.trim()
  return v.includes('://') ? v : `https://${v}`
}

/** True for `localhost`, `127.x.x.x` and `[::1]`, as the CLI's loopback test. */
export function isLoopbackEndpoint(endpoint: string): boolean {
  let host: string
  try {
    host = new URL(normalizeEndpoint(endpoint)).hostname.toLowerCase()
  } catch {
    return false
  }
  return host === 'localhost' || host === '[::1]' || /^127\.\d+\.\d+\.\d+$/.test(host)
}

/** The `openshell gateway add` command that registers the same gateway. */
export function addCommand(req: AddGatewayRequest): string {
  const endpoint = normalizeEndpoint(req.endpoint)
  const args = ['openshell', 'gateway', 'add']
  if (req.mode === 'mtls') args.push('--local')
  args.push(shellQuote(endpoint))
  if (req.mode === 'oidc') {
    if (isLoopbackEndpoint(endpoint)) args.push('--local')
    args.push('--oidc-issuer', shellQuote(req.issuer.trim()))
    const clientId = req.client_id?.trim()
    if (clientId && clientId !== DEFAULT_OIDC_CLIENT_ID)
      args.push('--oidc-client-id', shellQuote(clientId))
    const audience = req.audience?.trim()
    if (audience) args.push('--oidc-audience', shellQuote(audience))
    const scopes = req.scopes?.trim()
    if (scopes) args.push('--oidc-scopes', shellQuote(scopes))
  }
  const name = req.name?.trim()
  if (name) args.push('--name', shellQuote(name))
  return args.join(' ')
}

export const removeCommand = (name: string) => `openshell gateway remove ${shellQuote(name)}`
export const selectCommand = (name: string) => `openshell gateway select ${shellQuote(name)}`
