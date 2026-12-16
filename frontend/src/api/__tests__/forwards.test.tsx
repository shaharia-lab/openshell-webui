import { QueryClientProvider } from '@tanstack/react-query'
import { act, renderHook, waitFor } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import type { ReactNode } from 'react'
import { describe, expect, it } from 'vitest'

import { ApiError } from '../errors'
import { useStartForward, useStopForward } from '../mutations'
import { useForwards } from '../queries'
import type { ForwardInfo } from '../types'
import { createQueryClient } from '@/app/query-client'
import { GW, server } from '@/test/server'

const fwd: ForwardInfo = {
  id: 'f1',
  gw: GW,
  workspace: 'default',
  sandbox: 'sb',
  target: { kind: 'tcp', target_host: '127.0.0.1', target_port: 8080 },
  local_addr: '127.0.0.1:54321',
  created_at: '2026-12-16T00:00:00Z',
  connections: 0,
}

function wrapper() {
  const client = createQueryClient()
  client.setDefaultOptions({ queries: { retry: false }, mutations: { retry: false } })
  const Wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>{children}</QueryClientProvider>
  )
  return Wrapper
}

describe('port-forward API', () => {
  it('lists forwards from /api/forwards', async () => {
    server.use(http.get('/api/forwards', () => HttpResponse.json([fwd])))
    const { result } = renderHook(() => useForwards(), { wrapper: wrapper() })
    await waitFor(() => expect(result.current.data).toEqual([fwd]))
  })

  it('starts a forward with the target JSON and workspace', async () => {
    let listCalls = 0
    let seen: { url: string; csrf: string | null; body: unknown } | undefined
    server.use(
      http.get('/api/forwards', () => {
        listCalls++
        return HttpResponse.json([])
      }),
      http.post('/api/gw/:gw/sandboxes/:name/forwards', async ({ request }) => {
        seen = {
          url: request.url,
          csrf: request.headers.get('x-csrf-token'),
          body: await request.json(),
        }
        return HttpResponse.json(fwd)
      }),
    )
    const Wrapper = wrapper()
    const { result } = renderHook(() => ({ list: useForwards(), start: useStartForward() }), {
      wrapper: Wrapper,
    })
    await waitFor(() => expect(listCalls).toBe(1))
    await act(() =>
      result.current.start.mutateAsync({
        gw: GW,
        ws: 'team',
        sandbox: 'sb',
        body: { kind: 'tcp', target_host: '127.0.0.1', target_port: 8080 },
      }),
    )
    const url = new URL(seen!.url)
    expect(url.pathname).toBe('/api/gw/test-gw/sandboxes/sb/forwards')
    expect(url.searchParams.get('workspace')).toBe('team')
    expect(seen!.csrf).toBe('token-1')
    expect(seen!.body).toEqual({ kind: 'tcp', target_host: '127.0.0.1', target_port: 8080 })
    expect(seen!.body).not.toHaveProperty('local_port')
    await waitFor(() => expect(listCalls).toBe(2))
  })

  it('stops a forward with DELETE /api/forwards/{id}', async () => {
    const paths: string[] = []
    server.use(
      http.delete('/api/forwards/:id', ({ request }) => {
        paths.push(new URL(request.url).pathname)
        return HttpResponse.json({})
      }),
    )
    const { result } = renderHook(() => useStopForward(), { wrapper: wrapper() })
    await act(() => result.current.mutateAsync('a/b'))
    expect(paths).toEqual(['/api/forwards/a%2Fb'])
  })

  it('surfaces the 409 fixed text', async () => {
    server.use(
      http.post('/api/gw/:gw/sandboxes/:name/forwards', () =>
        HttpResponse.json({ error: 'the local port is already in use' }, { status: 409 }),
      ),
    )
    const { result } = renderHook(() => useStartForward(), { wrapper: wrapper() })
    const err = await result.current
      .mutateAsync({
        gw: GW,
        ws: 'default',
        sandbox: 'sb',
        body: { kind: 'tcp', target_host: '127.0.0.1', target_port: 8080, local_port: 5000 },
      })
      .catch((e: unknown) => e)
    expect(err).toBeInstanceOf(ApiError)
    expect((err as ApiError).message).toBe('the local port is already in use')
    expect((err as ApiError).status).toBe(409)
  })
})
