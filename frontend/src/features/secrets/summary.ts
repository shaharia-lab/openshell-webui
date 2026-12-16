import { z } from 'zod'

import type * as pb from '@/gen/openshell'

/** Gateway limits at OpenShell a1efbb38, mirrored for early feedback; the gateway is authoritative. */
export const MAX_VALUE_BYTES = 8192,
  MAX_DESCRIPTION_BYTES = 1024,
  MAX_ENDPOINTS = 16,
  MAX_ENDPOINT_BYTES = 2048

export const utf8Bytes = (s: string): number => new TextEncoder().encode(s).length

export const allowedEndpoints = (s: pb.Secret): string[] => s.refresh_use?.allowed_endpoints ?? []

/** Provider refresh may use the secret: it has allowed refresh endpoints. */
export const isRefreshEligible = (s: pb.Secret): boolean => allowedEndpoints(s).length > 0

export const secretLabelChips = (s: pb.Secret): string[] =>
  Object.entries(s.metadata?.labels ?? {}).map(([k, v]) => `${k}=${v}`)

const LOOPBACK = new Set(['localhost', '127.0.0.1', '[::1]'])

const parse = (raw: string): URL | null => {
  try {
    return new URL(raw.trim())
  } catch {
    return null
  }
}

/** Preliminary check that mirrors token_endpoint.rs; the gateway is authoritative. */
export function isTokenEndpoint(raw: string): boolean {
  if (utf8Bytes(raw) > MAX_ENDPOINT_BYTES) return false
  const url = parse(raw)
  if (!url || !url.hostname) return false
  if (!(url.protocol === 'https:' || (url.protocol === 'http:' && LOOPBACK.has(url.hostname))))
    return false
  if (url.username || url.password) return false
  // The raw string, so an empty "?" (which URL.search hides) is caught too.
  if (raw.includes('?') || raw.includes('#')) return false
  // Upstream's literal-caret rule: a "^" that changes the path is refused;
  // "%5E" is accepted.
  if (raw.includes('^')) {
    const swapped = parse(raw.replaceAll('^', '_'))
    if (!swapped || swapped.pathname !== url.pathname) return false
  }
  return true
}

/** WHATWG-normalized form for comparing endpoints, or null. */
export function endpointKey(raw: string): string | null {
  return parse(raw)?.href ?? null
}

/** DNS-1123 label, as the gateway requires for secret names. */
export const secretNameSchema = z
  .string()
  .min(1, 'Enter a name.')
  .regex(
    /^[a-z0-9]([-a-z0-9]{0,61}[a-z0-9])?$/,
    'Use lowercase letters, digits and "-" (a DNS label, max 63).',
  )

export const descriptionSchema = z
  .string()
  .refine(
    (s) => utf8Bytes(s) <= MAX_DESCRIPTION_BYTES,
    `The description must be at most ${MAX_DESCRIPTION_BYTES} bytes.`,
  )
