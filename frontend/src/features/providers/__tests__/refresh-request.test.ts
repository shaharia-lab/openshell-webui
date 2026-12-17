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
  // Mirrors upstream minter::effective_token_endpoint as used at configure time
  // (strategy, inline material, the profile's token_url); null when not exact.
  const S = 'PROVIDER_CREDENTIAL_REFRESH_STRATEGY_'
  const URL_ = 'https://auth.example.test/token'
  const MS = 'https://login.microsoftonline.com/contoso/oauth2/v2.0/token'
  const at = (p: pb.ProviderProfile | undefined, over: Partial<RefreshFormValues> = {}) =>
    effectiveTokenEndpoint(p, values(over))

  it('OAuth2: the profile URL, or the Microsoft URL for inline tenant_id', () => {
    for (const strategy of [`${S}OAUTH2_CLIENT_CREDENTIALS`, `${S}OAUTH2_REFRESH_TOKEN`]) {
      expect(at(profile(URL_), { strategy })).toBe(URL_)
      const tenant = { strategy, material: [{ key: 'tenant_id', value: ' contoso ' }] }
      expect(at(profile(URL_), tenant)).toBe(MS)
      expect(at(profile(''), tenant)).toBe(MS)
      expect(at(undefined, tenant)).toBe(MS)
      // A blank tenant_id is ignored, as upstream trims it.
      expect(at(profile(URL_), { strategy, material: [{ key: 'tenant_id', value: ' ' }] })).toBe(
        URL_,
      )
      expect(at(profile(''), { strategy })).toBeNull()
      expect(at(profile(), { strategy })).toBeNull()
      expect(at(undefined, { strategy })).toBeNull()
    }
  })

  it('a token_url material key is never consulted', () => {
    expect(at(profile(URL_), { material: [{ key: 'token_url', value: 'https://x.test/t' }] })).toBe(
      URL_,
    )
    expect(at(profile(URL_), { secretMaterial: [{ key: 'token_url', secret: 's' }] })).toBe(URL_)
  })

  it('tenant_id from a secret is not known: unknown', () => {
    expect(at(profile(URL_), { secretMaterial: [{ key: 'tenant_id', secret: 's' }] })).toBeNull()
  })

  it('Google service account: the profile URL or the Google default', () => {
    const strategy = `${S}GOOGLE_SERVICE_ACCOUNT_JWT`
    expect(at(profile(URL_), { strategy })).toBe(URL_)
    expect(at(profile(''), { strategy })).toBe('https://oauth2.googleapis.com/token')
    expect(at(undefined, { strategy })).toBeNull()
  })

  it('other strategies, templates and unknown credentials are unknown', () => {
    for (const strategy of [
      `${S}GITHUB_APP_INSTALLATION`,
      `${S}AWS_STS_ASSUME_ROLE`,
      `${S}EXTERNAL`,
      `${S}STATIC`,
    ])
      expect(at(profile(URL_), { strategy })).toBeNull()
    expect(
      at(profile('https://api.github.test/app/installations/{installation_id}/access_tokens')),
    ).toBeNull()
    expect(at(profile(URL_), { key: 'OTHER' })).toBeNull()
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
