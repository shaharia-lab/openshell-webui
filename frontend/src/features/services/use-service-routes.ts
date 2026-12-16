import { useCallback, useEffect, useMemo, useState } from 'react'

import { api } from '@/api/client'
import type { DiscoveredServiceRoute, ServiceRouteSnapshot } from '@/gen/openshell'

import {
  CONNECT_TIMEOUT_MS,
  EMPTY_VIEW,
  MIN_HEALTHY_MS,
  ROUTES_PATH,
  WATCHDOG_MS,
  applySnapshot,
  backoffDelay,
  classifyFetchError,
  classifyRouteError,
  parseRoutesEvent,
  parseSnapshot,
  routesWatchUrl,
  type PermanentKind,
  type RouteErrorKind,
} from './route-stream'

export type RouteStreamStatus = 'connecting' | 'live' | 'stale' | 'stopped'

export interface ServiceRoutesState {
  routes: DiscoveredServiceRoute[]
  /** A snapshot has been applied for the current gw/ws (false again after a permanent error). */
  loaded: boolean
  status: RouteStreamStatus
  /** Set only when status === 'stopped'. */
  stopped?: PermanentKind
  /** Date.now() when the current revision was applied; undefined before the first snapshot. */
  updatedAt?: number
}

export interface ServiceRoutesResult extends ServiceRoutesState {
  /** Starts the current gw/ws over from scratch, e.g. after a stop. */
  retry: () => void
}

interface KeyedState extends ServiceRoutesState {
  /** The gw/ws this state belongs to; state of an older key is never returned. */
  key: string
}

const fresh = (key: string): KeyedState => ({
  key,
  routes: [],
  loaded: false,
  status: 'connecting',
})

/**
 * The service routes of `gw`/`ws`, kept live: fetch the snapshot, then watch
 * `WatchServiceRoutes` over SSE, and do both again on every reconnect.
 *
 * - Every snapshot replaces the whole list; an equal revision changes no route
 *   data, but every valid stream snapshot sets the status to `live`.
 * - Permanent errors (see `classifyRouteError`) clear the list and stop until
 *   gw/ws changes, `retry` is called or the page reloads. Transient ones keep the list, mark it
 *   `stale` and reconnect with jittered exponential backoff; only a healthy
 *   connection (open >= MIN_HEALTHY_MS and delivered a snapshot) resets it.
 * - One deadline timer per connection: CONNECT_TIMEOUT_MS for the snapshot GET
 *   (aborted when it fires), then CONNECT_TIMEOUT_MS for the watch to open,
 *   then a WATCHDOG_MS lifetime watchdog once it is open. Each is a transient
 *   failure. A quiet open connection is not a failure: the gateway sends only
 *   when the revision changes.
 * - `live` means an open watch delivered a snapshot; a planned reconnect drops
 *   it to `connecting` until the new watch delivers again.
 * - Every callback is tied to a connection generation; a superseded
 *   connection, fetch or watchdog cannot change state.
 *
 * This calls `api.get` directly instead of going through TanStack Query: a
 * documented exception to the `src/api/` rule, because streaming state with
 * reconnects and generations does not fit a query cache. No toasts.
 */
