/**
 * Pure logic for the service routes stream: snapshot replacement, structural
 * checks, error classification and backoff. The hook in
 * `use-service-routes.ts` wires these to `fetch` and `EventSource`.
 */
import { ApiError } from '@/api/errors'
import type { DiscoveredServiceRoute, ServiceRouteSnapshot } from '@/gen/openshell'

export interface RouteView {
  routes: DiscoveredServiceRoute[]
  revision: string
}

export const EMPTY_VIEW: RouteView = { routes: [], revision: '' }

/**
 * Every snapshot is a complete replacement. `revision` is an opaque equality
 * token: an equal non-empty revision returns `prev` itself; order is never
 * compared; an empty revision always replaces.
 */
export function applySnapshot(prev: RouteView, snapshot: ServiceRouteSnapshot): RouteView {
  const revision = snapshot.revision ?? ''
  if (revision !== '' && revision === prev.revision) return prev
  return { routes: snapshot.routes ?? [], revision }
}

const isObject = (v: unknown): v is Record<string, unknown> =>
  typeof v === 'object' && v !== null && !Array.isArray(v)

/**
 * The structural check shared by the snapshot GET body and every stream
 * event: an object with a `snapshot` object whose `routes`, if present, is an
 * array of objects and whose `revision`, if present, is a string.
 */
export function parseSnapshot(body: unknown): ServiceRouteSnapshot | undefined {
  if (!isObject(body) || !isObject(body.snapshot)) return undefined
  const { routes, revision } = body.snapshot
  if (routes !== undefined && !(Array.isArray(routes) && routes.every(isObject))) return undefined
  if (revision !== undefined && typeof revision !== 'string') return undefined
  return body.snapshot as ServiceRouteSnapshot
}

/** A stream event's `data`: JSON, then `parseSnapshot`. */
export function parseRoutesEvent(data: string): ServiceRouteSnapshot | undefined {
  let body: unknown
  try {
    body = JSON.parse(data)
  } catch {
    return undefined
  }
  return parseSnapshot(body)
}

export type PermanentKind = 'unsupported' | 'denied' | 'unauthenticated' | 'invalid' | 'disabled'
export type RouteErrorKind = PermanentKind | 'transient'

const PERMANENT_BY_CODE: Record<string, PermanentKind> = {
  Unimplemented: 'unsupported',
  PermissionDenied: 'denied',
  Unauthenticated: 'unauthenticated',
  InvalidArgument: 'invalid',
  // Upstream's code for discovery being disabled (no ErrorInfo reason); it also
  // uses it when one route cannot be listed, so the hook treats it as transient
  // once routes have arrived for the scope.
  FailedPrecondition: 'disabled',
}

/** By gRPC code; `reason` is accepted for future use but changes nothing today. */
export function classifyRouteError(code: string | undefined, _reason?: string): RouteErrorKind {
  if (code !== undefined && Object.hasOwn(PERMANENT_BY_CODE, code)) return PERMANENT_BY_CODE[code]
  return 'transient'
}

/**
 * For the snapshot GET: a gateway code goes through `classifyRouteError`; a
 * 4xx without a code was refused by the WebUI itself (bad workspace, unknown
 * gateway) and is `invalid`; anything else (5xx without a code, network
 * failure, non-JSON body) is `transient`.
 */
export function classifyFetchError(err: unknown): RouteErrorKind {
  if (!(err instanceof ApiError)) return 'transient'
  if (err.code) return classifyRouteError(err.code, err.reason)
  return err.status >= 400 && err.status < 500 ? 'invalid' : 'transient'
}

/** Fixed user-facing texts; route errors never show gateway text. */
export const ROUTE_ERROR_TEXT: Record<PermanentKind, string> = {
  unsupported: 'This gateway does not report service routes.',
  denied:
    "You don't have permission to view service routes here. Viewing all workspaces needs a platform grant on the gateway.",
  unauthenticated:
    "The gateway did not accept the WebUI's credentials. Sign in again with the OpenShell CLI, then reload this page.",
  invalid: 'The gateway rejected the route request.',
  disabled:
    'Service discovery is not enabled on this gateway, or a service route could not be listed.',
}

export const BACKOFF_BASE_MS = 1000
export const BACKOFF_MAX_MS = 30_000
export const BACKOFF_JITTER = 0.2
/** A connection that stayed open this long and delivered a snapshot resets the backoff. */
export const MIN_HEALTHY_MS = 10_000
/** Lifetime watchdog per open watch: upstream WATCH_LIFETIME (60 s) + 30 s margin. */
export const WATCHDOG_MS = 90_000
/** Deadline for the snapshot GET, and separately for the watch to open; both are transient failures. */
export const CONNECT_TIMEOUT_MS = 15_000

/** `round(min(BASE * 2 ** attempt, MAX) * (1 ± JITTER))`; `attempt` is 0-based. */
export function backoffDelay(attempt: number, random: () => number = Math.random): number {
  const base = Math.min(BACKOFF_BASE_MS * 2 ** attempt, BACKOFF_MAX_MS)
  return Math.round(base * (1 - BACKOFF_JITTER + 2 * BACKOFF_JITTER * random()))
}

/** The snapshot read, for `api.get(gw, ROUTES_PATH, { workspace })`. */
export const ROUTES_PATH = 'service-routes'

export function routesWatchUrl(gw: string, ws: string): string {
  return `/api/gw/${encodeURIComponent(gw)}/service-routes/watch?workspace=${encodeURIComponent(ws)}`
}
