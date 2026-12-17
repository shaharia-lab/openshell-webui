import type { QueryClient } from '@tanstack/react-query'
import { screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { delay, http, HttpResponse } from 'msw'
import { describe, expect, it } from 'vitest'

import { UpdateProviderDialog } from '../provider-dialogs'
import type { Provider } from '@/gen/datamodel'
import type { ProviderProfile } from '@/gen/openshell'
import { renderApp } from '@/test/render'
import { GW, server } from '@/test/server'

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

const exchangeProvider = (credentials: Record<string, string> = {}): Provider => ({
  metadata: { name: 'exchange', workspace: 'default' },
  type: 'kc',
  profile_workspace: '',
  credentials,
})

function serve(
  profiles: () => Response | Promise<Response> = () => HttpResponse.json({ profiles: [profile] }),
) {
  const sent: string[] = []
  server.use(
    http.get('/api/gw/:gw/profiles', profiles),
    http.post('/api/gw/:gw/call/UpdateProvider', async ({ request }) => {
      sent.push(await request.text())
      return HttpResponse.json({})
    }),
  )
  return sent
}

function open(provider = exchangeProvider()) {
  return renderApp(<UpdateProviderDialog gw={GW} provider={provider} onOpenChange={() => {}} />)
}

async function addRowAndSubmit(key: string) {
  const user = userEvent.setup()
  await user.click(screen.getByRole('button', { name: /Add credential/ }))
  await user.type(screen.getByRole('textbox', { name: 'Key' }), key)
  await user.type(screen.getByLabelText('Value'), 'fake-value-1')
  await user.click(screen.getByRole('button', { name: 'Update provider' }))
}

/** Waits until the profiles query has ended as `status`, so no test passes on its loading state. */
const profilesSettled = (client: QueryClient, status: 'success' | 'error') =>
  waitFor(() => {
    const [q] = client.getQueryCache().findAll({
      predicate: ({ queryKey }) => queryKey.includes('profiles'),
    })
    expect(q?.state).toMatchObject({ status, fetchStatus: 'idle' })
  })

/** The profile has been resolved once its subject is listed under "Add credentials". */
const subjectsListed = () => screen.findByText(/subject credential of the profile: user-token\./)

describe('update provider: added credential keys', () => {
  it('accepts a declared subject key', async () => {
    const sent = serve()
    open()
    await subjectsListed()
    await addRowAndSubmit('user-token')
    await waitFor(() => expect(sent).toHaveLength(1))
    expect(sent[0]).toContain('"user-token":"fake-value-1"')
  })

  it('refuses a key that is neither an env var nor a declared subject', async () => {
    const sent = serve()
    open()
    await subjectsListed()
    await addRowAndSubmit('other-token')
    expect(
      await screen.findByText(
        /other-token is not an environment variable name or a subject credential of the profile \(user-token\)/,
      ),
    ).toBeInTheDocument()
    expect(sent).toHaveLength(0)
  })

  it.each([
    [
      'the profiles query fails',
      'error' as const,
      () => HttpResponse.json({ error: 'x', code: 'Internal' }, { status: 500 }),
    ],
    ['the type is not listed', 'success' as const, () => HttpResponse.json({ profiles: [] })],
  ])('falls back to env-var names when %s', async (_, status, profiles) => {
    const sent = serve(profiles)
    const { client } = open()
    await profilesSettled(client, status)
    await addRowAndSubmit('user-token')
    expect(await screen.findByText(/user-token must start with a letter/)).toBeInTheDocument()
    expect(sent).toHaveLength(0)
  })

  it('falls back to env-var names while the profiles are loading', async () => {
    const sent = serve(async () => {
      await delay('infinite')
      return HttpResponse.json({ profiles: [profile] })
    })
    open()
    await addRowAndSubmit('user-token')
    expect(await screen.findByText(/user-token must start with a letter/)).toBeInTheDocument()
    expect(sent).toHaveLength(0)
  })

  it('refuses a subject key that already exists', async () => {
    const sent = serve()
    open(exchangeProvider({ 'user-token': 'REDACTED' }))
    await subjectsListed()
    await addRowAndSubmit('user-token')
    expect(
      await screen.findByText('user-token already exists; change it above.'),
    ).toBeInTheDocument()
    expect(sent).toHaveLength(0)
  })

  it('still accepts env-var keys', async () => {
    const sent = serve()
    open()
    await subjectsListed()
    await addRowAndSubmit('NEW_TOKEN')
    await waitFor(() => expect(sent).toHaveLength(1))
    expect(sent[0]).toContain('"NEW_TOKEN":"fake-value-1"')
  })
})
