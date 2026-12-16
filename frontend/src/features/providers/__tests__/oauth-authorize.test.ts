import { describe, expect, it } from 'vitest'

import {
  authorizeCandidates,
  issuerProblem,
  oauthRefreshTarget,
  resolveProfile,
} from '../oauth-authorize'
import { ssoProfile as profile } from './oauth-authorize-fixtures'
import type { Provider } from '@/gen/datamodel'
import type { ProviderProfile } from '@/gen/openshell'

type Entry = [id: string, scope: string | null]

// Shared with the backend's `profile_resolution_table` (provider workspace `team`; null = no scope field).
const TABLE: [number, string, string, Entry[] | undefined, Entry | undefined][] = [
  [1, 'kc', '', [['kc', 'platform']], ['kc', 'platform']],
  [
    2,
    'kc',
    '',
    [
      ['kc', 'workspace'],
      ['kc', 'platform'],
    ],
    ['kc', 'platform'],
  ],
  [3, 'kc', '', [['kc', 'workspace']], undefined],
  [
    4,
    'kc',
    'team',
    [
      ['kc', 'workspace'],
      ['kc', 'platform'],
    ],
    ['kc', 'workspace'],
  ],
  [5, 'kc', 'team', [['kc', 'platform']], ['kc', 'platform']],
  [6, 'kc', '', [['kc', '']], ['kc', '']],
  [7, 'kc', 'team', [['kc', null]], ['kc', null]],
  [8, ' KC ', '', [['kc', 'platform']], ['kc', 'platform']],
  [9, 'kc_x', '', [['kc', 'platform']], undefined],
  [
    10,
    'kc',
    'other',
    [
      ['kc', 'workspace'],
      ['kc', 'platform'],
    ],
    undefined,
  ],
  [11, 'nope', '', [['kc', 'platform']], undefined],
  [12, 'kc', '', undefined, undefined],
  [13, 'kc', 'team', [['kc', 'static-ish']], undefined],
]

describe('oauth authorize eligibility', () => {
  it.each(TABLE)('resolves profiles by the shared table (row %i)', (_row, type, pw, list, want) => {
    const profiles: ProviderProfile[] | undefined = list?.map(([id, scope]) =>
      scope === null ? { id } : { id, scope },
    )
    const provider: Provider = {
      metadata: { name: 'p', workspace: 'team' },
      type,
      profile_workspace: pw,
    }
    const got = resolveProfile(profiles, provider)
    expect(got ? [got.id, got.scope ?? null] : undefined).toEqual(want)
  })

  it('uses default as the workspace of a provider without one', () => {
    const provider: Provider = { metadata: { name: 'p' }, type: 'kc', profile_workspace: 'default' }
    expect(resolveProfile([{ id: 'kc', scope: 'workspace' }], provider)?.scope).toBe('workspace')
  })

  it('resolves a name to its single env alias', () =>
    expect(oauthRefreshTarget(profile, 'access_token')).toEqual({
      ok: true,
      key: 'SSO_TOKEN',
      scopes: ['openid', 'offline_access'],
    }))
  it('sends a broker-only credential by name', () =>
    expect(oauthRefreshTarget(profile, 'user-token')).toMatchObject({
      ok: true,
      key: 'user-token',
    }))
  it('asks to pick one of several aliases', () =>
    expect(oauthRefreshTarget(profile, 'multi')).toEqual({
      ok: false,
      reason: 'select a credential environment key: A_TOKEN, B_TOKEN',
    }))
  it('refuses an ambiguous key', () =>
    expect(oauthRefreshTarget(profile, 'SHARED')).toMatchObject({
      ok: false,
      reason: expect.stringContaining("ambiguous credential 'SHARED'"),
    }))
  it('refuses an alias that names another credential', () =>
    expect(
      oauthRefreshTarget(
        {
          id: 'corp-sso',
          credentials: [{ ...profile.credentials![0], name: 'x', env_vars: ['Y'] }, { name: 'Y' }],
        },
        'x',
      ),
    ).toEqual({
      ok: false,
      reason: "ambiguous credential 'Y' matches both 'x' and 'Y' in profile 'corp-sso'",
    }))
  it('refuses missing and non-OAuth credentials', () => {
    expect(oauthRefreshTarget(profile, 'nope')).toEqual({
      ok: false,
      reason: "credential 'nope' is missing from profile 'corp-sso'",
    })
    expect(oauthRefreshTarget({ id: 'corp-sso', credentials: [{ name: 's' }] }, 's')).toEqual({
      ok: false,
      reason: "credential 's' must declare oauth2_refresh_token refresh",
    })
  })
  it('refuses confidential-client material', () =>
    expect(oauthRefreshTarget(profile, 'confidential')).toMatchObject({
      ok: false,
      reason:
        "browser authorization for a public client cannot supply required material 'client_secret'",
    }))
  it('lists candidates in profile order', () =>
    expect(authorizeCandidates(profile)).toEqual([
      'SSO_TOKEN',
      'A_TOKEN',
      'B_TOKEN',
      'user-token',
      'other_idp',
    ]))
  it('checks the issuer like the gateway', () => {
    expect(issuerProblem('https://sso.example.test/realms/x')).toBeUndefined()
    expect(issuerProblem('http://localhost:8080')).toBeUndefined()
    for (const bad of [
      'http://sso.example.test',
      'https://sso.example.test/?a=1',
      'sso.example.test',
    ])
      expect(issuerProblem(bad)).toBeDefined()
  })
})
