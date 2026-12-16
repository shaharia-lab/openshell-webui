import { act, renderHook } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import type { DiscoveredServiceRoute } from '@/gen/openshell'
import { FakeEventSource } from '@/test/event-source'
import { server } from '@/test/server'

import { useServiceRoutes, type RouteStreamStatus } from '../use-service-routes'

const web: DiscoveredServiceRoute = { workspace: 'default', sandbox: 'sb', name: 'web' }
const unnamed: DiscoveredServiceRoute = { workspace: 'default', sandbox: 'sb' }
const other: DiscoveredServiceRoute = { workspace: 'default', sandbox: 'sc', name: 'other' }
const ROUTES = [web, unnamed]
const r1 = { snapshot: { revision: 'r1', routes: ROUTES } }

const HTTP_STATUS: Record<string, number> = {
  Unimplemented: 501,
  PermissionDenied: 403,
  Unauthenticated: 401,
  InvalidArgument: 400,
  FailedPrecondition: 400,
  Unavailable: 503,
  DeadlineExceeded: 504,
}

let fetches = 0
let respond: (request: Request) => Response | Promise<Response>
let statuses: RouteStreamStatus[] = []

beforeEach(() => {
  fetches = 0
  statuses = []
  respond = () => HttpResponse.json(r1)
  server.use(
    http.get('/api/gw/:gw/service-routes', ({ request }) => {
      fetches++
      return respond(request)
    }),
  )
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'] })
  vi.spyOn(Math, 'random').mockReturnValue(0.5)
})

afterEach(() => {
  vi.useRealTimers()
  vi.restoreAllMocks()
})

/** A real macrotask: `setTimeout` is faked here, `MessageChannel` is not. */
const macrotask = () =>
  new Promise<void>((r) => {
    const { port1, port2 } = new MessageChannel()
    port1.onmessage = () => {
      port1.close()
      r()
    }
    port2.postMessage(null)
  })

/** Lets fetches and their promise chains finish. */
async function settle() {
  for (let i = 0; i < 10; i++) {
    await act(async () => {
      await macrotask()
    })
  }
}

async function advance(ms: number) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms)
  })
  await settle()
}

const es = (i: number) => FakeEventSource.instances[i]
const drive = (fn: () => void) => act(() => fn())

async function start(gw = 'test-gw', ws = 'default') {
  const hook = renderHook(
    ({ gw, ws }) => {
      const state = useServiceRoutes(gw, ws)
      statuses.push(state.status)
      return state
    },
    { initialProps: { gw, ws } },
  )
  await settle()
  return hook
}

/** Opens `source`, delivers r1 and keeps it open for `ms`. */
async function liveFor(source: FakeEventSource, ms: number) {
  drive(() => source.open())
  drive(() => source.message(r1))
  await advance(ms)
}

/** No fetch until `ms` has passed, then exactly one. */
async function expectDelay(ms: number) {
  const before = fetches
  await advance(ms - 1)
  expect(fetches).toBe(before)
  await advance(1)
  expect(fetches).toBe(before + 1)
}

const gatewayError = (code: string) =>
  HttpResponse.json({ error: 'detail-not-for-browser', code }, { status: HTTP_STATUS[code] })

