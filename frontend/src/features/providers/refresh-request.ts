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

/** The token endpoint this credential refreshes against, when the UI can know it; else null. */
export function effectiveTokenEndpoint(
  profile: pb.ProviderProfile | undefined,
  credentialKey: string,
  v: Pick<RefreshFormValues, 'material' | 'secretMaterial'>,
): string | null {
  const url = profile?.credentials?.find((c) => c.name === credentialKey)?.refresh?.token_url
  // Empty, or a template the gateway fills in (GitHub App installations).
  if (!url || url.includes('{')) return null
  // Material may override the endpoint.
  if ([...keysOf(v.material), ...keysOf(v.secretMaterial)].includes('token_url')) return null
  return url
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
 * refresh-eligible, or not allowed for a known token endpoint. `listed`
 * undefined (not loaded) checks nothing; unknown compatibility passes and the
 * gateway decides.
 */
export function secretMaterialProblems(
  v: RefreshFormValues,
  listed: pb.Secret[] | undefined,
  profile: pb.ProviderProfile | undefined,
): { index: number; message: string }[] {
  if (!listed) return []
  const endpoint = effectiveTokenEndpoint(profile, v.key, v)
  const problems: { index: number; message: string }[] = []
  v.secretMaterial.forEach((r, index) => {
    if (!r.secret) return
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
