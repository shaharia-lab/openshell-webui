import { act, renderHook } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { ApiError } from '../errors'
import {
  COMPLETING_DEADLINE_MS,
  PENDING_DEADLINE_MS,
  POLL_MS,
  POLL_TIMEOUT_MS,
  useOAuthFlow,
} from '../oauth'
import { server } from '@/test/server'

const FLOW = 'a'.repeat(64)
const URL_OK = 'https://idp.example.test/authorize?state=fake-state-1'

interface FakeTab {
  opener: unknown
  location: { href: string }
  close: ReturnType<typeof vi.fn>
}

let tab: FakeTab
let open: ReturnType<typeof vi.spyOn>

function deferred<T>() {
  let resolve!: (v: T) => void
  let reject!: (e: unknown) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

/** Serves /api/oauth/flows/:id from `answer` and counts requests per id. */
function serveFlows(answer: (id: string, n: number) => object | Promise<object> | 404) {
  const counts: Record<string, number> = {}
  server.use(
    http.get('/api/oauth/flows/:id', async ({ params }) => {
      const id = String(params.id)
      counts[id] = (counts[id] ?? 0) + 1
      const a = await answer(id, counts[id])
      if (a === 404) return HttpResponse.json({ error: 'unknown sign-in' }, { status: 404 })
      return HttpResponse.json(a)
    }),
  )
  return counts
}

const started =
  (flow_id = FLOW, authorize_url = URL_OK) =>
  () =>
    Promise.resolve({ flow_id, authorize_url })

const advance = (ms: number) => act(() => vi.advanceTimersByTimeAsync(ms))

beforeEach(() => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'] })
  tab = { opener: window, location: { href: '' }, close: vi.fn() }
  open = vi.spyOn(window, 'open').mockReturnValue(tab as unknown as Window)
})

afterEach(() => {
  vi.useRealTimers()
  vi.restoreAllMocks()
})

