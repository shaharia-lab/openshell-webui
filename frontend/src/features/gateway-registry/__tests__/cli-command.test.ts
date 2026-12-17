import { describe, expect, test } from 'vitest'

import {
  addCommand,
  isLoopbackEndpoint,
  normalizeEndpoint,
  removeCommand,
  schemeMismatch,
  selectCommand,
  shellQuote,
} from '../cli-command'

describe('CLI commands', () => {
  test('plaintext command', () =>
    expect(
      addCommand({ mode: 'plaintext', endpoint: 'http://127.0.0.1:8080', set_default: true }),
    ).toBe('openshell gateway add http://127.0.0.1:8080'))

  test('set_default does not change the command: the CLI has no flag for it', () =>
    expect(
      addCommand({ mode: 'plaintext', endpoint: 'http://127.0.0.1:8080', set_default: false }),
    ).toBe('openshell gateway add http://127.0.0.1:8080'))

  test('mtls command uses --local and quotes the name', () =>
    expect(
      addCommand({
        mode: 'mtls',
        endpoint: 'https://127.0.0.1:17670',
        name: "it's",
        set_default: true,
      }),
    ).toBe("openshell gateway add --local https://127.0.0.1:17670 --name 'it'\\''s'"))

  test('oidc command', () =>
    expect(
      addCommand({
        mode: 'oidc',
        endpoint: 'gw.example.test',
        issuer: 'https://idp.example.test/r',
        audience: 'api',
        scopes: 'a b',
        set_default: true,
      }),
    ).toBe(
      "openshell gateway add https://gw.example.test --oidc-issuer https://idp.example.test/r --oidc-audience api --oidc-scopes 'a b'",
    ))

  test('oidc on loopback adds --local and a non-default client id', () => {
    const cmd = addCommand({
      mode: 'oidc',
      endpoint: 'https://[::1]:8443',
      issuer: 'https://idp.example.test',
      client_id: 'webui',
      name: 'dev',
      set_default: true,
    })
    expect(cmd).toContain(' --local ')
    expect(cmd).toContain('--oidc-client-id webui')
    expect(cmd.endsWith(' --name dev')).toBe(true)
    // The default client id is not repeated.
    expect(
      addCommand({
        mode: 'oidc',
        endpoint: 'gw.test',
        issuer: 'https://i.test',
        client_id: 'openshell-cli',
        set_default: true,
      }),
    ).not.toContain('--oidc-client-id')
  })

  test('shellQuote neutralizes shell syntax', () => {
    expect(shellQuote('$(rm -rf ~)')).toBe("'$(rm -rf ~)'")
    expect(shellQuote('`id`;x')).toBe("'`id`;x'")
    expect(shellQuote('')).toBe("''")
    expect(shellQuote('https://h:1')).toBe('https://h:1')
  })

  test('remove and select commands', () => {
    expect(removeCommand('test-gw')).toBe('openshell gateway remove test-gw')
    expect(selectCommand('a b')).toBe("openshell gateway select 'a b'")
  })

  test('a mode that does not fit the scheme has no command', () => {
    // The CLI would register an https endpoint without flags as a Cloudflare edge gateway,
    // and `--local http://…` as plaintext.
    expect(
      schemeMismatch({ mode: 'plaintext', endpoint: 'https://gw.test', set_default: true }),
    ).toBe('plaintext gateways need an http:// endpoint')
    expect(
      schemeMismatch({ mode: 'plaintext', endpoint: '127.0.0.1:8080', set_default: true }),
    ).toBe('plaintext gateways need an http:// endpoint')
    expect(
      schemeMismatch({ mode: 'mtls', endpoint: 'http://127.0.0.1:1', set_default: true }),
    ).toBe('mTLS and OIDC gateways need an https:// endpoint')
    expect(
      schemeMismatch({ mode: 'oidc', endpoint: 'HTTP://gw.test', issuer: 'x', set_default: true }),
    ).toBe('mTLS and OIDC gateways need an https:// endpoint')
    expect(
      schemeMismatch({ mode: 'plaintext', endpoint: 'http://gw.test', set_default: true }),
    ).toBe(undefined)
    expect(schemeMismatch({ mode: 'mtls', endpoint: 'gw.test', set_default: true })).toBe(undefined)
  })

  test('loopback endpoints', () => {
    expect(normalizeEndpoint('  gw.test ')).toBe('https://gw.test')
    for (const e of ['localhost:1', 'http://127.0.0.1', 'https://127.1.2.3:8', 'https://[::1]:1'])
      expect(isLoopbackEndpoint(e)).toBe(true)
    for (const e of ['gw.test', 'http://10.0.0.1', 'not a url', 'https://[fd00::1]'])
      expect(isLoopbackEndpoint(e)).toBe(false)
  })
})
