import { ApiError } from '@/api/errors'
import type { OAuthFlowUiStatus } from '@/api/oauth'
import type { Gateway } from '@/api/types'

/**
 * How the WebUI offers a gateway sign-in or sign-out:
 * - `browser`: the WebUI runs the flow and writes the CLI registry;
 * - `cli`: the user runs the OpenShell CLI command shown;
 * - `read-only`: the WebUI runs in read-only mode;
 * - `none`: the gateway has no sign-in.
 */
export type LoginMode = 'none' | 'read-only' | 'cli' | 'browser'

export interface AuthContext {
  readOnly: boolean
  registryWritable: boolean
  oauthRedirectUri: string | null
}

export function loginMode(g: Gateway, s: AuthContext): LoginMode {
  if (g.auth_mode === 'cloudflare_jwt') return 'cli'
  if (g.auth_mode !== 'oidc') return 'none'
  if (s.readOnly) return 'read-only'
  if (!s.registryWritable || s.oauthRedirectUri == null) return 'cli'
  return 'browser'
}

/** Like `loginMode`, but logout needs no redirect URI and Cloudflare has none. */
export function logoutMode(g: Gateway, s: AuthContext): LoginMode {
  if (g.auth_mode !== 'oidc') return 'none'
  if (s.readOnly) return 'read-only'
  if (!s.registryWritable) return 'cli'
  return 'browser'
}

export function cliCommand(action: 'login' | 'logout', name: string): string {
  return `openshell gateway ${action} ${name}`
}

/** True when a call to an OIDC gateway failed because there is no usable token. */
export function isOidcSignedOut(err: unknown, g?: Gateway): boolean {
  return g?.auth_mode === 'oidc' && err instanceof ApiError && err.code === 'Unauthenticated'
}

/** A sign-in is running: the button stays disabled. */
export function flowBusy(status: OAuthFlowUiStatus): boolean {
  return status === 'starting' || status === 'pending' || status === 'completing'
}

/** A sign-in ended without success: the button offers "Try again". */
export function flowRetryable(status: OAuthFlowUiStatus): boolean {
  return status === 'failed' || status === 'expired' || status === 'cancelled'
}
