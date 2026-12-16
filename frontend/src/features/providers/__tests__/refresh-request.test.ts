import { describe, expect, it } from 'vitest'

import {
  buildRefreshRequest,
  effectiveTokenEndpoint,
  materialKeyProblems,
  secretCompatibility,
  type RefreshFormValues,
} from '../refresh-request'
import type * as pb from '@/gen/openshell'

const values = (over: Partial<RefreshFormValues> = {}): RefreshFormValues => ({
  key: 'TOKEN',
  strategy: 'PROVIDER_CREDENTIAL_REFRESH_STRATEGY_OAUTH2_CLIENT_CREDENTIALS',
  material: [],
  secretMaterial: [],
  expires: '',
  ...over,
})

const profile = (tokenUrl?: string): pb.ProviderProfile => ({
  id: 'github',
  credentials: [
    { name: 'TOKEN', refresh: tokenUrl === undefined ? undefined : { token_url: tokenUrl } },
  ],
})

describe('buildRefreshRequest', () => {
  it('lists secret-backed keys in secret_material_keys', () => {
    const body = buildRefreshRequest(
      'gh',
      values({
        material: [{ key: 'client_id', value: 'abc' }],
        secretMaterial: [{ key: 'client_secret', secret: 'oauth-client' }],
      }),
    )
    expect(body).toEqual({
      provider: 'gh',
      credential_key: 'TOKEN',
      strategy: 'PROVIDER_CREDENTIAL_REFRESH_STRATEGY_OAUTH2_CLIENT_CREDENTIALS',
      material: { client_id: 'abc' },
      material_secrets: { client_secret: 'oauth-client' },
      secret_material_keys: ['client_id', 'client_secret'],
    })
  })

  it('omits material_secrets when none is picked', () => {
    const body = buildRefreshRequest('gh', values({ material: [{ key: 'k', value: 'v' }] }))
    expect(body).not.toHaveProperty('material_secrets')
    expect(body.secret_material_keys).toEqual(['k'])
  })

  it('sends the expiration time and inline values verbatim', () => {
    const body = buildRefreshRequest(
      'gh',
      values({ material: [{ key: 'k', value: ' v \n' }], expires: '2026-01-02T03:04' }),
    )
    expect(body.material).toEqual({ k: ' v \n' })
    expect(body.expiration_time).toBe(new Date('2026-01-02T03:04').toISOString())
  })

  it('builds maps safely', () => {
    const body = buildRefreshRequest(
      'gh',
      values({
        material: [{ key: '__proto__', value: 'x' }],
        secretMaterial: [{ key: 'constructor', secret: 's' }],
      }),
    )
    expect(Object.hasOwn(body.material!, '__proto__')).toBe(true)
    expect(Object.hasOwn(body.material_secrets!, 'constructor')).toBe(true)
    expect(({} as Record<string, unknown>).x).toBeUndefined()
  })
})

describe('materialKeyProblems', () => {
  it('reports both-source and repeated keys', () => {
    expect(
      materialKeyProblems({
        material: [{ key: 'client_secret', value: 'x' }],
        secretMaterial: [{ key: 'client_secret', secret: 's' }],
      }).both,
    ).toEqual(['client_secret'])
    expect(
      materialKeyProblems({
        material: [],
        secretMaterial: [
          { key: 'k', secret: 'a' },
          { key: 'k', secret: 'b' },
        ],
      }).repeated,
    ).toEqual(['k'])
    expect(
      materialKeyProblems({
        material: [{ key: 'a', value: '1' }],
        secretMaterial: [{ key: 'b', secret: 's' }],
      }),
    ).toEqual({ both: [], repeated: [] })
  })
})

describe('token endpoint and compatibility', () => {
  it('knows the token endpoint only from a concrete profile URL without overrides', () => {
    const v = values()
    expect(effectiveTokenEndpoint(profile('https://auth.example.test/token'), 'TOKEN', v)).toBe(
      'https://auth.example.test/token',
    )
    expect(effectiveTokenEndpoint(profile(''), 'TOKEN', v)).toBeNull()
    expect(effectiveTokenEndpoint(profile(), 'TOKEN', v)).toBeNull()
    expect(
      effectiveTokenEndpoint(
        profile('https://api.github.test/app/installations/{installation_id}/access_tokens'),
        'TOKEN',
        v,
      ),
    ).toBeNull()
    expect(
      effectiveTokenEndpoint(
        profile('https://auth.example.test/token'),
        'TOKEN',
        values({ material: [{ key: 'token_url', value: 'https://x.test/t' }] }),
      ),
    ).toBeNull()
    expect(
      effectiveTokenEndpoint(
        profile('https://auth.example.test/token'),
        'TOKEN',
        values({ secretMaterial: [{ key: 'token_url', secret: 's' }] }),
      ),
    ).toBeNull()
    expect(
      effectiveTokenEndpoint(profile('https://auth.example.test/token'), 'OTHER', v),
    ).toBeNull()
    expect(effectiveTokenEndpoint(undefined, 'TOKEN', v)).toBeNull()
  })

  it('classifies secret compatibility', () => {
    const s = { refresh_use: { allowed_endpoints: ['https://AUTH.example.test:443/token'] } }
    expect(secretCompatibility(s, 'https://auth.example.test/token')).toEqual({
      kind: 'compatible',
    })
    expect(secretCompatibility(s, 'https://other.example.test/token')).toEqual({
      kind: 'incompatible',
      endpoint: 'https://other.example.test/token',
    })
    expect(secretCompatibility(s, null)).toEqual({ kind: 'unknown' })
  })
})
