import { act, fireEvent, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { toast } from 'sonner'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import ProvidersPage from '../providers-page'
import { ssoProfile, ssoProvider } from './oauth-authorize-fixtures'
import { SANITIZED_ERROR } from '@/api/errors'
import { renderApp } from '@/test/render'
import { server, setSession } from '@/test/server'

const ISSUER = 'https://sso.example.test/realms/x'
const OAUTH2 = 'PROVIDER_CREDENTIAL_REFRESH_STRATEGY_OAUTH2_REFRESH_TOKEN'

interface Setup {
  profiles?: object[] | { status: number; code: string }
  cards?: string[]
  flows?: object[]
  /** `credential_key` of each start's answer (default SSO_TOKEN); undefined omits it. */
  startKeys?: (string | undefined)[]
  /** The answer to a manual rotation (default: refreshed). */
  rotateAnswer?: () => Response | Promise<Response>
}

function setup(o: Setup = {}) {
  const seen = {
    profileWorkspaces: [] as (string | null)[],
    statusCalls: 0,
    starts: [] as { url: URL; body: unknown }[],
    rotates: [] as unknown[],
    /** Replaces the profiles the next read returns. */
    profiles: undefined as object[] | undefined,
  }
  const flows = [...(o.flows ?? [{ status: 'pending' }])]
  server.use(
    http.get('/api/gw/:gw/providers', () => HttpResponse.json({ providers: [ssoProvider] })),
    http.get('/api/gw/:gw/profiles', ({ request }) => {
      seen.profileWorkspaces.push(new URL(request.url).searchParams.get('workspace'))
      const p = seen.profiles ?? o.profiles
      if (p && !Array.isArray(p))
        return HttpResponse.json({ error: 'x', code: p.code }, { status: p.status })
      return HttpResponse.json({ profiles: p ?? [ssoProfile] })
    }),
    http.post('/api/gw/:gw/call/GetProviderRefreshStatus', () => {
      seen.statusCalls += 1
      return HttpResponse.json({
        credentials: (o.cards ?? ['SSO_TOKEN']).map((k) => ({
          credential_key: k,
          strategy: OAUTH2,
          status: 'refreshed',
        })),
      })
    }),
    http.post('/api/gw/:gw/providers/:name/oauth-authorize', async ({ request }) => {
      seen.starts.push({ url: new URL(request.url), body: await request.json() })
      return HttpResponse.json({
        flow_id: 'f1',
        authorize_url: 'https://sso.example.test/authorize?state=s',
        credential_key: o.startKeys ? o.startKeys[seen.starts.length - 1] : 'SSO_TOKEN',
      })
    }),
    http.get('/api/oauth/flows/f1', () =>
      HttpResponse.json(flows.length > 1 ? flows.shift() : flows[0]),
    ),
    http.post('/api/gw/:gw/call/RotateProviderCredential', async ({ request }) => {
      seen.rotates.push(await request.json())
      return o.rotateAnswer?.() ?? HttpResponse.json({ status: { status: 'refreshed' } })
    }),
  )
  return seen
}

let success: ReturnType<typeof vi.spyOn>
beforeEach(() => {
  success = vi.spyOn(toast, 'success')
  vi.spyOn(window, 'open').mockReturnValue({
    location: { href: '' },
    opener: {},
    close: vi.fn(),
  } as unknown as Window)
})
afterEach(() => {
  vi.useRealTimers()
  vi.restoreAllMocks()
  act(() => toast.dismiss())
})

type User = ReturnType<typeof userEvent.setup>

async function openSheet(user: User) {
  await user.click(await screen.findByRole('button', { name: 'Actions for sso' }))
  await user.click(await screen.findByRole('menuitem', { name: /Credential refresh/ }))
  return screen.findByRole('dialog', { name: /Credential refresh/ })
}

const authorizeButton = () => screen.getByRole('button', { name: /Authorize in browser/ })

async function openAuthorize(user: User) {
  await openSheet(user)
  await waitFor(() => expect(authorizeButton()).toBeEnabled())
  await user.click(authorizeButton())
  return screen.findByRole('dialog', { name: 'Authorize in browser' })
}

async function fill(user: User, issuer = ISSUER, clientId = 'openshell-provider') {
  await user.type(screen.getByLabelText('Issuer'), issuer)
  await user.type(screen.getByLabelText('Client ID'), clientId)
}

const advance = (ms: number) => act(() => vi.advanceTimersByTimeAsync(ms))

/** Submits with fake timers so polls advance by hand. */
async function submitAndPoll(polls: number) {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'] })
  fireEvent.click(screen.getByRole('button', { name: 'Authorize' }))
  await advance(0)
  for (let i = 0; i < polls; i++) await advance(1000)
}

async function optionTexts(user: User) {
  await user.click(screen.getByRole('combobox', { name: 'Credential' }))
  const options = await screen.findAllByRole('option')
  const texts = options.map((o) => o.textContent)
  await user.keyboard('{Escape}')
  return texts
}

describe('Authorize in browser', () => {
  it('offers Authorize in browser with the eligible keys only', async () => {
    const seen = setup()
    renderApp(<ProvidersPage />, { route: '/providers' })
    const user = userEvent.setup()
    await openAuthorize(user)
    expect(await optionTexts(user)).toEqual([
      'SSO_TOKEN',
      'A_TOKEN',
      'B_TOKEN',
      'user-token',
      'other_idp',
    ])
    expect(seen.profileWorkspaces).toContain('team')
    expect(seen.profileWorkspaces).not.toContain('default')
  })

  it('explains why the button is disabled without a loopback redirect', async () => {
    setSession({ oauth_redirect_uri: null })
    const seen = setup()
    renderApp(<ProvidersPage />, { route: '/providers' })
    const user = userEvent.setup()
    await openSheet(user)
    await waitFor(() => expect(authorizeButton()).toBeDisabled())
    await user.hover(authorizeButton().parentElement!)
    expect(
      await screen.findByText('Browser sign-in needs the WebUI on a loopback address (127.0.0.1).'),
    ).toBeInTheDocument()
    expect(seen.starts).toHaveLength(0)
  })

  it('explains why the button is disabled without an eligible credential', async () => {
    setup({
      profiles: [{ id: 'corp-sso', scope: 'platform', credentials: [{ name: 'SSO_TOKEN' }] }],
    })
    renderApp(<ProvidersPage />, { route: '/providers' })
    const user = userEvent.setup()
    await openSheet(user)
    await waitFor(() => expect(authorizeButton()).toBeDisabled())
    await user.hover(authorizeButton().parentElement!)
    expect(
      await screen.findByText(
        "No credential of this provider's profile can be authorized in the browser (it needs oauth2_refresh_token refresh for a public client).",
      ),
    ).toBeInTheDocument()
  })

  it('is disabled in read-only mode', async () => {
    setSession({ read_only: true })
    setup()
    renderApp(<ProvidersPage />, { route: '/providers' })
    const user = userEvent.setup()
    await openSheet(user)
    await waitFor(() => expect(authorizeButton()).toBeDisabled())
    await user.hover(authorizeButton().parentElement!)
    expect(await screen.findByText('The WebUI runs in read-only mode.')).toBeInTheDocument()
  })

  it('lists the provider keys when the profile cannot be read', async () => {
    setup({ profiles: { status: 403, code: 'PermissionDenied' } })
    renderApp(<ProvidersPage />, { route: '/providers' })
    const user = userEvent.setup()
    await openAuthorize(user)
    expect(
      screen.getByText(
        "The WebUI could not read this provider's profile; the WebUI server checks the credential when you start.",
      ),
    ).toBeInTheDocument()
    expect(await optionTexts(user)).toEqual(['SSO_TOKEN'])
  })

  it('starts with the picked key, issuer and client id', async () => {
    const seen = setup()
    renderApp(<ProvidersPage />, { route: '/providers' })
    const user = userEvent.setup()
    await openAuthorize(user)
    await fill(user, `  ${ISSUER} `, ' openshell-provider ')
    await user.click(screen.getByRole('button', { name: 'Authorize' }))
    await waitFor(() => expect(seen.starts).toHaveLength(1))
    expect(seen.starts[0].body).toEqual({
      credential_key: 'SSO_TOKEN',
      issuer: ISSUER,
      client_id: 'openshell-provider',
    })
    expect(seen.starts[0].url.pathname).toBe('/api/gw/test-gw/providers/sso/oauth-authorize')
    expect(seen.starts[0].url.searchParams.get('workspace')).toBe('team')
  })

  it('refuses an issuer with a query before sending', async () => {
    const seen = setup()
    renderApp(<ProvidersPage />, { route: '/providers' })
    const user = userEvent.setup()
    await openAuthorize(user)
    await fill(user, 'https://sso.example.test/?a=1')
    await user.click(screen.getByRole('button', { name: 'Authorize' }))
    expect(
      await screen.findByText(
        'Enter an https URL (http only for localhost) without user, query or fragment.',
      ),
    ).toBeInTheDocument()
    expect(seen.starts).toHaveLength(0)
  })

  it('toasts and refetches refresh status on success', async () => {
    const seen = setup({ flows: [{ status: 'pending' }, { status: 'succeeded' }] })
    renderApp(<ProvidersPage />, { route: '/providers' })
    const user = userEvent.setup()
    await openAuthorize(user)
    await fill(user)
    const before = seen.statusCalls
    await submitAndPoll(3)
    expect(success).toHaveBeenCalledWith('Authorized SSO_TOKEN.')
    expect(seen.statusCalls).toBeGreaterThan(before)
    expect(screen.queryByRole('dialog', { name: 'Authorize in browser' })).toBeNull()
  })

  it('offers Rotate now when material was saved but rotation failed', async () => {
    const seen = setup({
      flows: [{ status: 'failed', error: SANITIZED_ERROR.oauthSavedRotateFailed }],
    })
    renderApp(<ProvidersPage />, { route: '/providers' })
    const user = userEvent.setup()
    await openAuthorize(user)
    await fill(user)
    await submitAndPoll(1)
    const dialog = screen.getByRole('dialog', { name: 'Authorize in browser' })
    expect(within(dialog).getByText(SANITIZED_ERROR.oauthSavedRotateFailed)).toBeInTheDocument()
    vi.useRealTimers()
    await user.click(within(dialog).getByRole('button', { name: /Rotate now/ }))
    await waitFor(() => expect(seen.rotates).toHaveLength(1))
    expect(seen.rotates[0]).toEqual({ provider: 'sso', credential_key: 'SSO_TOKEN' })
  })

  async function failedRotation(rotateAnswer?: Setup['rotateAnswer']) {
    const seen = setup({
      flows: [{ status: 'failed', error: SANITIZED_ERROR.oauthSavedRotateFailed }],
      rotateAnswer,
    })
    renderApp(<ProvidersPage />, { route: '/providers' })
    const user = userEvent.setup()
    await openAuthorize(user)
    await fill(user)
    await submitAndPoll(1)
    vi.useRealTimers()
    await user.click(screen.getByRole('button', { name: /Rotate now/ }))
    await waitFor(() => expect(seen.rotates).toHaveLength(1))
  }
  const authorizeDialog = () => screen.queryByRole('dialog', { name: 'Authorize in browser' })

  it('closes after a confirmed manual rotation', async () => {
    await failedRotation()
    await waitFor(() => expect(authorizeDialog()).toBeNull())
    expect(success).toHaveBeenCalledWith('SSO_TOKEN rotated.')
  })

  it('closes without claiming success when a manual rotation is not confirmed', async () => {
    const warning = vi.spyOn(toast, 'warning')
    await failedRotation(() => HttpResponse.json({ status: { status: 'refresh_in_progress' } }))
    await waitFor(() => expect(authorizeDialog()).toBeNull())
    expect(success).not.toHaveBeenCalled()
    expect(warning).toHaveBeenCalledWith(
      'The gateway did not confirm that SSO_TOKEN was rotated.',
      { description: "Check the credential's refresh status before rotating again." },
    )
  })

  it('keeps Rotate now after a refused manual rotation', async () => {
    await failedRotation(() =>
      HttpResponse.json({ error: 'no', code: 'FailedPrecondition' }, { status: 400 }),
    )
    await waitFor(() => expect(screen.getByRole('button', { name: /Rotate now/ })).toBeEnabled())
    expect(authorizeDialog()).toBeInTheDocument()
  })

  it('blocks a new sign-in while a manual rotation runs', async () => {
    let answer = () => {}
    await failedRotation(
      () =>
        new Promise<Response>((resolve) => {
          answer = () => resolve(HttpResponse.json({ status: { status: 'refreshed' } }))
        }),
    )
    expect(screen.getByRole('button', { name: 'Authorize' })).toBeDisabled()
    answer()
    await waitFor(() => expect(authorizeDialog()).toBeNull())
  })

  it('keeps the key the backend resolved when the profile changes during sign-in', async () => {
    const seen = setup({
      flows: [
        { status: 'pending' },
        { status: 'failed', error: SANITIZED_ERROR.oauthSavedRotateFailed },
      ],
    })
    const { client } = renderApp(<ProvidersPage />, { route: '/providers' })
    const user = userEvent.setup()
    await openAuthorize(user)
    await fill(user)
    await submitAndPoll(1)
    // Now SSO_TOKEN names a credential whose only environment key is another one.
    seen.profiles = [
      {
        ...ssoProfile,
        credentials: [
          { ...ssoProfile.credentials![0], name: 'SSO_TOKEN', env_vars: ['OTHER_TOKEN'] },
        ],
      },
    ]
    const reads = seen.profileWorkspaces.length
    await act(() => client.invalidateQueries())
    expect(seen.profileWorkspaces.length).toBeGreaterThan(reads)
    await advance(1000)
    vi.useRealTimers()
    const dialog = screen.getByRole('dialog', { name: 'Authorize in browser' })
    await user.click(within(dialog).getByRole('button', { name: /Rotate now/ }))
    await waitFor(() => expect(seen.rotates).toHaveLength(1))
    expect(seen.rotates[0]).toEqual({ provider: 'sso', credential_key: 'SSO_TOKEN' })
  })

  it('names the key the backend resolved in the success toast', async () => {
    setup({ flows: [{ status: 'succeeded' }], startKeys: ['B_TOKEN'] })
    renderApp(<ProvidersPage />, { route: '/providers' })
    const user = userEvent.setup()
    await openAuthorize(user)
    await fill(user)
    await submitAndPoll(1)
    expect(success).toHaveBeenCalledWith('Authorized B_TOKEN.')
  })

  it("never offers Rotate now with an earlier sign-in's key", async () => {
    setup({
      flows: [{ status: 'failed', error: SANITIZED_ERROR.oauthSavedRotateFailed }],
      startKeys: ['SSO_TOKEN', undefined],
    })
    renderApp(<ProvidersPage />, { route: '/providers' })
    const user = userEvent.setup()
    await openAuthorize(user)
    await fill(user)
    await submitAndPoll(1)
    const dialog = screen.getByRole('dialog', { name: 'Authorize in browser' })
    expect(within(dialog).getByRole('button', { name: /Rotate now/ })).toBeEnabled()
    await submitAndPoll(1)
    expect(within(dialog).getByText(SANITIZED_ERROR.oauthSavedRotateFailed)).toBeInTheDocument()
    expect(within(dialog).queryByRole('button', { name: /Rotate now/ })).toBeNull()
  })

  it('offers no retry while the first rotation is unconfirmed, and refetches the status', async () => {
    const seen = setup({
      flows: [
        { status: 'completing' },
        { status: 'failed', error: SANITIZED_ERROR.oauthSavedRotateUnconfirmed },
      ],
    })
    renderApp(<ProvidersPage />, { route: '/providers' })
    const user = userEvent.setup()
    await openAuthorize(user)
    await fill(user)
    await submitAndPoll(1)
    const before = seen.statusCalls
    await advance(1000)
    const dialog = screen.getByRole('dialog', { name: 'Authorize in browser' })
    expect(
      within(dialog).getByText(SANITIZED_ERROR.oauthSavedRotateUnconfirmed),
    ).toBeInTheDocument()
    expect(within(dialog).queryByText('Sign-in failed')).toBeNull()
    expect(within(dialog).queryByRole('button', { name: /Rotate now/ })).toBeNull()
    vi.useRealTimers()
    await waitFor(() => expect(seen.statusCalls).toBeGreaterThan(before))
    expect(seen.rotates).toHaveLength(0)
  })

  it('offers no retry when the save itself is unconfirmed', async () => {
    setup({ flows: [{ status: 'failed', error: SANITIZED_ERROR.outcomeUncertain }] })
    renderApp(<ProvidersPage />, { route: '/providers' })
    const user = userEvent.setup()
    await openAuthorize(user)
    await fill(user)
    await submitAndPoll(1)
    const dialog = screen.getByRole('dialog', { name: 'Authorize in browser' })
    expect(within(dialog).getByText(SANITIZED_ERROR.outcomeUncertain)).toBeInTheDocument()
    expect(within(dialog).queryByRole('button', { name: /Rotate now/ })).toBeNull()
  })

  it('shows the fixed text for other failures', async () => {
    setup({ flows: [{ status: 'failed', error: SANITIZED_ERROR.oauthNoRefreshToken }] })
    renderApp(<ProvidersPage />, { route: '/providers' })
    const user = userEvent.setup()
    await openAuthorize(user)
    await fill(user)
    await submitAndPoll(1)
    const dialog = screen.getByRole('dialog', { name: 'Authorize in browser' })
    expect(within(dialog).getByText(SANITIZED_ERROR.oauthNoRefreshToken)).toBeInTheDocument()
    expect(within(dialog).queryByRole('button', { name: /Rotate now/ })).toBeNull()
  })

  it('shows Finishing… while the flow completes', async () => {
    setup({
      flows: [
        { status: 'pending' },
        { status: 'completing' },
        { status: 'completing' },
        { status: 'succeeded' },
      ],
    })
    renderApp(<ProvidersPage />, { route: '/providers' })
    const user = userEvent.setup()
    await openAuthorize(user)
    await fill(user)
    await submitAndPoll(2)
    expect(screen.getByRole('button', { name: 'Finishing…' })).toBeDisabled()
    await advance(1000)
    expect(screen.getByRole('button', { name: 'Finishing…' })).toBeDisabled()
    await advance(1000)
    expect(success).toHaveBeenCalledWith('Authorized SSO_TOKEN.')
    expect(screen.queryByRole('button', { name: 'Finishing…' })).toBeNull()
  })

  it('explains a cancelled flow', async () => {
    setup({ flows: [{ status: 'cancelled' }] })
    renderApp(<ProvidersPage />, { route: '/providers' })
    const user = userEvent.setup()
    await openAuthorize(user)
    await fill(user)
    await submitAndPoll(1)
    expect(
      screen.getByText('This sign-in was replaced by a newer one for the same credential.'),
    ).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Authorize' })).toBeEnabled()
  })

  it('explains a change during sign-in', async () => {
    setup({ flows: [{ status: 'failed', error: SANITIZED_ERROR.oauthChanged }] })
    renderApp(<ProvidersPage />, { route: '/providers' })
    const user = userEvent.setup()
    await openAuthorize(user)
    await fill(user)
    await submitAndPoll(1)
    const dialog = screen.getByRole('dialog', { name: 'Authorize in browser' })
    expect(within(dialog).getByText(SANITIZED_ERROR.oauthChanged)).toBeInTheDocument()
    expect(within(dialog).queryByRole('button', { name: /Rotate now/ })).toBeNull()
    expect(within(dialog).getByRole('button', { name: 'Authorize' })).toBeEnabled()
  })

  it('opens prefilled from a card', async () => {
    setup({ cards: ['SSO_TOKEN', 'B_TOKEN'] })
    renderApp(<ProvidersPage />, { route: '/providers' })
    const user = userEvent.setup()
    await openSheet(user)
    const buttons = await screen.findAllByRole('button', { name: 'Reauthorize in browser' })
    expect(buttons).toHaveLength(2)
    await waitFor(() => expect(buttons[1]).toBeEnabled())
    await user.click(buttons[1])
    const dialog = await screen.findByRole('dialog', { name: 'Authorize in browser' })
    expect(within(dialog).getByRole('combobox', { name: 'Credential' })).toHaveTextContent(
      'B_TOKEN',
    )
  })
})
