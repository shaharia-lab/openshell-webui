import type { Provider } from '@/gen/datamodel'
import type { ProviderProfile, ProviderProfileCredential } from '@/gen/openshell'

const TOKEN_URL = 'https://sso.example.test/token'

const cred = (
  name: string,
  env: string[],
  opts: { tokenUrl?: string; required?: string[] } = {},
): ProviderProfileCredential => ({
  name,
  env_vars: env,
  refresh: {
    strategy: 'PROVIDER_CREDENTIAL_REFRESH_STRATEGY_OAUTH2_REFRESH_TOKEN',
    token_url: opts.tokenUrl ?? TOKEN_URL,
    scopes: ['openid', 'offline_access'],
    material: (opts.required ?? []).map((m) => ({ name: m, required: true })),
  },
})

/** The platform `corp-sso` profile of the backend's fake gateway. */
export const ssoProfile: ProviderProfile = {
  id: 'corp-sso',
  scope: 'platform',
  credentials: [
    cred('access_token', ['SSO_TOKEN']),
    cred('multi', ['A_TOKEN', 'B_TOKEN']),
    cred('user-token', []),
    cred('shared_a', ['SHARED']),
    cred('SHARED', []),
    cred('confidential', [], { required: ['client_secret'] }),
    cred('other_idp', [], { tokenUrl: 'https://other.example.test/token' }),
  ],
}

export const ssoProvider: Provider = {
  metadata: { name: 'sso', workspace: 'team' },
  type: 'Corp-SSO',
  profile_workspace: '',
  credentials: { SSO_TOKEN: '[redacted]' },
}
