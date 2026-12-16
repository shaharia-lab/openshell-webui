import { focusManager, QueryClientProvider } from '@tanstack/react-query'
import { act, renderHook, waitFor } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import type { ReactNode } from 'react'
import { describe, expect, it } from 'vitest'

import { useProviderModels, useProviders, useSandboxes } from '../queries'
import { createQueryClient } from '@/app/query-client'
import { usePreferences, type RefreshInterval } from '@/lib/preferences'
import { server } from '@/test/server'

describe('useSandboxes', () => {
  it('polls quickly while a sandbox changes phase, even with auto-refresh off', async () => {
    usePreferences.setState({ refreshInterval: 0 })
    const phases = ['SANDBOX_PHASE_STARTING', 'SANDBOX_PHASE_READY']
    let calls = 0
    server.use(
      http.get('/api/gw/:gw/sandboxes', () => {
        const phase = phases[Math.min(calls++, phases.length - 1)]
        return HttpResponse.json({ sandboxes: [{ metadata: { name: 'box' }, status: { phase } }] })
      }),
    )
    const client = createQueryClient()
    const wrapper = ({ children }: { children: ReactNode }) => (
      <QueryClientProvider client={client}>{children}</QueryClientProvider>
    )
    const { result } = renderHook(() => useSandboxes('gw', 'default'), { wrapper })
    await waitFor(() =>
      expect(result.current.data?.sandboxes?.[0].status?.phase).toBe('SANDBOX_PHASE_STARTING'),
    )
    await waitFor(
      () => expect(result.current.data?.sandboxes?.[0].status?.phase).toBe('SANDBOX_PHASE_READY'),
      {
        timeout: 4000,
      },
    )
    // Once ready, polling stops (auto-refresh is off).
    await new Promise((r) => setTimeout(r, 2500))
    expect(calls).toBe(2)
  })
})

function wrapperFor() {
  const client = createQueryClient()
  // Stale at once, so a focus or interval refetch would happen if enabled.
  client.setDefaultOptions({ queries: { staleTime: 0 } })
  return ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>{children}</QueryClientProvider>
  )
}

const endpoint = (id: string) => ({
  source: 'endpoint',
  server: 'llamacpp',
  models: [{ id, status: 'loaded', context: 32768 }],
})

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms))

describe('useProviderModels', () => {
  it('does not poll or retry, even with auto-refresh on', async () => {
    // Shorter than any choice in the UI, so a poll would show within the test.
    usePreferences.setState({ refreshInterval: 500 as unknown as RefreshInterval })
    let calls = 0
    server.use(
      http.get('/api/gw/:gw/providers/:name/models', () => {
        calls++
        return HttpResponse.json({ error: 'provider lookup failed' }, { status: 502 })
      }),
    )
    const { result } = renderHook(() => useProviderModels('gw', 'a', 'llama'), {
      wrapper: wrapperFor(),
    })
    await waitFor(() => expect(result.current.isError).toBe(true))
    await sleep(1500)
    expect(calls).toBe(1)
    expect(result.current.isError).toBe(true)
  })

  it('does not refetch on window focus', async () => {
    usePreferences.setState({ refreshInterval: 0 })
    let calls = 0
    server.use(
      http.get('/api/gw/:gw/providers/:name/models', () => {
        calls++
        return HttpResponse.json(endpoint('model-a'))
      }),
    )
    const { result } = renderHook(() => useProviderModels('gw', 'a', 'llama'), {
      wrapper: wrapperFor(),
    })
    await waitFor(() => expect(result.current.isSuccess).toBe(true))
    act(() => {
      focusManager.setFocused(false)
      focusManager.setFocused(true)
    })
    await sleep(100)
    expect(calls).toBe(1)
    focusManager.setFocused(undefined)
  })

  it('keys by workspace and drops the previous result', async () => {
    usePreferences.setState({ refreshInterval: 0 })
    const seen: URL[] = []
    server.use(
      http.get('/api/gw/:gw/providers/:name/models', async ({ request }) => {
        const url = new URL(request.url)
        seen.push(url)
        if (url.searchParams.get('workspace') === 'b') await new Promise(() => {})
        return HttpResponse.json(endpoint('model-a'))
      }),
    )
    const { result, rerender } = renderHook(({ ws }) => useProviderModels('gw', ws, 'llama'), {
      wrapper: wrapperFor(),
      initialProps: { ws: 'a' },
    })
    await waitFor(() => expect(result.current.data).toEqual(endpoint('model-a')))
    rerender({ ws: 'b' })
    await waitFor(() => expect(seen).toHaveLength(2))
    expect(result.current.data).toBeUndefined()
    expect(seen[1].pathname).toBe('/api/gw/gw/providers/llama/models')
    expect(seen[1].searchParams.get('workspace')).toBe('b')
  })

  it('is disabled for the all-workspaces selector', async () => {
    usePreferences.setState({ refreshInterval: 0 })
    let calls = 0
    server.use(
      http.get('/api/gw/:gw/providers/:name/models', () => {
        calls++
        return HttpResponse.json(endpoint('x'))
      }),
    )
    renderHook(() => useProviderModels('gw', '*', 'llama'), { wrapper: wrapperFor() })
    await sleep(100)
    expect(calls).toBe(0)
  })
})

describe('useProviders', () => {
  it("drops the previous workspace's rows", async () => {
    usePreferences.setState({ refreshInterval: 0 })
    server.use(
      http.get('/api/gw/:gw/providers', async ({ request }) => {
        if (new URL(request.url).searchParams.get('workspace') === 'b') await new Promise(() => {})
        return HttpResponse.json({ providers: [{ metadata: { name: 'old' } }] })
      }),
    )
    const { result, rerender } = renderHook(({ ws }) => useProviders('gw', ws), {
      wrapper: wrapperFor(),
      initialProps: { ws: 'a' },
    })
    await waitFor(() => expect(result.current.data?.providers?.[0].metadata?.name).toBe('old'))
    rerender({ ws: 'b' })
    await waitFor(() => expect(result.current.isPending).toBe(true))
    expect(result.current.data).toBeUndefined()
  })
})
