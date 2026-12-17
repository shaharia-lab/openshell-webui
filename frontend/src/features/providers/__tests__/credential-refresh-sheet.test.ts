import { describe, expect, it } from 'vitest'

import { STRATEGIES } from '../refresh-strategies'
import { ProviderCredentialRefreshStrategy } from '@/gen/openshell'

describe('refresh strategies', () => {
  it('offers every refresh strategy the protos define', () => {
    const defined = Object.values(ProviderCredentialRefreshStrategy).filter(
      (s) => !s.endsWith('_UNSPECIFIED'),
    )
    expect(STRATEGIES.map((s) => s.value).sort()).toEqual([...defined].sort())
    expect(
      STRATEGIES.find(
        (s) => s.value === 'PROVIDER_CREDENTIAL_REFRESH_STRATEGY_GITHUB_APP_INSTALLATION',
      )?.label,
    ).toBe('GitHub App installation')
  })
})
