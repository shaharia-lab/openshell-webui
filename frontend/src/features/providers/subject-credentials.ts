import type { Provider } from '@/gen/datamodel'
import type { ProviderProfile } from '@/gen/openshell'

/**
 * Credential keys the profile declares as broker-only token-exchange subjects,
 * mirroring the gateway's `broker_only_provider_credential_keys`: a
 * TOKEN_EXCHANGE grant (UNSPECIFIED does not count) whose subject token comes
 * from a provider credential names that credential. The gateway accepts these
 * keys although they are not environment variable names.
 */
export function brokerOnlySubjectKeys(profile: ProviderProfile | undefined): ReadonlySet<string> {
  const keys = new Set<string>()
  for (const c of profile?.credentials ?? []) {
    const grant = c.token_grant
    if (grant?.grant_type !== 'PROVIDER_CREDENTIAL_TOKEN_GRANT_TYPE_TOKEN_EXCHANGE') continue
    if (grant.subject_token?.source?.trim() !== 'provider_credential') continue
    const key = grant.subject_token.credential?.trim()
    if (key) keys.add(key)
  }
  return keys
}

const PROFILE_ID_RE = /^[a-z0-9]+(-[a-z0-9]+)*$/
const SCOPES = ['workspace', 'platform', ''] as const

/**
 * The profile the gateway resolves for `provider`, from `profiles` listed in
 * the provider's own workspace (`get_provider_type_profile_for_scope`). An
 * empty `profile_workspace` uses the platform (or static) profile, never a
 * workspace override; the provider's own workspace prefers its override.
 * Anything else resolves to nothing.
 */
export function providerProfile(
  profiles: ProviderProfile[] | undefined,
  provider: Provider,
): ProviderProfile | undefined {
  if (!profiles) return undefined
  const id = (provider.type ?? '').trim().toLowerCase()
  if (!PROFILE_ID_RE.test(id)) return undefined
  const own = provider.metadata?.workspace || 'default'
  const pw = provider.profile_workspace ?? ''
  let order: readonly string[]
  if (pw === '') order = ['platform', '']
  else if (pw === own) order = SCOPES
  else return undefined
  const candidates = profiles.filter((p) => p.id?.trim().toLowerCase() === id)
  for (const scope of order) {
    const hit = candidates.find((p) => (p.scope ?? '') === scope)
    if (hit) return hit
  }
  return undefined
}
