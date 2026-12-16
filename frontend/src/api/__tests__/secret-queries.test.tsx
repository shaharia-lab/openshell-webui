import { QueryClientProvider, focusManager, type QueryClient } from '@tanstack/react-query'
import { act, renderHook, waitFor } from '@testing-library/react'
import { http, HttpResponse, delay } from 'msw'
import type { ReactNode } from 'react'
import { afterEach, describe, expect, it } from 'vitest'

import { qk, useSecret, useSecrets } from '../queries'
import { ALL_WORKSPACES } from '../types'
import { createQueryClient } from '@/app/query-client'
import { usePreferences } from '@/lib/preferences'
import { server } from '@/test/server'

const wrap = (client: QueryClient) =>
  function Wrapper({ children }: { children: ReactNode }) {
    return <QueryClientProvider client={client}>{children}</QueryClientProvider>
  }

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms))

function countSecrets(status: number, body: object) {
  const seen = { calls: 0 }
  server.use(
    http.get('/api/gw/:gw/secrets', () => {
      seen.calls++
      return HttpResponse.json(body, { status })
    }),
  )
  return seen
}

afterEach(() => {
  usePreferences.setState({ refreshInterval: 0 })
  focusManager.setFocused(undefined)
})

describe('useSecrets', () => {
  it('sends nothing for all workspaces', async () => {
    const seen = countSecrets(200, {})
    const { result } = renderHook(() => useSecrets('gw', ALL_WORKSPACES), {
      wrapper: wrap(createQueryClient()),
    })
    await sleep(100)
    expect(seen.calls).toBe(0)
    expect(result.current.fetchStatus).toBe('idle')
  })

  for (const [status, code] of [
    [501, 'Unimplemented'],
    [403, 'PermissionDenied'],
  ] as const) {
    it(`stops on ${code}`, async () => {
      // A short period, outside the menu's choices, so a stray poll shows up quickly.
      usePreferences.setState({ refreshInterval: 1000 as 5000 })
      const seen = countSecrets(status, { error: 'x', code })
      const { result } = renderHook(() => useSecrets('gw', 'team'), {
        wrapper: wrap(createQueryClient()),
      })
      await waitFor(() => expect(result.current.isError).toBe(true))
      await sleep(2500)
      expect(seen.calls).toBe(1)
    })
  }

  it('does not refetch on window focus after a permanent error', async () => {
    for (const [status, code, permanent] of [
      [501, 'Unimplemented', true],
      [403, 'PermissionDenied', true],
      // control: a non-permanent error (not retried, so it settles at once)
      [400, 'InvalidArgument', false],
    ] as const) {
      const seen = countSecrets(status, { error: 'x', code })
      const { result, unmount } = renderHook(() => useSecrets('gw', 'team'), {
        wrapper: wrap(createQueryClient()),
      })
      await waitFor(() => expect(result.current.isError).toBe(true))
      act(() => {
        focusManager.setFocused(false)
        focusManager.setFocused(true)
      })
      await sleep(200)
      expect(seen.calls, code).toBe(permanent ? 1 : 2)
      unmount()
    }
  }, 10_000)

  it("does not show the previous scope's secrets", async () => {
    server.use(
      http.get('/api/gw/:gw/secrets', async ({ request }) => {
        const ws = new URL(request.url).searchParams.get('workspace')
        await delay(ws === 'a' ? 300 : 50)
        return HttpResponse.json({ secrets: [{ metadata: { name: `${ws}-secret` } }] })
      }),
    )
    const seen: (string | undefined)[][] = []
    const { result, rerender } = renderHook(
      ({ ws }) => {
        const q = useSecrets('gw', ws)
        seen.push((q.data?.secrets ?? []).map((s) => s.metadata?.name))
        return q
      },
      { wrapper: wrap(createQueryClient()), initialProps: { ws: 'a' } },
    )
    rerender({ ws: 'b' })
    expect(result.current.data).toBeUndefined()
    await waitFor(() => expect(result.current.data?.secrets?.[0].metadata?.name).toBe('b-secret'))
    await sleep(350)
    expect(seen.flat()).not.toContain('a-secret')
    expect(result.current.data?.secrets?.[0].metadata?.name).toBe('b-secret')
  })
})

describe('useSecret', () => {
  it('refetches on mount even with fresh cached data', async () => {
    server.use(
      http.get('/api/gw/:gw/secrets/:name', () =>
        HttpResponse.json({ secret: { metadata: { name: 'db', resource_version: '4' } } }),
      ),
    )
    const client = createQueryClient()
    client.setQueryData(qk.gwRead('gw', 'secrets/db', { workspace: 'team' }), {
      secret: { metadata: { name: 'db', resource_version: '3' } },
    })
    const { result } = renderHook(() => useSecret('gw', 'team', 'db'), { wrapper: wrap(client) })
    await waitFor(() => expect(result.current.isFetchedAfterMount).toBe(true))
    expect(result.current.data?.secret?.metadata?.resource_version).toBe('4')
  })
})
