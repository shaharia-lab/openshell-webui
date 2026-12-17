import { ApiError, safeErrorMessage } from '@/api/errors'
import type { RpcRequest } from '@/api/rpc'
import { allowedEndpoints, endpointKey, isRefreshEligible } from '@/features/secrets/summary'
import type * as pb from '@/gen/openshell'
import { rowsToMap, type KeyValue } from '@/lib/validation'

export interface SecretMaterialRow {
  key: string
  /** Name of a workspace secret in the provider's workspace. */
  secret: string
}

export interface RefreshFormValues {
  key: string
  strategy: string
  material: KeyValue[]
  secretMaterial: SecretMaterialRow[]
  expires: string
}

const secretRows = (rows: SecretMaterialRow[]): KeyValue[] =>
  rows.map((r) => ({ key: r.key, value: r.secret }))

/**
 * The `ConfigureProviderRefresh` body. Every material key, inline or
 * secret-backed, is listed in `secret_material_keys` (so older gateways
 * reject secret material rather than ignore it); `material_secrets` is left
 * out when empty, so requests without it stay as before.
 */
export function buildRefreshRequest(
  provider: string,
  v: RefreshFormValues,
): RpcRequest<'ConfigureProviderRefresh'> {
  const material = rowsToMap(v.material)
  const materialSecrets = rowsToMap(secretRows(v.secretMaterial))
  const body: RpcRequest<'ConfigureProviderRefresh'> = {
    provider,
    credential_key: v.key,
    strategy: v.strategy as pb.ProviderCredentialRefreshStrategy,
    material,
    secret_material_keys: [...Object.keys(material), ...Object.keys(materialSecrets)],
  }
  if (Object.keys(materialSecrets).length) body.material_secrets = materialSecrets
  if (v.expires) body.expiration_time = new Date(v.expires).toISOString()
  return body
}

const keysOf = (rows: { key: string }[]) => rows.map((r) => r.key.trim()).filter(Boolean)

/** Keys given both inline and from a secret, plus keys repeated among secret rows. */
export function materialKeyProblems(v: Pick<RefreshFormValues, 'material' | 'secretMaterial'>): {
  both: string[]
  repeated: string[]
} {
  const inline = new Set(keysOf(v.material))
  const seen = new Set<string>()
  const both = new Set<string>()
  const repeated = new Set<string>()
  for (const k of keysOf(v.secretMaterial)) {
    if (inline.has(k)) both.add(k)
    if (seen.has(k)) repeated.add(k)
    seen.add(k)
  }
  return { both: [...both], repeated: [...repeated] }
}

const STRATEGY = 'PROVIDER_CREDENTIAL_REFRESH_STRATEGY_'

/**
 * The token endpoint the gateway checks picked secrets against, when the UI
 * can know it exactly; else null (unknown: the gateway decides). Mirrors
 * upstream `minter::effective_token_endpoint` as called at configure time
 * with the strategy, the inline material and the profile's `token_url`:
 *
 * - OAuth2 (refresh token, client credentials): inline `tenant_id` (trimmed,
 *   non-empty) → the Microsoft identity platform URL for that tenant; else the
 *   profile's `token_url`.
 * - Google service account: the profile's `token_url`, else Google's default.
 * - Anything else (GitHub App templates, AWS STS, external, static): unknown.
 *
 * A `token_url` material key is never consulted. A `tenant_id` from a secret
 * row is unknown to the UI, so the endpoint is too.
 */
export function effectiveTokenEndpoint(
  profile: pb.ProviderProfile | undefined,
  v: Pick<RefreshFormValues, 'key' | 'strategy' | 'material' | 'secretMaterial'>,
): string | null {
  const credential = profile?.credentials?.find((c) => c.name === v.key)
  const url = credential?.refresh?.token_url?.trim() ?? ''
  const profileUrl = url && !url.includes('{') ? url : null
  if (keysOf(v.secretMaterial).includes('tenant_id')) return null
  switch (v.strategy) {
    case `${STRATEGY}OAUTH2_REFRESH_TOKEN`:
    case `${STRATEGY}OAUTH2_CLIENT_CREDENTIALS`: {
      const tenant = v.material.find((r) => r.key.trim() === 'tenant_id')?.value.trim()
      if (tenant) return `https://login.microsoftonline.com/${tenant}/oauth2/v2.0/token`
      return profileUrl
    }
    case `${STRATEGY}GOOGLE_SERVICE_ACCOUNT_JWT`:
      // Unresolved profile or credential: its token_url is not known.
      if (!credential) return null
      return url ? profileUrl : 'https://oauth2.googleapis.com/token'
    default:
      return null
  }
}

export type SecretCompatibility =
  { kind: 'compatible' } | { kind: 'incompatible'; endpoint: string } | { kind: 'unknown' }

/**
 * Whether the gateway would send this secret to `endpoint` (compared after
 * WHATWG normalization; the gateway's own comparison is authoritative).
 */
export function secretCompatibility(
  secret: pb.Secret,
  endpoint: string | null,
): SecretCompatibility {
  const want = endpoint === null ? null : endpointKey(endpoint)
  if (endpoint === null || want === null) return { kind: 'unknown' }
  return allowedEndpoints(secret).some((e) => endpointKey(e) === want)
    ? { kind: 'compatible' }
    : { kind: 'incompatible', endpoint }
}

/**
 * Picked secrets that would be refused now: no longer listed or no longer
 * refresh-eligible, or not allowed for a known token endpoint. `listed` is the
 * last successful list; `'failed'` (the list query is in error, cached data
 * included) refuses every pick, as none can be checked; undefined (not loaded
 * yet) checks nothing. Unknown compatibility passes and the gateway decides.
 */
export function secretMaterialProblems(
  v: RefreshFormValues,
  listed: pb.Secret[] | 'failed' | undefined,
  profile: pb.ProviderProfile | undefined,
): { index: number; message: string }[] {
  if (!listed) return []
  const endpoint = effectiveTokenEndpoint(profile, v)
  const problems: { index: number; message: string }[] = []
  v.secretMaterial.forEach((r, index) => {
    if (!r.secret) return
    if (listed === 'failed') {
      problems.push({
        index,
        message: `The secret list could not be loaded, so ${r.secret} cannot be checked. Remove this row or try again later.`,
      })
      return
    }
    const s = listed.find((x) => x.metadata?.name === r.secret)
    if (!s || !isRefreshEligible(s))
      problems.push({
        index,
        message: `${r.secret} is no longer a refresh secret in this workspace.`,
      })
    else {
      const c = secretCompatibility(s, endpoint)
      if (c.kind === 'incompatible')
        problems.push({ index, message: `${r.secret} is not allowed for ${c.endpoint}.` })
    }
  })
  return problems
}

/**
 * The ConfigureProviderRefresh mapper for the value-safe helper: fixed text
 * about refresh configuration, never the secret-write sentences. Undefined
 * falls back to the generic `SAFE_TEXT` sentences.
 */
export function refreshErrorText(err: unknown): string | undefined {
  if (err instanceof ApiError && err.code === 'InvalidArgument')
    return 'The gateway rejected the refresh configuration. Check the strategy, the material keys and values, the picked secrets and the expiry.'
  return undefined
}

export const refreshErrorMessage = (err: unknown): string => safeErrorMessage(err, refreshErrorText)
