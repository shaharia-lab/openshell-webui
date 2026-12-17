import { ApiError } from './errors'
import type { RpcMethod, RpcRequest, RpcResponse } from './rpc'
import type {
  About,
  AddGatewayRequest,
  AddGatewayResponse,
  AuditLog,
  Container,
  FileListing,
  Gateway,
  GatewayLog,
  OAuthFlowState,
  Session,
  SetDefaultGatewayResponse,
} from './types'
import type { SandboxPolicy } from '@/gen/sandbox'
import type { ProviderProfile } from '@/gen/openshell'

type Params = Record<string, string | number | boolean | undefined | null>

function query(params: Params = {}): string {
  const qs = new URLSearchParams()
  for (const [k, v] of Object.entries(params)) {
    if (v !== undefined && v !== null && v !== '') qs.set(k, String(v))
  }
  const s = qs.toString()
  return s ? `?${s}` : ''
}

async function request<T>(url: string, init?: RequestInit): Promise<T> {
  const res = await fetch(url, init)
  // No Content (e.g. a DELETE) has no JSON body.
  if (res.status === 204) return undefined as T
  let body: unknown
  try {
    body = await res.json()
  } catch {
    throw new ApiError(`Unexpected response (${res.status} ${res.statusText})`, res.status)
  }
  const err = body as { error?: string; code?: string; reason?: string } | null
  if (!res.ok || (err && typeof err === 'object' && 'error' in err && err.error)) {
    throw new ApiError(err?.error || res.statusText, res.status, err?.code, err?.reason)
  }
  return body as T
}

// ---------- CSRF session ----------

let session: Promise<Session> | null = null

export function getSession(force = false): Promise<Session> {
  if (!session || force) {
    session = request<Session>('/api/session').catch((e) => {
      session = null
      throw e
    })
  }
  return session
}

/**
 * Sends a state-changing request with the CSRF token. The server makes a new
 * token when it restarts, so a CSRF failure refetches the session and
 * retries once. Objects go as JSON; strings and blobs go as they are.
 */
async function send<T>(
  method: 'POST' | 'PUT' | 'DELETE',
  url: string,
  body?: unknown,
  retried = false,
): Promise<T> {
  const { csrf_token } = await getSession()
  const raw = typeof body === 'string' || body instanceof Blob
  const headers: Record<string, string> = { 'X-CSRF-Token': csrf_token }
  if (body !== undefined)
    headers['Content-Type'] = body instanceof Blob ? 'application/octet-stream' : 'application/json'
  try {
    return await request<T>(url, {
      method,
      headers,
      body: body === undefined ? undefined : raw ? (body as BodyInit) : JSON.stringify(body),
    })
  } catch (e) {
    if (retried || !(e instanceof ApiError) || !e.isCsrf) throw e
    await getSession(true)
    return send<T>(method, url, body, true)
  }
}

const post = <T>(url: string, body: unknown) => send<T>('POST', url, body ?? {})
const del = (url: string) => send<void>('DELETE', url)

// ---------- OAuth flows ----------

const FLOW_STATUSES: readonly string[] = [
  'pending',
  'completing',
  'succeeded',
  'failed',
  'expired',
  'cancelled',
] satisfies OAuthFlowState['status'][]

/**
 * One poll of a browser sign-in. Uses fetch directly: a failed flow carries
 * an `error` field, which `request()` would throw on. An unknown (or
 * forgotten) flow is a 404 and reads as expired.
 */
async function oauthFlow(id: string): Promise<OAuthFlowState> {
  const res = await fetch(`/api/oauth/flows/${encodeURIComponent(id)}`)
  if (res.status === 404) return { status: 'expired' }
  let body: unknown
  try {
    body = await res.json()
  } catch {
    throw new ApiError(`Unexpected response (${res.status} ${res.statusText})`, res.status)
  }
  const b = (body ?? {}) as { status?: unknown; error?: unknown }
  if (!res.ok) {
    throw new ApiError(typeof b.error === 'string' ? b.error : res.statusText, res.status)
  }
  if (typeof b.status !== 'string' || !FLOW_STATUSES.includes(b.status)) {
    throw new ApiError('Unexpected sign-in status', res.status)
  }
  if (b.error !== undefined && typeof b.error !== 'string') {
    throw new ApiError('Unexpected sign-in status', res.status)
  }
  return {
    status: b.status as OAuthFlowState['status'],
    ...(typeof b.error === 'string' ? { error: b.error } : {}),
  }
}

