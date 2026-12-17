import { QueryClientProvider, type QueryClient } from '@tanstack/react-query'
import { act, renderHook } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import type { ReactNode } from 'react'
import { beforeEach, describe, expect, it, vi } from 'vitest'

import { getSession } from '../client'
import { ApiError, SAFE_TEXT } from '../errors'
import { submitValueSafe, useValueSafeSubmit } from '../value-safe'
import { createQueryClient } from '@/app/query-client'
import { server } from '@/test/server'

const SENTINEL = 'SENTINEL-fake-value-9'
const body = { provider: 'p', credential_key: 'k', material: { token: SENTINEL } }

const cacheText = (qc: QueryClient) =>
  JSON.stringify({
    queries: qc
      .getQueryCache()
      .getAll()
      .map((q) => [q.queryKey, q.state.data, q.state.error?.message]),
    mutations: qc
      .getMutationCache()
      .getAll()
      .map((m) => [m.state.variables, m.state.data, m.state.error?.message]),
  })

let qc: QueryClient
const wrapper = ({ children }: { children: ReactNode }) => (
  <QueryClientProvider client={qc}>{children}</QueryClientProvider>
)

beforeEach(async () => {
  qc = createQueryClient()
  await getSession(true)
})

describe('submitValueSafe', () => {
  it('returns the response and leaves the value in no cache, on success', async () => {
    server.use(
      http.post('/api/gw/:gw/call/ConfigureProviderRefresh', () =>
        HttpResponse.json({ status: { credential_key: 'k' } }),
      ),
    )
    const res = await submitValueSafe(qc, 'gw', 'default', 'ConfigureProviderRefresh', body)
    expect(res).toEqual({ status: { credential_key: 'k' } })
    expect(cacheText(qc)).not.toContain(SENTINEL)
    expect(qc.getMutationCache().getAll()).toHaveLength(0)
  })

  it('leaves the value in no cache on failure and invalidates gateway and audit queries either way', async () => {
    qc.setQueryData(['gw', 'gw', 'x'], { a: 1 })
    qc.setQueryData(['audit', 50], { entries: [] })
    server.use(
      http.post('/api/gw/:gw/call/ConfigureProviderRefresh', () =>
        HttpResponse.json({ error: `bad ${SENTINEL}`, code: 'InvalidArgument' }, { status: 400 }),
      ),
    )
    await expect(
      submitValueSafe(qc, 'gw', 'default', 'ConfigureProviderRefresh', body),
    ).rejects.toBeInstanceOf(ApiError)
    expect(cacheText(qc)).not.toContain(SENTINEL)
    expect(qc.getQueryState(['gw', 'gw', 'x'])?.isInvalidated).toBe(true)
    expect(qc.getQueryState(['audit', 50])?.isInvalidated).toBe(true)
  })
})

describe('useValueSafeSubmit', () => {
  it('run ignores a second submit while pending and always clears', async () => {
    const { result } = renderHook(() => useValueSafeSubmit(), { wrapper })
    let release!: () => void
    const held = new Promise<void>((r) => (release = r))
    const op = vi.fn(() => held)
    const clear = vi.fn()
    let first!: Promise<boolean>
    act(() => {
      first = result.current.run(op, clear)
    })
    expect(result.current.pending).toBe(true)
    expect(await result.current.run(op, clear)).toBe(false) // ignored
    // Two clicks in one tick: the second is caught by the ref, not by state.
    const { result: r2 } = renderHook(() => useValueSafeSubmit(), { wrapper })
    let a!: Promise<boolean>, b!: Promise<boolean>
    const op2 = vi.fn(() => Promise.resolve())
    await act(async () => {
      a = r2.current.run(op2, () => {})
      b = r2.current.run(op2, () => {})
      await Promise.all([a, b])
    })
    expect([await a, await b]).toEqual([true, false])
    expect(op2).toHaveBeenCalledTimes(1)

    await act(async () => {
      release()
      expect(await first).toBe(true)
    })
    expect(op).toHaveBeenCalledTimes(1)
    expect(op).toHaveBeenCalledWith(qc)
    expect(clear).toHaveBeenCalledTimes(1)
    expect(result.current.pending).toBe(false)
    expect(result.current.error).toBeNull()
  })

  it('error is fixed text, never the error message', async () => {
    const clear = vi.fn()
    const failing = async () => {
      throw new ApiError(`boom ${SENTINEL}`, 400, 'InvalidArgument')
    }
    const { result } = renderHook(() => useValueSafeSubmit(), { wrapper })
    let ok: boolean | undefined
    await act(async () => {
      ok = await result.current.run(failing, clear)
    })
    expect(ok).toBe(false)
    expect(clear).toHaveBeenCalled()
    expect(result.current.error).toBe(SAFE_TEXT.invalid)
    expect(result.current.error).not.toContain(SENTINEL)
    // with a specific mapper
    const { result: r2 } = renderHook(() => useValueSafeSubmit(() => 'Feature text.'), { wrapper })
    await act(async () => {
      await r2.current.run(failing, clear)
    })
    expect(r2.current.error).toBe('Feature text.')
    act(() => r2.current.reset())
    expect(r2.current.error).toBeNull()
  })
})
