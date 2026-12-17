import type { QueryClient } from '@tanstack/react-query'
import { http, HttpResponse } from 'msw'
import { beforeEach, describe, expect, it } from 'vitest'

import { createSecret, replaceSecretValue, type CreateSecretInput } from '../submit'
import { getSession } from '@/api/client'
import { createQueryClient } from '@/app/query-client'
import { server } from '@/test/server'

const VALUE = 'not-a-real-secret-9c1e'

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

function capture(method: string) {
  const seen: { body?: unknown; ws?: string | null } = {}
  server.use(
    http.post(`/api/gw/:gw/call/${method}`, async ({ request }) => {
      seen.body = await request.json()
      seen.ws = new URL(request.url).searchParams.get('workspace')
      return HttpResponse.json({ secret: { metadata: { name: 'db' } } })
    }),
  )
  return seen
}

const input = (over: Partial<CreateSecretInput> = {}): CreateSecretInput => ({
  name: 'db',
  description: '',
  labels: {},
  refresh: 'reveal-only',
  value: VALUE,
  ...over,
})

let qc: QueryClient
beforeEach(async () => {
  qc = createQueryClient()
  await getSession(true)
})

describe('secret submission', () => {
  it('creates a secret through the value-safe helper without keeping the value', async () => {
    const seen = capture('CreateSecret')
    qc.setQueryData(['gw', 'gw', 'get', 'secrets', { workspace: 'team' }], { secrets: [] })
    await createSecret(qc, 'gw', 'team', input({ description: 'd', labels: { k: 'v' } }))
    expect(seen.ws).toBe('team')
    expect(seen.body).toEqual({ name: 'db', value: VALUE, description: 'd', labels: { k: 'v' } })
    expect(cacheText(qc)).not.toContain(VALUE)
    expect(qc.getMutationCache().getAll()).toHaveLength(0)
  })

  it('creates with endpoints', async () => {
    const seen = capture('CreateSecret')
    await createSecret(
      qc,
      'gw',
      'team',
      input({ refresh: { allowedEndpoints: ['https://auth.example.test/token'] } }),
    )
    expect(seen.body).toEqual({
      name: 'db',
      value: VALUE,
      refresh_use: { allowed_endpoints: ['https://auth.example.test/token'] },
    })
  })

  it('leaves refresh_use out for reveal-only', async () => {
    const seen = capture('CreateSecret')
    await createSecret(qc, 'gw', 'team', input())
    expect(seen.body).toEqual({ name: 'db', value: VALUE })
  })

  it('sends the value verbatim', async () => {
    for (const value of ['  tok en \t', 'line1\nline2\n', '﻿a']) {
      const seen = capture('CreateSecret')
      await createSecret(qc, 'gw', 'team', input({ value }))
      expect((seen.body as { value: string }).value).toBe(value)
    }
  })

  it('replaces only the value, with the expected version', async () => {
    const seen = capture('UpdateSecret')
    await replaceSecretValue(qc, 'gw', 'team', {
      name: 'db',
      value: VALUE,
      expectedResourceVersion: '4',
    })
    expect(seen.body).toEqual({ name: 'db', value: VALUE, expected_resource_version: '4' })
    expect(cacheText(qc)).not.toContain(VALUE)
  })

  it('propagates gateway errors', async () => {
    server.use(
      http.post('/api/gw/:gw/call/CreateSecret', () =>
        HttpResponse.json({ error: 'already exists', code: 'AlreadyExists' }, { status: 409 }),
      ),
    )
    await expect(createSecret(qc, 'gw', 'team', input())).rejects.toMatchObject({
      code: 'AlreadyExists',
    })
  })
})