describe('flow', () => {
  it('fetches the snapshot, then watches', async () => {
    const { result } = await start()
    expect(result.current.routes).toHaveLength(2)
    expect(result.current.loaded).toBe(true)
    expect(result.current.status).toBe('connecting')
    expect(result.current.updatedAt).toBeDefined()
    expect(FakeEventSource.instances).toHaveLength(1)
    expect(es(0).url).toBe('/api/gw/test-gw/service-routes/watch?workspace=default')
    drive(() => es(0).open())
    expect(result.current.status).toBe('connecting')
    drive(() => es(0).message(r1))
    expect(result.current.status).toBe('live')
  })

  it('replaces the whole list on every event', async () => {
    const { result } = await start()
    drive(() => es(0).open())
    drive(() => es(0).message({ snapshot: { revision: 'r2', routes: [other] } }))
    expect(result.current.routes).toEqual([other])
  })

  it('an event without routes removes every route', async () => {
    const { result } = await start()
    drive(() => es(0).message({ snapshot: { revision: 'r3' } }))
    expect(result.current.routes).toEqual([])
    expect(result.current.loaded).toBe(true)
  })

  it('an event with the same revision changes nothing', async () => {
    const { result } = await start()
    drive(() => es(0).open())
    drive(() => es(0).message(r1))
    const prev = result.current
    drive(() => es(0).message(r1))
    expect(result.current).toBe(prev)
  })

  it('the first stream snapshot goes live even with the same revision as the GET', async () => {
    const { result } = await start()
    const routes = result.current.routes
    drive(() => es(0).open())
    drive(() => es(0).message(r1))
    expect(result.current.status).toBe('live')
    expect(result.current.routes).toBe(routes)
  })

  it('a reconnect with an identical revision goes from stale to live', async () => {
    const { result } = await start()
    drive(() => es(0).open())
    drive(() => es(0).message(r1))
    const { routes, updatedAt } = result.current
    await advance(5)
    drive(() => es(0).fail())
    expect(result.current.status).toBe('stale')
    await advance(1000)
    expect(fetches).toBe(2)
    expect(result.current.status).toBe('stale')
    drive(() => es(1).open())
    drive(() => es(1).message(r1))
    expect(result.current.status).toBe('live')
    expect(result.current.routes).toBe(routes)
    expect(result.current.updatedAt).toBe(updatedAt)
  })

  it('a malformed snapshot GET is rejected without clearing a valid one', async () => {
    const { result } = await start()
    drive(() => es(0).open())
    drive(() => es(0).message(r1))
    const routes = result.current.routes
    respond = () => HttpResponse.json({ snapshot: { routes: {} } })
    drive(() => es(0).fail())
    await advance(1000)
    expect(fetches).toBe(2)
    expect(result.current.routes).toBe(routes)
    expect(result.current.status).toBe('stale')
    expect(FakeEventSource.instances).toHaveLength(1)
    await expectDelay(2000)
  })
})

const PERMANENT = [
  ['Unimplemented', 'unsupported'],
  ['PermissionDenied', 'denied'],
  ['Unauthenticated', 'unauthenticated'],
  ['InvalidArgument', 'invalid'],
  ['FailedPrecondition', 'disabled'],
] as const

