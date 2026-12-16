import { QueryClientProvider, useQuery, type QueryClient } from '@tanstack/react-query'
import { act, renderHook, waitFor } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import type { ReactNode } from 'react'
import { describe, expect, it } from 'vitest'

import { useAddGateway, useRemoveGateway, useSetDefaultGateway } from '../gateway-registry'
import { qk, useGateways } from '../queries'
import { createQueryClient } from '@/app/query-client'
import { gateway, server } from '@/test/server'

const wrap = (client: QueryClient) =>
  function Wrapper({ children }: { children: ReactNode }) {
    return <QueryClientProvider client={client}>{children}</QueryClientProvider>
  }

describe('gateway registry hooks', () => {
  it('useRemoveGateway refetches the gateway list and drops the gateway cache', async () => {
    let lists = 0
    const deleted: string[] = []
    server.use(
      http.get('/api/gateways', () => {
        lists++
        return HttpResponse.json(deleted.length ? [] : [gateway])
      }),
      http.delete('/api/gateways/:name', ({ params }) => {
        deleted.push(String(params.name))
        return new HttpResponse(null, { status: 204 })
      }),
    )
    const qc = createQueryClient()
    qc.setQueryData(qk.gwRead('a b', 'sandboxes'), { sandboxes: [] })
    const { result } = renderHook(
      () => ({
        list: useGateways(),
        other: useQuery({ queryKey: qk.gwRead('keep', 'x'), queryFn: () => 1 }),
        remove: useRemoveGateway(),
      }),
      { wrapper: wrap(qc) },
    )
    await waitFor(() => expect(result.current.list.data).toHaveLength(1))
    const before = lists
    await act(() => result.current.remove.mutateAsync('a b'))
    expect(deleted).toEqual(['a b'])
    await waitFor(() => expect(lists).toBeGreaterThan(before))
    await waitFor(() => expect(result.current.list.data).toEqual([]))
    expect(qc.getQueryData(qk.gwRead('a b', 'sandboxes'))).toBeUndefined()
    expect(qc.getQueryData(qk.gwRead('keep', 'x'))).toBe(1)
  })

  it('useAddGateway posts the request and returns the result', async () => {
    let body: unknown
    server.use(
      http.post('/api/gateways', async ({ request }) => {
        body = await request.json()
        return HttpResponse.json({ gateway, reachable: true }, { status: 201 })
      }),
    )
    const { result } = renderHook(() => useAddGateway(), { wrapper: wrap(createQueryClient()) })
    const res = await act(() =>
      result.current.mutateAsync({
        mode: 'plaintext',
        endpoint: 'http://127.0.0.1:8080',
        set_default: true,
      }),
    )
    expect(res.reachable).toBe(true)
    expect(body).toEqual({
      mode: 'plaintext',
      endpoint: 'http://127.0.0.1:8080',
      set_default: true,
    })
  })

  it('useSetDefaultGateway posts to the gateway default route', async () => {
    const seen: string[] = []
    server.use(
      http.post('/api/gateways/:name/default', ({ params }) => {
        seen.push(String(params.name))
        return HttpResponse.json({ active: params.name, env_override: 'other' })
      }),
    )
    const { result } = renderHook(() => useSetDefaultGateway(), {
      wrapper: wrap(createQueryClient()),
    })
    const res = await act(() => result.current.mutateAsync('dev'))
    expect(seen).toEqual(['dev'])
    expect(res.env_override).toBe('other')
  })
})