describe('useOAuthFlow', () => {
  it('opens the tab synchronously, then navigates it to the authorize URL', async () => {
    serveFlows(() => ({ status: 'pending' }))
    const run = deferred<{ flow_id: string; authorize_url: string }>()
    const { result } = renderHook(() => useOAuthFlow())
    expect(result.current.status).toBe('idle')
    act(() => result.current.start(() => run.promise))
    expect(open).toHaveBeenCalledWith('', '_blank')
    expect(tab.opener).toBeNull()
    expect(result.current.status).toBe('starting')
    expect(tab.location.href).toBe('')
    await act(async () => run.resolve({ flow_id: FLOW, authorize_url: URL_OK }))
    expect(tab.location.href).toBe(URL_OK)
    expect(result.current.status).toBe('pending')
    expect(result.current.fallbackUrl).toBeUndefined()
  })

  it('polls every second until the flow succeeds', async () => {
    const counts = serveFlows((_, n) => ({ status: n < 3 ? 'pending' : 'succeeded' }))
    const { result } = renderHook(() => useOAuthFlow())
    act(() => result.current.start(started()))
    await advance(0)
    expect(counts[FLOW]).toBeUndefined()
    await advance(POLL_MS)
    expect(counts[FLOW]).toBe(1)
    await advance(POLL_MS)
    expect(counts[FLOW]).toBe(2)
    expect(result.current.status).toBe('pending')
    await advance(POLL_MS)
    expect(result.current.status).toBe('succeeded')
    await advance(POLL_MS * 5)
    expect(counts[FLOW]).toBe(3)
  })

  it('reports a failed flow with its error text', async () => {
    serveFlows(() => ({ status: 'failed', error: 'the identity provider refused the request' }))
    const { result } = renderHook(() => useOAuthFlow())
    act(() => result.current.start(started()))
    await advance(POLL_MS)
    expect(result.current.status).toBe('failed')
    expect(result.current.error).toBe('the identity provider refused the request')
  })

  it('reports a cancelled flow', async () => {
    serveFlows(() => ({ status: 'cancelled' }))
    const { result } = renderHook(() => useOAuthFlow())
    act(() => result.current.start(started()))
    await advance(POLL_MS)
    expect(result.current.status).toBe('cancelled')
  })

  it('shows a fallback link when the tab is blocked', async () => {
    open.mockReturnValue(null)
    serveFlows(() => ({ status: 'pending' }))
    const { result } = renderHook(() => useOAuthFlow())
    act(() => result.current.start(started()))
    await advance(0)
    expect(result.current.status).toBe('pending')
    expect(result.current.fallbackUrl).toBe(URL_OK)
  })

  it('expires after 130 s of pending', async () => {
    serveFlows(() => ({ status: 'pending' }))
    const { result } = renderHook(() => useOAuthFlow())
    act(() => result.current.start(started()))
    await advance(PENDING_DEADLINE_MS - 2 * POLL_MS)
    expect(result.current.status).toBe('pending')
    await advance(3 * POLL_MS)
    expect(result.current.status).toBe('expired')
  })

  it('keeps polling while completing and stops after 90 s', async () => {
    const t0 = Date.now()
    const counts = serveFlows(() => ({
      status: Date.now() - t0 < 120_000 ? 'pending' : 'completing',
    }))
    const { result } = renderHook(() => useOAuthFlow())
    act(() => result.current.start(started()))
    await advance(130_000)
    expect(result.current.status).toBe('completing')
    await advance(120_000 + COMPLETING_DEADLINE_MS - 130_000 - 2 * POLL_MS)
    expect(result.current.status).toBe('completing')
    await advance(3 * POLL_MS)
    expect(result.current.status).toBe('failed')
    expect(result.current.error).toBe(
      'the sign-in is taking too long; check the result before trying again',
    )
    const n = counts[FLOW]
    await advance(10 * POLL_MS)
    expect(counts[FLOW]).toBe(n)
  })

  it('treats an unknown flow (404) as expired', async () => {
    serveFlows(() => 404)
    const { result } = renderHook(() => useOAuthFlow())
    act(() => result.current.start(started()))
    await advance(POLL_MS)
    expect(result.current.status).toBe('expired')
  })

  it('retries a failed poll', async () => {
    let n = 0
    server.use(
      http.get('/api/oauth/flows/:id', () => {
        n += 1
        return n === 1 ? HttpResponse.error() : HttpResponse.json({ status: 'succeeded' })
      }),
    )
    const { result } = renderHook(() => useOAuthFlow())
    act(() => result.current.start(started()))
    await advance(POLL_MS)
    expect(result.current.status).toBe('pending')
    await advance(POLL_MS)
    expect(result.current.status).toBe('succeeded')
  })

  it('closes the tab and fails when the start request fails', async () => {
    const { result } = renderHook(() => useOAuthFlow())
    act(() => result.current.start(() => Promise.reject(new ApiError('fake start failure', 502))))
    await advance(0)
    expect(result.current.status).toBe('failed')
    expect(result.current.error).toBe('fake start failure')
    expect(tab.close).toHaveBeenCalled()
  })

  it('refuses a non-http authorize_url', async () => {
    const counts = serveFlows(() => ({ status: 'pending' }))
    const { result } = renderHook(() => useOAuthFlow())
    act(() => result.current.start(started(FLOW, 'javascript:alert(1)')))
    await advance(POLL_MS * 2)
    expect(result.current.status).toBe('failed')
    expect(result.current.error).toBe('the sign-in address is not valid')
    expect(tab.close).toHaveBeenCalled()
    expect(tab.location.href).toBe('')
    expect(counts[FLOW]).toBeUndefined()
  })

  it('ignores a start that resolves after reset or unmount', async () => {
    const counts = serveFlows(() => ({ status: 'pending' }))
    const first = deferred<{ flow_id: string; authorize_url: string }>()
    const { result, unmount } = renderHook(() => useOAuthFlow())
    act(() => result.current.start(() => first.promise))
    act(() => result.current.reset())
    expect(result.current.status).toBe('idle')
    await act(async () => first.resolve({ flow_id: FLOW, authorize_url: URL_OK }))
    await advance(POLL_MS * 3)
    expect(result.current.status).toBe('idle')
    expect(tab.location.href).toBe('')
    expect(tab.close).toHaveBeenCalledTimes(1)

    const second = deferred<{ flow_id: string; authorize_url: string }>()
    act(() => result.current.start(() => second.promise))
    unmount()
    await act(async () => second.resolve({ flow_id: FLOW, authorize_url: URL_OK }))
    await advance(POLL_MS * 3)
    expect(tab.location.href).toBe('')
    expect(tab.close).toHaveBeenCalledTimes(2)
    expect(counts[FLOW]).toBeUndefined()
  })

  it('ignores poll results from a previous generation', async () => {
    const OLD = 'b'.repeat(64)
    const oldAnswer = deferred<object>()
    serveFlows((id) => (id === OLD ? oldAnswer.promise : { status: 'pending' }))
    const { result } = renderHook(() => useOAuthFlow())
    act(() => result.current.start(started(OLD)))
    await advance(POLL_MS) // the old flow's poll is in flight
    act(() => result.current.reset())
    act(() => result.current.start(started()))
    await advance(0)
    await act(async () => oldAnswer.resolve({ status: 'failed', error: 'fake old failure' }))
    await advance(POLL_MS)
    expect(result.current.status).toBe('pending')
    expect(result.current.error).toBeUndefined()
  })

  describe('when a status request hangs', () => {
    interface Hung {
      id: string
      signal?: AbortSignal | null
    }

    /**
     * Replaces fetch. `answer` returns the flow state, or undefined for a
     * request that settles only when it is aborted (`deaf`: not even then).
     */
    function hangingFetch(answer: (n: number) => object | undefined, deaf = false) {
      const calls: Hung[] = []
      vi.spyOn(globalThis, 'fetch').mockImplementation((input, init) => {
        const signal = init?.signal
        calls.push({ id: String(input).split('/').pop()!, signal })
        const a = answer(calls.length)
        if (a) return Promise.resolve(Response.json(a))
        return new Promise((_, reject) => {
          if (!deaf) signal?.addEventListener('abort', () => reject(signal.reason as Error))
        })
      })
      return calls
    }

    it('aborts it after a bounded time and polls again', async () => {
      const calls = hangingFetch((n) => (n === 1 ? undefined : { status: 'succeeded' }))
      const { result } = renderHook(() => useOAuthFlow())
      act(() => result.current.start(started()))
      await advance(POLL_MS + POLL_TIMEOUT_MS - 1)
      expect(calls).toHaveLength(1)
      expect(calls[0].signal?.aborted).toBe(false)
      await advance(1)
      expect(calls[0].signal?.aborted).toBe(true)
      expect(result.current.status).toBe('pending')
      expect(result.current.error).toBeUndefined()
      await advance(POLL_MS)
      expect(calls).toHaveLength(2)
      expect(result.current.status).toBe('succeeded')
    })

    it.each([
      ['rejects on abort', false],
      ['never settles', true],
    ])('expires at the pending deadline (fetch %s)', async (_, deaf) => {
      const calls = hangingFetch(() => undefined, deaf)
      const { result } = renderHook(() => useOAuthFlow())
      act(() => result.current.start(started()))
      await advance(PENDING_DEADLINE_MS - 2 * POLL_MS)
      expect(result.current.status).toBe('pending')
      await advance(4 * POLL_MS)
      expect(result.current.status).toBe('expired')
      expect(result.current.error).toBeUndefined()
      expect(calls.every((c) => c.signal?.aborted)).toBe(true)
      const n = calls.length
      await advance(10 * POLL_MS)
      expect(calls).toHaveLength(n)
    })

    it('stops at the completing deadline', async () => {
      const calls = hangingFetch((n) => (n === 1 ? { status: 'completing' } : undefined))
      const { result } = renderHook(() => useOAuthFlow())
      act(() => result.current.start(started()))
      await advance(POLL_MS)
      expect(result.current.status).toBe('completing')
      await advance(COMPLETING_DEADLINE_MS - POLL_MS)
      expect(result.current.status).toBe('completing')
      await advance(3 * POLL_MS)
      expect(result.current.status).toBe('failed')
      expect(result.current.error).toBe(
        'the sign-in is taking too long; check the result before trying again',
      )
      expect(calls.at(-1)?.signal?.aborted).toBe(true)
    })

    it('aborts it on reset, and a new start polls only its own flow', async () => {
      const NEXT = 'c'.repeat(64)
      const calls = hangingFetch(() => undefined)
      const { result } = renderHook(() => useOAuthFlow())
      act(() => result.current.start(started()))
      await advance(POLL_MS)
      expect(calls[0].signal?.aborted).toBe(false)
      act(() => result.current.reset())
      expect(calls[0].signal?.aborted).toBe(true)
      act(() => result.current.start(started(NEXT)))
      await advance(POLL_MS)
      expect(calls.map((c) => c.id)).toEqual([FLOW, NEXT])
      expect(calls[1].signal?.aborted).toBe(false)
      expect(result.current.status).toBe('pending')
      expect(result.current.error).toBeUndefined()
    })

    it('aborts it on unmount and polls no more', async () => {
      const calls = hangingFetch(() => undefined)
      const { result, unmount } = renderHook(() => useOAuthFlow())
      act(() => result.current.start(started()))
      await advance(POLL_MS)
      unmount()
      expect(calls[0].signal?.aborted).toBe(true)
      await advance(POLL_TIMEOUT_MS + 2 * POLL_MS)
      expect(calls).toHaveLength(1)
    })
  })

  it('ignores a second start while one is in progress', async () => {
    serveFlows(() => ({ status: 'pending' }))
    const second = vi.fn(started())
    const { result } = renderHook(() => useOAuthFlow())
    act(() => result.current.start(started()))
    act(() => result.current.start(second))
    await advance(0)
    act(() => result.current.start(second))
    expect(second).not.toHaveBeenCalled()
    expect(open).toHaveBeenCalledTimes(1)
  })
})
