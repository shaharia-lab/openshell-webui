import type { ProviderCredentialRefreshStrategy } from '@/gen/openshell'

/** The refresh strategies the credential refresh sheet offers, in display order. */
export const STRATEGIES: { value: ProviderCredentialRefreshStrategy; label: string }[] = [
  {
    value: 'PROVIDER_CREDENTIAL_REFRESH_STRATEGY_OAUTH2_REFRESH_TOKEN',
    label: 'OAuth2 refresh token',
  },
  {
    value: 'PROVIDER_CREDENTIAL_REFRESH_STRATEGY_OAUTH2_CLIENT_CREDENTIALS',
    label: 'OAuth2 client credentials',
  },
  {
    value: 'PROVIDER_CREDENTIAL_REFRESH_STRATEGY_GOOGLE_SERVICE_ACCOUNT_JWT',
    label: 'Google service account JWT',
  },
  {
    value: 'PROVIDER_CREDENTIAL_REFRESH_STRATEGY_AWS_STS_ASSUME_ROLE',
    label: 'AWS STS assume role',
  },
  {
    value: 'PROVIDER_CREDENTIAL_REFRESH_STRATEGY_GITHUB_APP_INSTALLATION',
    label: 'GitHub App installation',
  },
  { value: 'PROVIDER_CREDENTIAL_REFRESH_STRATEGY_EXTERNAL', label: 'External updater' },
  { value: 'PROVIDER_CREDENTIAL_REFRESH_STRATEGY_STATIC', label: 'Static (no refresh)' },
]