export function useServiceRoutes(gw: string, ws: string): ServiceRoutesResult {
  const key = `${gw}|${ws}`
  const [state, setState] = useState<KeyedState>(() => fresh(key))
  /** Bumped by `retry` to run the effect again for the same gw/ws. */
  const [run, setRun] = useState(0)

  useEffect(() => {
    if (!gw) return
    const update = (patch: Partial<ServiceRoutesState>) =>
      setState((prev) => ({ ...(prev.key === key ? prev : fresh(key)), ...patch }))

    let disposed = false
    let generation = 0
    let attempt = 0
    let view = EMPTY_VIEW
    /** A valid snapshot arrived for this scope (discovery is evidently on). */
    let seen = false
    let status: RouteStreamStatus = 'connecting'
    let controller: AbortController | undefined
    let source: EventSource | undefined
    let timer: ReturnType<typeof setTimeout> | undefined
    let watchdog: ReturnType<typeof setTimeout> | undefined
    let openedAt: number | undefined
    let gotSnapshot = false

    /** Ends the current connection; anything still in flight is ignored. */
    const finish = () => {
      generation++
      controller?.abort()
      controller = undefined
      source?.close()
      source = undefined
      clearTimeout(timer)
      clearTimeout(watchdog)
      timer = watchdog = undefined
    }

    /** At the end of a stream connection: only a healthy one resets the backoff. */
    const settleHealth = () => {
      const healthy =
        gotSnapshot && openedAt !== undefined && Date.now() - openedAt >= MIN_HEALTHY_MS
      if (healthy) attempt = 0
      return healthy
    }

    /** Replaces the current connection's deadline; on expiry it fails as transient. */
    const arm = (current: () => boolean, ms: number) => {
      clearTimeout(watchdog)
      watchdog = setTimeout(() => {
        if (!current()) return
        settleHealth()
        failure('transient')
      }, ms)
    }

    const schedule = () => {
      clearTimeout(timer)
      timer = setTimeout(connect, backoffDelay(attempt++))
    }

    const failure = (reported: RouteErrorKind) => {
      finish()
      // Upstream also answers FailedPrecondition when a single route cannot be
      // listed. Once routes arrived for this scope discovery is clearly on, so
      // keep them (stale) and reconnect instead of claiming it is disabled.
      const kind = reported === 'disabled' && seen ? 'transient' : reported
      if (kind === 'transient') {
        if (status !== 'stale') {
          status = 'stale'
          update({ status })
        }
        schedule()
        return
      }
      view = EMPTY_VIEW
      status = 'stopped'
      update({ routes: [], loaded: false, updatedAt: undefined, status, stopped: kind })
    }

    const applyValid = (snapshot: ServiceRouteSnapshot, fromStream: boolean) => {
      const patch: Partial<ServiceRoutesState> = {}
      seen = true
      const next = applySnapshot(view, snapshot)
      if (next !== view) {
        view = next
        Object.assign(patch, { routes: next.routes, loaded: true, updatedAt: Date.now() })
      }
      if (fromStream) {
        gotSnapshot = true
        if (status !== 'live') {
          status = 'live'
          patch.status = status
        }
      }
      if (Object.keys(patch).length) update(patch)
    }

    const watch = (gen: number) => {
      const current = () => gen === generation && !disposed
      const es = new EventSource(routesWatchUrl(gw, ws))
      source = es
      arm(current, CONNECT_TIMEOUT_MS)
      es.onopen = () => {
        if (!current()) return
        openedAt = Date.now()
        arm(current, WATCHDOG_MS)
      }
      es.onmessage = (ev: MessageEvent) => {
        if (!current()) return
        const snapshot = typeof ev.data === 'string' ? parseRoutesEvent(ev.data) : undefined
        if (snapshot) applyValid(snapshot, true)
      }
      es.addEventListener('end', () => {
        if (!current()) return
        const healthy = settleHealth()
        finish()
        if (healthy) {
          connect()
        } else {
          failure('transient')
        }
      })
      es.addEventListener('error', (ev) => {
        if (!current()) return
        settleHealth()
        if (ev instanceof MessageEvent && typeof ev.data === 'string' && ev.data) {
          // A terminal error event from the backend: only a code and a known reason.
          let code: string | undefined
          let reason: string | undefined
          try {
            const data = JSON.parse(ev.data) as { code?: unknown; reason?: unknown }
            if (typeof data.code === 'string') code = data.code
            if (typeof data.reason === 'string') reason = data.reason
          } catch {
            // Unparseable: no code.
          }
          failure(classifyRouteError(code, reason))
        } else {
          // A transport error. finish() closes the source, which also stops the
          // browser's own reconnect (it would skip the snapshot fetch).
          failure('transient')
        }
      })
    }

    function connect() {
      generation++
      const gen = generation
      const current = () => gen === generation && !disposed
      gotSnapshot = false
      openedAt = undefined
      if (status === 'live') {
        // A planned reconnect: not live again until the new watch delivers.
        status = 'connecting'
        update({ status })
      }
      const ctl = new AbortController()
      controller = ctl
      arm(current, CONNECT_TIMEOUT_MS)
      api.get<unknown>(gw, ROUTES_PATH, { workspace: ws }, { signal: ctl.signal }).then(
        (body) => {
          if (!current()) return
          controller = undefined
          const snapshot = parseSnapshot(body)
          if (!snapshot) return failure('transient')
          applyValid(snapshot, false)
          watch(gen)
        },
        (err: unknown) => {
          if (!current()) return
          controller = undefined
          failure(classifyFetchError(err))
        },
      )
    }

    connect()
    return () => {
      disposed = true
      finish()
    }
  }, [gw, ws, key, run])

  const retry = useCallback(() => {
    setState(fresh(key))
    setRun((n) => n + 1)
  }, [key])
  const empty = useMemo(() => fresh(key), [key])
  return useMemo(
    () => ({ ...(state.key === key ? state : empty), retry }),
    [state, key, empty, retry],
  )
}