describe('error table', () => {
  describe.each(PERMANENT)('%s', (code, kind) => {
    it('from the snapshot GET clears the routes and never reconnects', async () => {
      respond = () => gatewayError(code)
      const { result } = await start()
      expect(result.current.status).toBe('stopped')
      expect(result.current.stopped).toBe(kind)
      expect(result.current.routes).toEqual([])
      expect(result.current.loaded).toBe(false)
      await advance(120_000)
      expect(fetches).toBe(1)
      expect(FakeEventSource.instances).toHaveLength(0)
    })

    it('from the stream clears the routes and never reconnects', async () => {
      // After routes arrived, FailedPrecondition is a route-level failure (below).
      if (code === 'FailedPrecondition') return
      const { result } = await start()
      drive(() => es(0).open())
      drive(() => es(0).message(r1))
      drive(() => es(0).named('error', { code }))
      expect(result.current.status).toBe('stopped')
      expect(result.current.stopped).toBe(kind)
      expect(result.current.routes).toEqual([])
      expect(result.current.loaded).toBe(false)
      expect(result.current.updatedAt).toBeUndefined()
      expect(es(0).closed).toBe(true)
      await advance(120_000)
      expect(fetches).toBe(1)
      expect(FakeEventSource.instances).toHaveLength(1)
    })
  })

  // Upstream also answers FailedPrecondition when one route cannot be listed
  // (hostname unavailable or too long), so once routes arrived it is transient.
  it('FailedPrecondition after routes arrived keeps them stale and reconnects', async () => {
    const { result } = await start()
    drive(() => es(0).open())
    drive(() => es(0).message(r1))
    drive(() => es(0).named('error', { code: 'FailedPrecondition' }))
    expect(result.current.status).toBe('stale')
    expect(result.current.stopped).toBeUndefined()
    expect(result.current.routes).toHaveLength(2)
    await expectDelay(1000)
  })

  it('FailedPrecondition from a later snapshot GET keeps the routes stale', async () => {
    const { result } = await start()
    drive(() => es(0).fail())
    respond = () => gatewayError('FailedPrecondition')
    await advance(1000)
    expect(result.current.status).toBe('stale')
    expect(result.current.stopped).toBeUndefined()
    expect(result.current.routes).toHaveLength(2)
    await expectDelay(2000)
  })

  it('retry restarts a stopped scope from scratch and does not poll on its own', async () => {
    respond = () => gatewayError('FailedPrecondition')
    const { result } = await start()
    expect(result.current.stopped).toBe('disabled')
    await advance(120_000)
    expect(fetches).toBe(1)
    respond = () => HttpResponse.json(r1)
    drive(() => result.current.retry())
    expect(result.current.status).toBe('connecting')
    expect(result.current.stopped).toBeUndefined()
    await settle()
    expect(fetches).toBe(2)
    expect(result.current.routes).toHaveLength(2)
    expect(FakeEventSource.instances).toHaveLength(1)
    drive(() => es(0).open())
    drive(() => es(0).message(r1))
    expect(result.current.status).toBe('live')
  })

  it('Unauthenticated resumes only after the gateway or workspace changes', async () => {
    respond = () => gatewayError('Unauthenticated')
    const { result, rerender } = await start()
    expect(result.current.stopped).toBe('unauthenticated')
    await advance(60_000)
    expect(fetches).toBe(1)
    respond = () => HttpResponse.json(r1)
    rerender({ gw: 'other', ws: 'default' })
    await settle()
    expect(fetches).toBe(2)
    expect(result.current.status).toBe('connecting')
    expect(result.current.routes).toHaveLength(2)
  })

  describe.each([['Unavailable'], ['DeadlineExceeded']])('%s', (code) => {
    it('from the snapshot GET is stale and reconnects', async () => {
      respond = () => gatewayError(code)
      const { result } = await start()
      expect(result.current.status).toBe('stale')
      expect(result.current.stopped).toBeUndefined()
      respond = () => HttpResponse.json(r1)
      await expectDelay(1000)
      expect(FakeEventSource.instances).toHaveLength(1)
      expect(result.current.routes).toHaveLength(2)
    })

    it('from the stream keeps the routes stale and reconnects', async () => {
      const { result } = await start()
      drive(() => es(0).open())
      drive(() => es(0).message(r1))
      const { routes, updatedAt } = result.current
      drive(() => es(0).named('error', { code }))
      expect(result.current.routes).toBe(routes)
      expect(result.current.status).toBe('stale')
      expect(result.current.updatedAt).toBe(updatedAt)
      await expectDelay(1000)
      expect(FakeEventSource.instances).toHaveLength(2)
    })
  })

  it('a network failure keeps the routes stale and reconnects', async () => {
    const { result } = await start()
    drive(() => es(0).open())
    drive(() => es(0).message(r1))
    const routes = result.current.routes
    // (b) a transport error on the stream
    drive(() => es(0).fail())
    expect(result.current.status).toBe('stale')
    // (a) the snapshot GET fails at the network level
    respond = () => HttpResponse.error()
    await expectDelay(1000)
    expect(result.current.routes).toBe(routes)
    expect(result.current.status).toBe('stale')
    expect(FakeEventSource.instances).toHaveLength(1)
    respond = () => HttpResponse.json(r1)
    await expectDelay(2000)
    expect(FakeEventSource.instances).toHaveLength(2)
  })

  it('a gateway error event shows no gateway text', async () => {
    const { result } = await start()
    drive(() => es(0).named('error', { code: 'Unavailable', error: 'detail-not-for-browser' }))
    expect(result.current.status).toBe('stale')
    expect(JSON.stringify(result.current)).not.toContain('detail-not-for-browser')
  })
})

