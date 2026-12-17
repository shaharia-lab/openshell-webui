import { describe, expect, it } from 'vitest'

import {
  allowedEndpoints,
  descriptionSchema,
  endpointKey,
  isRefreshEligible,
  isTokenEndpoint,
  secretLabelChips,
  secretNameSchema,
  utf8Bytes,
} from '../summary'
import type * as pb from '@/gen/openshell'

describe('secret summary helpers', () => {
  it('token endpoints follow the gateway rules', () => {
    for (const ok of [
      'https://auth.example.test/token',
      'http://localhost/t',
      'http://127.0.0.1:8080/t',
      'http://[::1]:9000/t',
    ])
      expect(isTokenEndpoint(ok), ok).toBe(true)
    for (const bad of [
      'http://auth.example.test/t',
      'http://127.0.0.2/t',
      'http://localhost.example.test/t',
      'https://user:pw@auth.example.test/t',
      'https://auth.example.test/t?x=1',
      'https://auth.example.test/t?',
      'https://auth.example.test/t#f',
      'https://',
      'auth.example.test/t',
      'ftp://auth.example.test/t',
      'https://example.com/a^b', // literal caret in the path (upstream rule)
    ])
      expect(isTokenEndpoint(bad), bad).toBe(false)
    expect(isTokenEndpoint('https://example.com/a%5Eb')).toBe(true) // encoded caret is fine
    expect(isTokenEndpoint('https:///t')).toBe(true) // WHATWG: host "t", as in the url crate
    expect(isTokenEndpoint('https://a.test/' + 'é'.repeat(1020))).toBe(false) // < 2048 chars, > 2048 bytes
  })

  it('normalizes endpoints for comparison', () => {
    expect(endpointKey('https://AUTH.example.test:443/token')).toBe(
      'https://auth.example.test/token',
    )
    expect(endpointKey(' https://a.test/t ')).toBe('https://a.test/t')
    expect(endpointKey('not a url')).toBeNull()
  })

  it('description limit counts UTF-8 bytes', () => {
    expect(utf8Bytes('é')).toBe(2)
    expect(descriptionSchema.safeParse('é'.repeat(512)).success).toBe(true) // 1024 bytes
    expect(descriptionSchema.safeParse('é'.repeat(513)).success).toBe(false) // 1026 bytes, 513 chars
  })

  it('eligibility needs refresh endpoints', () => {
    const s = (endpoints?: string[]): pb.Secret =>
      ({
        metadata: { name: 'db', labels: { team: 'a' } },
        refresh_use: endpoints ? { allowed_endpoints: endpoints } : undefined,
      }) as pb.Secret
    expect(isRefreshEligible(s(['https://a.test/t']))).toBe(true)
    expect(isRefreshEligible(s([]))).toBe(false)
    expect(isRefreshEligible(s())).toBe(false)
    expect(allowedEndpoints(s())).toEqual([])
    expect(secretLabelChips(s())).toEqual(['team=a'])
  })

  it('secret names are DNS labels', () => {
    for (const ok of ['db', 'oauth-client', 'a1', 'x'.repeat(63)])
      expect(secretNameSchema.safeParse(ok).success, ok).toBe(true)
    for (const bad of ['', 'DB', 'a_b', '-a', 'a-', 'a.b', 'x'.repeat(64)])
      expect(secretNameSchema.safeParse(bad).success, bad).toBe(false)
  })
})
