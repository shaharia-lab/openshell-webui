import { screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { toast } from 'sonner'
import { afterEach, describe, expect, it } from 'vitest'

import { CredentialRefreshSheet } from '../credential-refresh-sheet'
import type { Provider } from '@/gen/datamodel'
import type { ProviderProfile } from '@/gen/openshell'
import { renderApp } from '@/test/render'
import { GW, server } from '@/test/server'

// A profile whose `user-token` is the broker-only subject of a token exchange.
const profile: ProviderProfile = {
  id: 'kc',
  scope: 'platform',
  credentials: [
    {
      name: 'user-token',
      refresh: { strategy: 'PROVIDER_CREDENTIAL_REFRESH_STRATEGY_OAUTH2_REFRESH_TOKEN' },
    },
    {
      name: 'access_token',
      token_grant: {
        grant_type: 'PROVIDER_CREDENTIAL_TOKEN_GRANT_TYPE_TOKEN_EXCHANGE',
        subject_token: { source: 'provider_credential', credential: 'user-token' },
      },
    },
  ],
}

// GITHUB_TOKEN first, so the default credential is not the subject.
const provider: Provider = {
  metadata: { name: 'exchange', workspace: 'default' },
  type: 'kc',
  profile_workspace: '',
  credentials: { GITHUB_TOKEN: 'REDACTED', 'user-token': 'REDACTED' },
}

function serve() {
  const sent: string[] = []
  server.use(
    http.post('/api/gw/:gw/call/GetProviderRefreshStatus', () =>
      HttpResponse.json({ credentials: [] }),
    ),
    http.post('/api/gw/:gw/call/GetProviderProfile', () => HttpResponse.json({ profile })),
    http.post('/api/gw/:gw/call/ConfigureProviderRefresh', async ({ request }) => {
      sent.push(await request.text())
      return HttpResponse.json({})
    }),
  )
  return sent
}

describe('refresh for a broker-only subject credential', () => {
  // Toasts outlive a test's render; clear them so each row sees only its own.
  afterEach(() => {
    toast.dismiss()
  })

  it.each([
    ['OAuth2 refresh token', 'PROVIDER_CREDENTIAL_REFRESH_STRATEGY_OAUTH2_REFRESH_TOKEN'],
    ['OAuth2 client credentials', 'PROVIDER_CREDENTIAL_REFRESH_STRATEGY_OAUTH2_CLIENT_CREDENTIALS'],
  ])('configures %s for a subject key', async (label, value) => {
    const sent = serve()
    renderApp(<CredentialRefreshSheet gw={GW} provider={provider} onOpenChange={() => {}} />)
    const user = userEvent.setup()
    const open = () => screen.getByRole('button', { name: /Configure refresh/ })
    await waitFor(() => expect(open()).toBeEnabled())
    await user.click(open())
    await user.click(await screen.findByRole('combobox', { name: 'Credential' }))
    await user.click(await screen.findByRole('option', { name: 'user-token' }))
    await user.click(screen.getByRole('combobox', { name: 'Strategy' }))
    await user.click(await screen.findByRole('option', { name: label }))
    await user.click(screen.getByRole('button', { name: 'Save' }))
    await waitFor(() => expect(sent).toHaveLength(1))
    expect(sent[0]).toContain('"credential_key":"user-token"')
    expect(sent[0]).toContain(`"strategy":"${value}"`)
    expect(await screen.findByText('Refresh configured for user-token.')).toBeInTheDocument()
  })
})