describe('reconnect', () => {
  it('a healthy clean end reconnects at once and is live again once the new stream delivers', async () => {
    const { result } = await start()
    await liveFor(es(0), 10_000)
    statuses = []
    drive(() => es(0).named('end', {}))
    await settle()
    expect(fetches).toBe(2)
    expect(FakeEventSource.instances).toHaveLength(2)
    expect(result.current.status).toBe('connecting')
    drive(() => es(1).open())
    drive(() => es(1).message(r1))
    expect(result.current.status).toBe('live')
    expect(statuses).not.toContain('stale')
  })

  it('a short clean connection backs off', async () => {
    const { result } = await start()
    await liveFor(es(0), 9_999)
    drive(() => es(0).named('end', {}))
    expect(result.current.status).toBe('stale')
    await expectDelay(1000)
  })

  it('an end without a snapshot backs off', async () => {
    const { result } = await start()
    drive(() => es(0).open())
    await advance(20_000)
    drive(() => es(0).named('end', {}))
    expect(result.current.status).toBe('stale')
    await expectDelay(1000)
  })

  it('backoff grows across short connections and resets only after a healthy one', async () => {
    await start()
    drive(() => es(0).fail())
    await expectDelay(1000)
    drive(() => es(1).fail())
    await expectDelay(2000)
    drive(() => es(2).fail())
    await expectDelay(4000)
    await liveFor(es(3), 10_000)
    drive(() => es(3).fail())
    await expectDelay(1000)
    await liveFor(es(4), 9_999)
    drive(() => es(4).fail())
    await expectDelay(2000)
  })

  it('backoff applies jitter', async () => {
    vi.spyOn(Math, 'random').mockReturnValue(0)
    await start()
    drive(() => es(0).fail())
    await expectDelay(800)
  })

  it('only one reconnect timer at a time', async () => {
    await start()
    drive(() => es(0).fail())
    drive(() => es(0).named('error', { code: 'Unavailable' }))
    drive(() => es(0).fail())
    await advance(1000)
    drive(() => es(1).open())
    await advance(59_000)
    // One reconnect; the new connection is still open, so nothing more.
    expect(fetches).toBe(2)
    expect(FakeEventSource.instances).toHaveLength(2)
  })
})

describe('watchdog', () => {
  it('a stalled connection goes stale at 90 s and reconnects through backoff', async () => {
    const { result } = await start()
    drive(() => es(0).open())
    drive(() => es(0).message(r1))
    await advance(80_000)
    expect(result.current.status).toBe('live')
    expect(fetches).toBe(1)
    await advance(9_999)
    expect(result.current.status).toBe('live')
    await advance(1)
    expect(result.current.status).toBe('stale')
    expect(es(0).closed).toBe(true)
    expect(fetches).toBe(1)
    await advance(1000)
    expect(fetches).toBe(2)
    expect(FakeEventSource.instances).toHaveLength(2)
  })

  it('a clean end before 90 s clears the watchdog', async () => {
    const { result } = await start()
    drive(() => es(0).open())
    drive(() => es(0).message(r1))
    await advance(60_000)
    drive(() => es(0).named('end', {}))
    await settle()
    expect(FakeEventSource.instances).toHaveLength(2)
    drive(() => es(1).open())
    drive(() => es(1).message(r1))
    await advance(31_000)
    expect(result.current.status).toBe('live')
    expect(es(1).closed).toBe(false)
    expect(fetches).toBe(2)
  })

  it('a watchdog from a superseded generation is ignored', async () => {
    const { result } = await start()
    drive(() => es(0).open())
    await advance(5_000)
    drive(() => es(0).fail())
    await advance(1000)
    drive(() => es(1).open())
    drive(() => es(1).message(r1))
    await advance(85_000)
    expect(result.current.status).toBe('live')
    expect(es(1).closed).toBe(false)
    expect(fetches).toBe(2)
  })
})

