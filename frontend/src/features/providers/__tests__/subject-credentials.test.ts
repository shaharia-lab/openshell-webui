import { describe, expect, it } from 'vitest'

import type { Provider } from '@/gen/datamodel'
import type {
  ProviderCredentialTokenGrantType,
  ProviderProfile,
  ProviderProfileCredential,
} from '@/gen/openshell'

import { brokerOnlySubjectKeys, providerProfile } from '../subject-credentials'

const exchange = (
  subject: string,
  grant: string = 'PROVIDER_CREDENTIAL_TOKEN_GRANT_TYPE_TOKEN_EXCHANGE',
  source = 'provider_credential',
): ProviderProfileCredential => ({
  name: 'access_token',
  token_grant: {
    grant_type: grant as ProviderCredentialTokenGrantType,
    subject_token: { source, credential: subject },
  },
})

const profileWith = (...credentials: ProviderProfileCredential[]): ProviderProfile => ({
  id: 'kc',
  credentials,
})

describe('brokerOnlySubjectKeys', () => {
  it('collects the trimmed subject of a token-exchange grant', () => {
    const keys = brokerOnlySubjectKeys(
      profileWith({ name: 'user-token' }, exchange(' user-token ')),
    )
    expect([...keys]).toEqual(['user-token'])
  })

  it.each([
    ['no profile', undefined],
    [
      'an unspecified grant type',
      profileWith(exchange('user-token', 'PROVIDER_CREDENTIAL_TOKEN_GRANT_TYPE_UNSPECIFIED')),
    ],
    [
      'a client-credentials grant',
      profileWith(
        exchange('user-token', 'PROVIDER_CREDENTIAL_TOKEN_GRANT_TYPE_CLIENT_CREDENTIALS'),
      ),
    ],
    [
      'a missing grant type',
      profileWith({
        name: 'access_token',
        token_grant: { subject_token: { source: 'provider_credential', credential: 'user-token' } },
      }),
    ],
    [
      'a spiffe subject source',
      profileWith(
        exchange('user-token', 'PROVIDER_CREDENTIAL_TOKEN_GRANT_TYPE_TOKEN_EXCHANGE', 'spiffe'),
      ),
    ],
    ['a blank subject credential', profileWith(exchange('  '))],
  ])('is empty for %s', (_, profile) => {
    expect(brokerOnlySubjectKeys(profile).size).toBe(0)
  })
})

describe('providerProfile', () => {
  // `id:scope`; `-` means no scope field.
  const entry = (spec: string): ProviderProfile => {
    const [id, scope] = spec.split(':')
    return scope === '-' ? { id } : { id, scope: scope === "''" ? '' : scope }
  }

  // [#, type, profile_workspace, list (undefined = query failed or loading), index of the expected entry]
  const rows: [number, string, string, string[] | undefined, number | undefined][] = [
    [1, 'kc', '', ['kc:platform'], 0],
    [2, 'kc', '', ['kc:workspace', 'kc:platform'], 1],
    [3, 'kc', '', ['kc:workspace'], undefined],
    [4, 'kc', 'team', ['kc:workspace', 'kc:platform'], 0],
    [5, 'kc', 'team', ['kc:platform'], 0],
    [6, 'kc', '', ["kc:''"], 0],
    [7, 'kc', 'team', ['kc:-'], 0],
    [8, ' KC ', '', ['kc:platform'], 0],
    [9, 'kc_x', '', ['kc_x:platform'], undefined],
    [10, 'kc', 'other', ['kc:workspace', 'kc:platform'], undefined],
    [11, 'nope', '', ['kc:platform'], undefined],
    [12, 'kc', '', undefined, undefined],
    [13, 'kc', 'team', ['kc:static-ish'], undefined],
  ]

  it.each(rows)('row %i: type %j, profile_workspace %j', (_, type, pw, specs, want) => {
    const list = specs?.map(entry)
    const provider: Provider = {
      type,
      profile_workspace: pw,
      metadata: { workspace: 'team' },
    }
    const got = providerProfile(list, provider)
    if (want === undefined) expect(got).toBeUndefined()
    else expect(got).toBe(list![want])
  })
})
