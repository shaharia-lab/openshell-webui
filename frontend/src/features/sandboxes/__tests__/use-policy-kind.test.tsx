import { QueryClientProvider } from '@tanstack/react-query'
import { renderHook, waitFor } from '@testing-library/react'
import { http, HttpResponse } from 'msw'
import type { ReactNode } from 'react'
import { describe, expect, it } from 'vitest'

import { usePolicyKind } from '../detail/use-policy-kind'
import { createQueryClient } from '@/app/query-client'
import type { PolicyKind } from '@/lib/policy'
import { usePreferences } from '@/lib/preferences'
import { server, yamlEffectivePolicy } from '@/test/server'

describe('usePolicyKind', () => {
  it('never reports the previous sandbox as yaml while the next one loads', async () => {
    usePreferences.setState({ refreshInterval: 0 })
    let release!: () => void
    const held = new Promise<void>((r) => (release = r))
    const yamlPolicy = { network_policies: { allow_a: {} } }
    server.use(
      http.get('/api/gw/:gw/sandboxes/:name/policy', async ({ params }) => {
        if (params.name === 'cedar-box') {
          await held
          return HttpResponse.json({ revision: { policy: { cedar_policy: {} } } })
        }
        return HttpResponse.json({ revision: { policy: yamlPolicy } })
      }),
      http.get('/api/gw/:gw/sandboxes/:name/effective-policy', async ({ params }) => {
        if (params.name === 'cedar-box') {
          await held
          return HttpResponse.json({ policy: { cedar_policy: {} } })
        }
        return HttpResponse.json(yamlEffectivePolicy(yamlPolicy))
      }),
    )
    const client = createQueryClient()
    const wrapper = ({ children }: { children: ReactNode }) => (
      <QueryClientProvider client={client}>{children}</QueryClientProvider>
    )
    const seen: PolicyKind[] = []
    const { result, rerender } = renderHook(
      ({ name }) => {
        const r = usePolicyKind('gw', 'default', name)
        seen.push(r.kind)
        return r
      },
      { wrapper, initialProps: { name: 'yaml-box' } },
    )
    await waitFor(() => expect(result.current.kind).toBe('yaml'))
    seen.length = 0
    rerender({ name: 'cedar-box' })
    await new Promise((r) => setTimeout(r, 50)) // the cedar-box requests are still held
    expect(seen).not.toContain('yaml')
    expect(result.current.kind).toBe('loading')
    release()
    await waitFor(() => expect(result.current.kind).toBe('cedar'))
    expect(seen).not.toContain('yaml')
  })
})
