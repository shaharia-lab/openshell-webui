import { describe, expect, it } from 'vitest'

import {
  cliCommand,
  flowBusy,
  flowRetryable,
  isOidcSignedOut,
  loginMode,
  logoutMode,
} from '../gateway-auth'
import { ApiError } from '@/api/errors'
import type { OAuthFlowUiStatus } from '@/api/oauth'
import type { Gateway } from '@/api/types'

const gw = (auth_mode: string): Gateway => ({
  name: 'corp',
  endpoint: 'https://gw.example.test',
  auth_mode,
  is_remote: true,
  active: false,
  local: false,
})
const ok = {
  readOnly: false,
  registryWritable: true,
  oauthRedirectUri: 'http://127.0.0.1:8787/callback',
}

describe('gateway-auth', () => {
  it('chooses the login mode like the spec', () => {
    expect(loginMode(gw('oidc'), ok)).toBe('browser')
    expect(loginMode(gw('oidc'), { ...ok, registryWritable: false })).toBe('cli')
    expect(loginMode(gw('oidc'), { ...ok, oauthRedirectUri: null })).toBe('cli')
    expect(loginMode(gw('oidc'), { ...ok, readOnly: true })).toBe('read-only')
    expect(loginMode(gw('oidc'), { ...ok, readOnly: true, registryWritable: false })).toBe(
      'read-only',
    )
    expect(loginMode(gw('mtls'), ok)).toBe('none')
    expect(loginMode(gw('plaintext'), ok)).toBe('none')
    expect(loginMode(gw('cloudflare_jwt'), ok)).toBe('cli')
    expect(loginMode(gw('cloudflare_jwt'), { ...ok, readOnly: true })).toBe('cli')
    expect(logoutMode(gw('oidc'), { ...ok, oauthRedirectUri: null })).toBe('browser')
    expect(logoutMode(gw('oidc'), { ...ok, registryWritable: false })).toBe('cli')
    expect(logoutMode(gw('oidc'), { ...ok, readOnly: true })).toBe('read-only')
    expect(logoutMode(gw('cloudflare_jwt'), ok)).toBe('none')
    expect(logoutMode(gw('mtls'), ok)).toBe('none')
  })

  it('classifies flow statuses', () => {
    const all: OAuthFlowUiStatus[] = [
      'idle',
      'starting',
      'pending',
      'completing',
      'succeeded',
      'failed',
      'expired',
      'cancelled',
    ]
    expect(all.filter(flowBusy)).toEqual(['starting', 'pending', 'completing'])
    expect(all.filter(flowRetryable)).toEqual(['failed', 'expired', 'cancelled'])
  })

  it('builds CLI commands', () => {
    expect(cliCommand('login', 'team.gw-1_a')).toBe('openshell gateway login team.gw-1_a')
    expect(cliCommand('logout', 'corp')).toBe('openshell gateway logout corp')
  })

  it('detects signed-out only for OIDC gateways', () => {
    const unauth = new ApiError('no OIDC token', 401, 'Unauthenticated')
    expect(isOidcSignedOut(unauth, gw('oidc'))).toBe(true)
    expect(isOidcSignedOut(unauth, gw('mtls'))).toBe(false)
    expect(isOidcSignedOut(unauth, undefined)).toBe(false)
    expect(isOidcSignedOut(new ApiError('down', 503, 'Unavailable'), gw('oidc'))).toBe(false)
    expect(isOidcSignedOut(new Error('x'), gw('oidc'))).toBe(false)
    expect(isOidcSignedOut(null, gw('oidc'))).toBe(false)
  })
})
