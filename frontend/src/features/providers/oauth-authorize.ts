/**
 * Provider OAuth authorization ("Authorize in browser"): the eligibility
 * checks of the backend's `provider_oauth.rs`, mirrored so the sheet offers
 * only credentials the backend would accept and can show its reasons. The
 * backend re-checks everything when a sign-in starts.
 */
import type { Provider } from '@/gen/datamodel'
import type { ProviderProfile, ProviderProfileCredential } from '@/gen/openshell'
import { isTokenEndpoint } from '@/features/secrets/summary'

const PROFILE_ID = /^[a-z0-9]+(-[a-z0-9]+)*$/

/**
 * The provider's profile, by the rule shared with the backend
 * (`resolve_profile`). `list` holds every profile visible in the provider's
 * own workspace; `undefined` means it is unavailable.
 */
export function resolveProfile(
  list: ProviderProfile[] | undefined,
  provider: Provider,
): ProviderProfile | undefined {
  if (!list) return undefined
  const id = (provider.type ?? '').trim().toLowerCase()
  if (!PROFILE_ID.test(id)) return undefined
  const own = provider.metadata?.workspace || 'default'
  const pw = provider.profile_workspace ?? ''
  const order = pw === '' ? ['platform', ''] : pw === own ? ['workspace', 'platform', ''] : null
  if (!order) return undefined
  const candidates = list.filter((p) => (p.id ?? '').trim().toLowerCase() === id)
  for (const scope of order) {
    const hit = candidates.find((p) => (p.scope ?? '') === scope)
    if (hit) return hit
  }
  return undefined
}

export type AuthorizeTarget =
  { ok: true; key: string; scopes: string[] } | { ok: false; reason: string }

const OAUTH2_REFRESH = 'PROVIDER_CREDENTIAL_REFRESH_STRATEGY_OAUTH2_REFRESH_TOKEN'

/** The backend's `refresh_target` (the CLI's `oauth_refresh_target`), with the same texts. */
export function oauthRefreshTarget(profile: ProviderProfile, key: string): AuthorizeTarget {
  const creds = profile.credentials ?? []
  const resolve = (k: string): { cred: ProviderProfileCredential } | { reason: string } => {
    const matches = creds.filter((c) => c.name === k || (c.env_vars ?? []).includes(k))
    if (matches.length === 0)
      return { reason: `credential '${k}' is missing from profile '${profile.id ?? ''}'` }
    if (matches.length > 1)
      return {
        reason: `ambiguous credential '${k}' matches both '${matches[0].name ?? ''}' and '${matches[1].name ?? ''}' in profile '${profile.id ?? ''}'`,
      }
    return { cred: matches[0] }
  }
  const found = resolve(key)
  if ('reason' in found) return { ok: false, reason: found.reason }
  const { cred } = found
  const refresh = cred.refresh
  if (!refresh || refresh.strategy !== OAUTH2_REFRESH)
    return { ok: false, reason: `credential '${key}' must declare oauth2_refresh_token refresh` }
  const extra = (refresh.material ?? []).find(
    (m) => m.required && m.name !== 'refresh_token' && m.name !== 'client_id',
  )
  if (extra)
    return {
      ok: false,
      reason: `browser authorization for a public client cannot supply required material '${extra.name ?? ''}'`,
    }
  const env = cred.env_vars ?? []
  let target = key
  if (cred.name === key && !env.includes(key)) {
    if (env.length === 1) {
      const again = resolve(env[0])
      if ('reason' in again) return { ok: false, reason: again.reason }
      target = env[0]
    } else if (env.length > 1) {
      return { ok: false, reason: `select a credential environment key: ${env.join(', ')}` }
    }
  }
  return { ok: true, key: target, scopes: refresh.scopes ?? [] }
}

/**
 * The keys the dialog offers: each env alias (or the name, without aliases)
 * of an OAuth2 refresh-token credential that resolves. Profile order, no
 * duplicates. The token endpoint is checked by the backend after discovery.
 */
export function authorizeCandidates(profile: ProviderProfile): string[] {
  const out: string[] = []
  for (const c of profile.credentials ?? []) {
    if (c.refresh?.strategy !== OAUTH2_REFRESH) continue
    const keys = (c.env_vars ?? []).length ? (c.env_vars ?? []) : [c.name ?? '']
    for (const k of keys) {
      const t = oauthRefreshTarget(profile, k)
      if (t.ok && !out.includes(t.key)) out.push(t.key)
    }
  }
  return out
}

/** Why an issuer URL is not acceptable, or undefined. */
export function issuerProblem(raw: string): string | undefined {
  return isTokenEndpoint(raw.trim())
    ? undefined
    : 'Enter an https URL (http only for localhost) without user, query or fragment.'
}