// ---------- endpoints ----------

const gwBase = (gw: string) => `/api/gw/${encodeURIComponent(gw)}`
const sandboxBase = (gw: string, sandbox: string) =>
  `${gwBase(gw)}/sandboxes/${encodeURIComponent(sandbox)}`

export const api = {
  session: () => getSession(),
  oauthFlow,
  gateways: () => request<Gateway[]>('/api/gateways'),
  /** Registers a gateway in the OpenShell CLI registry. */
  addGateway: (req: AddGatewayRequest) => post<AddGatewayResponse>('/api/gateways', req),
  /** Removes a gateway's CLI registration. */
  removeGateway: (name: string) => del(`/api/gateways/${encodeURIComponent(name)}`),
  /** Makes a gateway the CLI's active one (`openshell gateway select`). */
  setDefaultGateway: (name: string) =>
    post<SetDefaultGatewayResponse>(`/api/gateways/${encodeURIComponent(name)}/default`, {}),
  about: () => request<About>('/api/about'),

  /** GET a gateway read endpoint, e.g. get(gw, 'sandboxes', { workspace }). */
  get: <T>(gw: string, path: string, params?: Params) =>
    request<T>(`${gwBase(gw)}/${path}${query(params)}`),

  /** Runs an allowlisted gateway method in a workspace. */
  call: <M extends RpcMethod>(
    gw: string,
    method: M,
    body: RpcRequest<M>,
    workspace: string,
    platform = false,
  ) =>
    post<RpcResponse<M>>(
      `${gwBase(gw)}/call/${method}${query({ workspace, scope: platform ? 'platform' : undefined })}`,
      body,
    ),

  /** Converts CLI YAML, proto YAML or protojson into a proto policy. */
  convertPolicy: (text: string) => post<SandboxPolicy>('/api/convert/policy', text),
  convertProfile: (text: string) => post<ProviderProfile>('/api/convert/profile', text),

  containers: () => request<Container[]>('/api/local/containers'),
  gatewayLog: (n: number) => request<GatewayLog>(`/api/local/gateway-log${query({ n })}`),
  audit: (n: number) => request<AuditLog>(`/api/audit${query({ n })}`),

  /** Sandbox file browser. Paths are absolute; the backend refuses "..". */
  files: {
    list: (gw: string, ws: string, sandbox: string, path: string) =>
      request<FileListing>(`${sandboxBase(gw, sandbox)}/files${query({ workspace: ws, path })}`),
    /** URL that downloads a file (Content-Disposition: attachment). */
    contentUrl: (gw: string, ws: string, sandbox: string, path: string) =>
      `${sandboxBase(gw, sandbox)}/files/content${query({ workspace: ws, path })}`,
    read: async (gw: string, ws: string, sandbox: string, path: string): Promise<Blob> => {
      const res = await fetch(api.files.contentUrl(gw, ws, sandbox, path))
      if (!res.ok) {
        const body = (await res.json().catch(() => null)) as { error?: string } | null
        throw new ApiError(body?.error || res.statusText, res.status)
      }
      return res.blob()
    },
    write: (gw: string, ws: string, sandbox: string, path: string, data: Blob) =>
      send<object>(
        'PUT',
        `${sandboxBase(gw, sandbox)}/files/content${query({ workspace: ws, path })}`,
        data,
      ),
    mkdir: (gw: string, ws: string, sandbox: string, path: string) =>
      send<object>(
        'POST',
        `${sandboxBase(gw, sandbox)}/files/mkdir${query({ workspace: ws, path })}`,
      ),
    remove: (gw: string, ws: string, sandbox: string, path: string) =>
      send<object>('DELETE', `${sandboxBase(gw, sandbox)}/files${query({ workspace: ws, path })}`),
  },

  /** WebSocket URL of the interactive terminal for a sandbox. */
  execUrl: (gw: string, sandbox: string, params: Params) => {
    const proto = location.protocol === 'https:' ? 'wss' : 'ws'
    return `${proto}://${location.host}${sandboxBase(gw, sandbox)}/exec${query(params)}`
  },
}