describe('deadlines', () => {
  /** The snapshot GET never answers; returns the signals of the held requests. */
  const hang = () => {
    const signals: AbortSignal[] = []
    respond = (request) => {
      signals.push(request.signal)
      return new Promise<Response>(() => {})
    }
    return signals
  }

  it('a snapshot GET that never answers is aborted at 15 s and retried with backoff', async () => {
    const signals = hang()
    const { result } = await start()
    expect(result.current.status).toBe('connecting')
    await advance(14_999)
    expect(signals[0].aborted).toBe(false)
    expect(result.current.status).toBe('connecting')
    await advance(1)
    expect(signals[0].aborted).toBe(true)
    expect(result.current.status).toBe('stale')
    expect(FakeEventSource.instances).toHaveLength(0)
    await expectDelay(1000)
    await advance(15_000)
    expect(signals[1].aborted).toBe(true)
    await expectDelay(2000)
  })

  it('an EventSource that never opens is closed at 15 s and retried with backoff', async () => {
    const { result } = await start()
    await advance(14_999)
    expect(es(0).closed).toBe(false)
    await advance(1)
    expect(es(0).closed).toBe(true)
    expect(result.current.status).toBe('stale')
    expect(result.current.routes).toHaveLength(2)
    await expectDelay(1000)
    expect(FakeEventSource.instances).toHaveLength(2)
    drive(() => es(1).open())
    await advance(60_000)
    expect(es(1).closed).toBe(false)
  })

  it('a planned reconnect is not Live until the new stream delivers, and stalls go stale', async () => {
    const { result } = await start()
    await liveFor(es(0), 10_000)
    expect(result.current.status).toBe('live')
    const signals = hang()
    statuses = []
    drive(() => es(0).named('end', {}))
    await settle()
    expect(result.current.status).toBe('connecting')
    await advance(15_000)
    expect(signals[0].aborted).toBe(true)
    expect(result.current.status).toBe('stale')
    expect(statuses).not.toContain('live')
  })
})

describe('generations', () => {
  it('events from a superseded connection are ignored', async () => {
    const { result } = await start()
    drive(() => es(0).fail())
    await advance(1000)
    expect(FakeEventSource.instances).toHaveLength(2)
    drive(() => es(1).open())
    const before = result.current
    drive(() => es(0).message({ snapshot: { revision: 'r9', routes: [other] } }))
    drive(() => es(0).named('end', {}))
    drive(() => es(0).open())
    await advance(89_000)
    expect(result.current).toBe(before)
    expect(fetches).toBe(2)
  })

  it('a malformed event changes nothing', async () => {
    const { result } = await start()
    const routes = result.current.routes
    drive(() => es(0).open())
    drive(() => es(0).message('not json'))
    drive(() => es(0).message({ snapshot: { routes: {} } }))
    expect(result.current.status).toBe('connecting')
    expect(result.current.routes).toBe(routes)
    drive(() => es(0).fail())
    await expectDelay(1000)
    // Open 10 s with only malformed events: not healthy, so no backoff reset.
    drive(() => es(1).open())
    drive(() => es(1).message('not json'))
    await advance(10_000)
    drive(() => es(1).fail())
    await expectDelay(2000)
  })

  it('switching workspace closes the stream and drops the old routes', async () => {
    const { result, rerender } = await start()
    expect(result.current.routes).toHaveLength(2)
    rerender({ gw: 'test-gw', ws: 'team' })
    expect(es(0).closed).toBe(true)
    expect(result.current.routes).toEqual([])
    expect(result.current.loaded).toBe(false)
    await settle()
    expect(es(1).url).toMatch(/workspace=team$/)
  })

  it('switching gateway closes the stream', async () => {
    const { rerender } = await start()
    rerender({ gw: 'other', ws: 'default' })
    expect(es(0).closed).toBe(true)
  })

  it('a late snapshot for the old workspace is ignored and its fetch is aborted', async () => {
    const teamRoute: DiscoveredServiceRoute = { workspace: 'team', sandbox: 'sb', name: 'web' }
    let release!: () => void
    const held = new Promise<void>((r) => (release = r))
    let aborted: boolean | undefined
    respond = async (request) => {
      if (new URL(request.url).searchParams.get('workspace') === 'team')
        return HttpResponse.json({ snapshot: { revision: 't1', routes: [teamRoute] } })
      await held
      aborted = request.signal.aborted
      return HttpResponse.json({ snapshot: { revision: 'd1', routes: [web] } })
    }
    const { result, rerender } = await start()
    rerender({ gw: 'test-gw', ws: 'team' })
    await settle()
    expect(result.current.routes).toEqual([teamRoute])
    release()
    await settle()
    expect(result.current.routes).toEqual([teamRoute])
    expect(aborted).toBe(true)
    expect(FakeEventSource.instances.map((s) => s.url)).not.toContainEqual(
      expect.stringMatching(/workspace=default/),
    )
  })
})
