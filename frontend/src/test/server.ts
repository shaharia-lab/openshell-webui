import { http, HttpResponse } from 'msw'
import { setupServer } from 'msw/node'

import type { Gateway, Session } from '@/api/types'

export const GW = 'test-gw'

export const gateway: Gateway = {
  name: GW,
  endpoint: 'https://127.0.0.1:17670',
  auth_mode: 'mtls',
  is_remote: false,
  active: true,
  local: false,
}

/**
 * A sandbox's /effective-policy answer as a gateway (0.1.12 and later) gives
 * it for a YAML policy: GetSandboxConfig always sets the policy body and its
 * source. `policyKind` needs both to report `yaml`.
 */
export const yamlEffectivePolicy = (policy: object = {}) => ({
  policy,
  policy_source: 'POLICY_SOURCE_SANDBOX',
})

const defaultSession: Session = {
  csrf_token: 'token-1',
  read_only: false,
  registry_writable: true,
  oauth_redirect_uri: 'http://127.0.0.1:8787/callback',
}
let session: Session = { ...defaultSession }
export const setSession = (s: Partial<Session>) => (session = { ...session, ...s })

/** Handlers every page needs; tests add their own with server.use(). */
export const defaultHandlers = [
  http.get('/api/session', () => HttpResponse.json(session)),
  http.get('/api/gateways', () => HttpResponse.json([gateway])),
  http.post('/api/gateways/:name/login', () =>
    HttpResponse.json({ flow_id: 'f1', authorize_url: 'http://127.0.0.1:9/authorize?state=s' }),
  ),
  http.post('/api/gateways/:name/logout', () => HttpResponse.json({})),
  http.get('/api/oauth/flows/:id', () => HttpResponse.json({ status: 'pending' })),
  http.get('/api/about', () =>
    HttpResponse.json({
      version: '0.1.1',
      repository: 'https://github.com/shaharia-lab/openshell-webui',
      openshell_cli_version: '0.1.5',
      update_check: true,
      latest_release: { version: '0.1.1', url: 'https://example.test/v0.1.1' },
      update_available: false,
    }),
  ),
  http.get('/api/gw/:gw/health', () =>
    HttpResponse.json({ status: 'SERVICE_STATUS_HEALTHY', version: '0.1.5' }),
  ),
  http.get('/api/gw/:gw/whoami', () =>
    HttpResponse.json({ subject: 'tester', roles: ['openshell-user'], identity_provider: 'mtls' }),
  ),
  http.get('/api/gw/:gw/workspaces', () =>
    HttpResponse.json({ workspaces: [{ metadata: { name: 'default' } }] }),
  ),
  http.get('/api/gw/:gw/sandboxes', () => HttpResponse.json({})),
  http.get('/api/gw/:gw/providers', () => HttpResponse.json({})),
  http.get('/api/gw/:gw/profiles', () => HttpResponse.json({})),
  http.get('/api/gw/:gw/templates', () => HttpResponse.json({})),
  http.get('/api/gw/:gw/services', () => HttpResponse.json({})),
  http.get('/api/gw/:gw/secrets', () => HttpResponse.json({})),
  http.get('/api/gw/:gw/info', () => HttpResponse.json({})),
  http.get('/api/gw/:gw/sandboxes/:name/policy', () =>
    HttpResponse.json({ revision: { version: 1, policy: {} } }),
  ),
  http.get('/api/gw/:gw/sandboxes/:name/effective-policy', () =>
    HttpResponse.json(yamlEffectivePolicy()),
  ),
]

export const server = setupServer(...defaultHandlers)

export function resetServer() {
  session = { ...defaultSession }
  server.resetHandlers()
}
