import type { QueryClient } from '@tanstack/react-query'
import { act, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { delay, http, HttpResponse } from 'msw'
import { toast } from 'sonner'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import ProvidersPage from '../providers-page'
import { SANITIZED_ERROR } from '@/api/errors'
import { ALL_WORKSPACES } from '@/api/types'
import { usePreferences } from '@/lib/preferences'
import { renderApp } from '@/test/render'
import { gateway, server } from '@/test/server'

const VALUE = 'not-a-real-secret-9c1e'
const TOKEN_URL = 'https://auth.example.test/token'
const INVALID_SENTENCE =
  'The gateway rejected the refresh configuration. Check the strategy, the material keys and values, the picked secrets and the expiry.'

const provider = (workspace: string, profileWorkspace = workspace) => ({
  metadata: { name: 'gh', workspace },
  type: 'github',
  profile_workspace: profileWorkspace,
  credentials: { TOKEN: '[redacted]' },
})

const secret = (name: string, endpoints?: string[]) => ({
  metadata: { name },
  refresh_use: endpoints ? { allowed_endpoints: endpoints } : undefined,
})

interface Setup {
  providers?: object[]
  /** Secrets per workspace (or a handler response). */
  secrets?: Record<string, object[]>
  secretsWait?: Record<string, number>
  secretsError?: { status: number; code: string }
  /** The profile's token URL, or an error for GetProviderProfile. */
  profile?: { tokenUrl?: string } | { status: number; code: string }
  configure?: () => Response | Promise<Response>
}

function setup(o: Setup = {}) {
  const seen = {
    secretLists: [] as (string | null)[],
    profileUrls: [] as URL[],
    configures: [] as Record<string, unknown>[],
  }
  server.use(
    http.get('/api/gw/:gw/providers', () =>
      HttpResponse.json({ providers: o.providers ?? [provider('team')] }),
    ),
    http.get('/api/gw/:gw/secrets', async ({ request }) => {
      const ws = new URL(request.url).searchParams.get('workspace')
      seen.secretLists.push(ws)
      if (o.secretsError)
        return HttpResponse.json(
          { error: 'x', code: o.secretsError.code },
          { status: o.secretsError.status },
        )
      if (o.secretsWait?.[ws ?? '']) await delay(o.secretsWait[ws ?? ''])
      return HttpResponse.json({ secrets: o.secrets?.[ws ?? ''] ?? [] })
    }),
    http.post('/api/gw/:gw/call/GetProviderRefreshStatus', () => HttpResponse.json({})),
    http.post('/api/gw/:gw/call/GetProviderProfile', ({ request }) => {
      seen.profileUrls.push(new URL(request.url))
      const p = o.profile
      if (p && 'status' in p)
        return HttpResponse.json({ error: 'x', code: p.code }, { status: p.status })
      return HttpResponse.json({
        profile: {
          id: 'github',
          credentials: [{ name: 'TOKEN', refresh: { token_url: p?.tokenUrl ?? '' } }],
        },
      })
    }),
    http.post('/api/gw/:gw/call/ConfigureProviderRefresh', async ({ request }) => {
      seen.configures.push((await request.json()) as Record<string, unknown>)
      return o.configure ? o.configure() : HttpResponse.json({})
    }),
  )
  return seen
}

const cacheText = (qc: QueryClient) =>
  JSON.stringify({
    queries: qc
      .getQueryCache()
      .getAll()
      .map((q) => [q.queryKey, q.state.data, q.state.error?.message]),
    mutations: qc
      .getMutationCache()
      .getAll()
      .map((m) => [m.options.mutationKey, m.state.variables, m.state.data, m.state.error?.message]),
  })

let success: ReturnType<typeof vi.spyOn>
let failure: ReturnType<typeof vi.spyOn>
beforeEach(() => {
  success = vi.spyOn(toast, 'success')
  failure = vi.spyOn(toast, 'error')
})
afterEach(() => {
  vi.restoreAllMocks()
  act(() => toast.dismiss())
})

type User = ReturnType<typeof userEvent.setup>

/** Opens the refresh sheet of the `index`th provider row. */
async function openSheet(user: User, index = 0) {
  const actions = await screen.findAllByRole('button', { name: 'Actions for gh' })
  await user.click(actions[index])
  await user.click(await screen.findByRole('menuitem', { name: /Credential refresh/ }))
  return screen.findByRole('dialog', { name: /Credential refresh/ })
}

async function openConfigure(user: User, index = 0) {
  await openSheet(user, index)
  await waitFor(() =>
    expect(screen.getByRole('button', { name: /Configure refresh/ })).toBeEnabled(),
  )
  await user.click(screen.getByRole('button', { name: /Configure refresh/ }))
  return screen.findByRole('dialog', { name: 'Configure credential refresh' })
}

async function addSecretRow(user: User, key: string) {
  await user.click(await screen.findByRole('button', { name: /Add secret material/ }))
  const keys = screen.getAllByLabelText(/^Secret material key/)
  await user.type(keys[keys.length - 1], key)
}

async function openPicker(user: User, row = 1) {
  await user.click(screen.getByRole('combobox', { name: `Secret for material ${row}` }))
  return screen.findAllByRole('option')
}

const optionNames = (options: HTMLElement[]) => options.map((o) => o.textContent)

describe('Configure refresh with workspace secrets', () => {
  it('picker lists only refresh-eligible secrets of the provider workspace', async () => {
    const seen = setup({
      secrets: { team: [secret('oauth-client', [TOKEN_URL]), secret('deploy-key')] },
    })
    renderApp(<ProvidersPage />, { route: '/providers' })
    const user = userEvent.setup()
    await openConfigure(user)
    await addSecretRow(user, 'client_secret')
    const options = await openPicker(user)
    expect(optionNames(options)).toEqual(['oauth-client'])
    expect(seen.secretLists).toContain('team')
  })

  it('sends material_secrets and secret_material_keys', async () => {
    const seen = setup({ secrets: { team: [secret('oauth-client', [TOKEN_URL])] } })
    renderApp(<ProvidersPage />, { route: '/providers' })
    const user = userEvent.setup()
    await openConfigure(user)
    await user.click(screen.getByRole('button', { name: /Add material/ }))
    await user.type(screen.getByPlaceholderText('name'), 'client_id')
    await user.type(screen.getByPlaceholderText('value'), 'abc')
    await addSecretRow(user, 'client_secret')
    await user.click((await openPicker(user))[0])
    await user.click(screen.getByRole('button', { name: 'Save' }))
    await waitFor(() => expect(seen.configures).toHaveLength(1))
    expect(seen.configures[0]).toMatchObject({
      provider: 'gh',
      credential_key: 'TOKEN',
      material: { client_id: 'abc' },
      material_secrets: { client_secret: 'oauth-client' },
      secret_material_keys: ['client_id', 'client_secret'],
    })
    expect(success).toHaveBeenCalledWith('Refresh configured for TOKEN.')
  })

  it('disables secrets whose endpoints do not match the known token endpoint', async () => {
    setup({
      profile: { tokenUrl: TOKEN_URL },
      secrets: {
        team: [secret('other', ['https://other.example.test/token']), secret('ok', [TOKEN_URL])],
      },
    })
    renderApp(<ProvidersPage />, { route: '/providers' })
    const user = userEvent.setup()
    await openConfigure(user)
    await addSecretRow(user, 'client_secret')
    await screen.findByText(new RegExp(`disabled unless they allow ${TOKEN_URL}`))
    const options = await openPicker(user)
    expect(optionNames(options)).toEqual(['ok', `other (Not allowed for ${TOKEN_URL})`])
    expect(options[1]).toHaveAttribute('aria-disabled', 'true')
    expect(options[0]).not.toHaveAttribute('aria-disabled', 'true')
  })

  it('resolves a platform-scoped profile with scope=platform', async () => {
    const seen = setup({
      providers: [provider('team', '')],
      profile: { tokenUrl: TOKEN_URL },
      secrets: { team: [secret('other', ['https://other.example.test/token'])] },
    })
    renderApp(<ProvidersPage />, { route: '/providers' })
    const user = userEvent.setup()
    await openConfigure(user)
    await addSecretRow(user, 'client_secret')
    await waitFor(() => expect(seen.profileUrls).toHaveLength(1))
    expect(seen.profileUrls[0].searchParams.get('scope')).toBe('platform')
    expect(seen.profileUrls[0].searchParams.has('workspace')).toBe(false)
    const options = await openPicker(user)
    expect(options[0]).toHaveAttribute('aria-disabled', 'true')
  })

  it('resolves the profile from profile_workspace, not the selected workspace', async () => {
    const seen = setup({
      providers: [provider('team', 'team')],
      profile: { tokenUrl: TOKEN_URL },
      secrets: { team: [secret('ok', [TOKEN_URL])] },
    })
    renderApp(<ProvidersPage />, { route: '/providers' })
    act(() => usePreferences.setState({ workspace: ALL_WORKSPACES }))
    const user = userEvent.setup()
    await openConfigure(user)
    await addSecretRow(user, 'client_secret')
    await waitFor(() => expect(seen.profileUrls).toHaveLength(1))
    expect(seen.profileUrls[0].searchParams.get('workspace')).toBe('team')
    expect(seen.profileUrls[0].searchParams.has('scope')).toBe(false)
    const options = await openPicker(user)
    expect(options[0]).not.toHaveAttribute('aria-disabled', 'true')
  })

  it('treats an unresolvable profile as unknown', async () => {
    const cases: Setup[] = [
      { profile: { status: 404, code: 'NotFound' } },
      { profile: { status: 403, code: 'PermissionDenied' }, providers: [provider('team', '')] },
      { profile: { tokenUrl: TOKEN_URL }, providers: [provider('team', 'other')] },
    ]
    for (const c of cases) {
      const seen = setup({
        ...c,
        secrets: { team: [secret('a', ['https://a.test/t']), secret('b', ['https://b.test/t'])] },
      })
      const r = renderApp(<ProvidersPage />, { route: '/providers' })
      const user = userEvent.setup()
      await openConfigure(user)
      await addSecretRow(user, 'client_secret')
      const options = await openPicker(user)
      expect(options).toHaveLength(2)
      for (const o of options) expect(o).not.toHaveAttribute('aria-disabled', 'true')
      expect(screen.queryByText(/Not allowed for/)).toBeNull()
      if (
        c.providers?.[0] &&
        (c.providers[0] as { profile_workspace: string }).profile_workspace === 'other'
      )
        expect(seen.profileUrls).toHaveLength(0)
      await user.keyboard('{Escape}')
      r.unmount()
    }
  }, 20_000)

  it('leaves the decision to the gateway when the endpoint is unknown', async () => {
    setup({
      secrets: { team: [secret('ok', [TOKEN_URL]), secret('other', ['https://o.test/t'])] },
      configure: () =>
        HttpResponse.json(
          { error: SANITIZED_ERROR.invalid, code: 'InvalidArgument' },
          { status: 400 },
        ),
    })
    renderApp(<ProvidersPage />, { route: '/providers' })
    const user = userEvent.setup()
    await openConfigure(user)
    await addSecretRow(user, 'client_secret')
    const options = await openPicker(user)
    for (const o of options) expect(o).not.toHaveAttribute('aria-disabled', 'true')
    await user.click(options.find((o) => o.textContent === 'other')!)
    await user.click(screen.getByRole('button', { name: 'Save' }))
    expect(await screen.findByText(INVALID_SENTENCE)).toBeInTheDocument()
  })

  it('rejects a key given both inline and from a secret', async () => {
    const seen = setup({ secrets: { team: [secret('oauth-client', [TOKEN_URL])] } })
    renderApp(<ProvidersPage />, { route: '/providers' })
    const user = userEvent.setup()
    await openConfigure(user)
    await user.click(screen.getByRole('button', { name: /Add material/ }))
    await user.type(screen.getByPlaceholderText('name'), 'client_secret')
    await user.type(screen.getByPlaceholderText('value'), 'x')
    await addSecretRow(user, 'client_secret')
    await user.click((await openPicker(user))[0])
    await user.click(screen.getByRole('button', { name: 'Save' }))
    expect(
      await screen.findByText(
        'A material key comes from either a value or a secret, not both: client_secret.',
      ),
    ).toBeInTheDocument()
    expect(seen.configures).toHaveLength(0)
  })

  it('rejects a duplicate secret-backed key', async () => {
    const seen = setup({ secrets: { team: [secret('oauth-client', [TOKEN_URL])] } })
    renderApp(<ProvidersPage />, { route: '/providers' })
    const user = userEvent.setup()
    await openConfigure(user)
    await addSecretRow(user, 'k')
    await user.click((await openPicker(user, 1))[0])
    await addSecretRow(user, 'k')
    await user.click((await openPicker(user, 2))[0])
    await user.click(screen.getByRole('button', { name: 'Save' }))
    expect(
      await screen.findByText('Each secret-backed material key can appear once: k.'),
    ).toBeInTheDocument()
    expect(seen.configures).toHaveLength(0)
  })

  it('says when no secret is eligible and links to the Secrets page', async () => {
    setup({ secrets: { team: [secret('deploy-key')] } })
    renderApp(<ProvidersPage />, { route: '/providers' })
    const user = userEvent.setup()
    await openConfigure(user)
    expect(
      await screen.findByText(/No secret in this workspace can be used for refresh/),
    ).toBeInTheDocument()
    expect(screen.getByRole('link', { name: /Secrets page/ })).toHaveAttribute('href', '/secrets')
  })

  it('still configures inline material when the gateway has no secrets', async () => {
    const seen = setup({ secretsError: { status: 501, code: 'Unimplemented' } })
    renderApp(<ProvidersPage />, { route: '/providers' })
    const user = userEvent.setup()
    await openConfigure(user)
    expect(await screen.findByText('This is not supported by this gateway.')).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: /Add material/ }))
    await user.type(screen.getByPlaceholderText('name'), 'refresh_token')
    await user.type(screen.getByPlaceholderText('value'), 'abc')
    await user.click(screen.getByRole('button', { name: 'Save' }))
    await waitFor(() => expect(seen.configures).toHaveLength(1))
    expect(seen.configures[0]).not.toHaveProperty('material_secrets')
    expect(seen.configures[0].secret_material_keys).toEqual(['refresh_token'])
  })

  it('keeps inline material out of query and mutation caches and toasts', async () => {
    let fail = false
    const seen = setup({
      configure: () =>
        fail
          ? HttpResponse.json({ error: `bad ${VALUE}`, code: 'InvalidArgument' }, { status: 400 })
          : HttpResponse.json({}),
    })
    const { client } = renderApp(<ProvidersPage />, { route: '/providers' })
    const user = userEvent.setup()
    const fill = async () => {
      await user.click(screen.getByRole('button', { name: /Add material/ }))
      await user.type(screen.getByPlaceholderText('name'), 'client_secret')
      await user.type(screen.getByPlaceholderText('value'), VALUE)
      await user.click(screen.getByRole('button', { name: 'Save' }))
    }
    await openConfigure(user)
    await fill()
    await waitFor(() => expect(seen.configures).toHaveLength(1))
    await waitFor(() =>
      expect(screen.queryByRole('dialog', { name: 'Configure credential refresh' })).toBeNull(),
    )
    fail = true
    await user.click(screen.getByRole('button', { name: /Configure refresh/ }))
    await screen.findByRole('dialog', { name: 'Configure credential refresh' })
    await fill()
    expect(await screen.findByText(INVALID_SENTENCE)).toBeInTheDocument()
    expect(seen.configures[1]).toMatchObject({ material: { client_secret: VALUE } })
    expect(screen.queryByText(new RegExp(VALUE))).toBeNull()
    expect((screen.getByPlaceholderText('value') as HTMLInputElement).value).toBe('')
    const text = cacheText(client)
    expect(text).not.toContain(VALUE)
    expect(text).not.toContain('ConfigureProviderRefresh')
    expect(JSON.stringify([success.mock.calls, failure.mock.calls])).not.toContain(VALUE)
    expect(JSON.stringify({ ...localStorage })).not.toContain(VALUE)
  })

  it('closes the sheet when the gateway or workspace changes', async () => {
    setup()
    server.use(
      http.get('/api/gateways', () =>
        HttpResponse.json([gateway, { ...gateway, name: 'gw2', active: false }]),
      ),
    )
    renderApp(<ProvidersPage />, { route: '/providers' })
    const user = userEvent.setup()
    await openSheet(user)
    act(() => usePreferences.setState({ workspace: 'other' }))
    await waitFor(() =>
      expect(screen.queryByRole('dialog', { name: /Credential refresh/ })).toBeNull(),
    )

    act(() => usePreferences.setState({ workspace: 'team' }))
    await openSheet(user)
    act(() => usePreferences.setState({ gateway: 'gw2' }))
    await waitFor(() =>
      expect(screen.queryByRole('dialog', { name: /Credential refresh/ })).toBeNull(),
    )
  })

  it("picker never shows another scope's secrets", async () => {
    setup({
      providers: [provider('team'), provider('other')],
      secrets: {
        team: [secret('team-secret', [TOKEN_URL])],
        other: [secret('other-secret', [TOKEN_URL])],
      },
      secretsWait: { team: 300, other: 50 },
    })
    renderApp(<ProvidersPage />, { route: '/providers' })
    act(() => usePreferences.setState({ workspace: ALL_WORKSPACES }))
    const user = userEvent.setup()
    await openConfigure(user, 0)
    await user.keyboard('{Escape}')
    await waitFor(() =>
      expect(screen.queryByRole('dialog', { name: 'Configure credential refresh' })).toBeNull(),
    )
    await user.keyboard('{Escape}')
    await waitFor(() =>
      expect(screen.queryByRole('dialog', { name: /Credential refresh/ })).toBeNull(),
    )
    const dialog = await openConfigure(user, 1)
    await addSecretRow(user, 'client_secret')
    await within(dialog).findByRole('combobox', { name: 'Secret for material 1' })
    await waitFor(async () => expect(optionNames(await openPicker(user))).toEqual(['other-secret']))
    await user.keyboard('{Escape}')
    await new Promise((r) => setTimeout(r, 400))
    expect(optionNames(await openPicker(user))).toEqual(['other-secret'])
  })

  describe('revalidates selected secrets at submit', () => {
    const OTHER_URL = 'https://other.example.test/token'
    /** Two credentials with different token endpoints. */
    function twoCredentials() {
      server.use(
        http.post('/api/gw/:gw/call/GetProviderProfile', () =>
          HttpResponse.json({
            profile: {
              id: 'github',
              credentials: [
                { name: 'TOKEN', refresh: { token_url: TOKEN_URL } },
                { name: 'OTHER', refresh: { token_url: OTHER_URL } },
              ],
            },
          }),
        ),
      )
    }
    const twoKeyProvider = { ...provider('team'), credentials: { TOKEN: 'x', OTHER: 'y' } }

    it('refuses a selected secret that became incompatible', async () => {
      const seen = setup({
        providers: [twoKeyProvider],
        secrets: { team: [secret('ok', [TOKEN_URL])] },
      })
      twoCredentials()
      renderApp(<ProvidersPage />, { route: '/providers' })
      const user = userEvent.setup()
      await openConfigure(user)
      await addSecretRow(user, 'client_secret')
      await screen.findByText(new RegExp(`disabled unless they allow ${TOKEN_URL}`))
      await user.click((await openPicker(user))[0])
      // Switch to the credential whose token endpoint "ok" does not allow.
      await user.click(screen.getByRole('combobox', { name: 'Credential' }))
      await user.click(await screen.findByRole('option', { name: 'OTHER' }))
      await screen.findByText(new RegExp(`disabled unless they allow ${OTHER_URL}`))
      await user.click(screen.getByRole('button', { name: 'Save' }))
      expect(await screen.findByText(`ok is not allowed for ${OTHER_URL}.`)).toBeInTheDocument()
      expect(seen.configures).toHaveLength(0)
    })

    it('refuses a selected secret that is no longer listed, keeping its row visible', async () => {
      const secrets = { team: [secret('ok', [TOKEN_URL])] }
      const seen = setup({ secrets })
      const { client } = renderApp(<ProvidersPage />, { route: '/providers' })
      const user = userEvent.setup()
      await openConfigure(user)
      await addSecretRow(user, 'client_secret')
      await user.click((await openPicker(user))[0])
      secrets.team = []
      await act(() => client.refetchQueries({ queryKey: ['gw'] }))
      await screen.findByText(/No secret in this workspace can be used for refresh/)
      expect(screen.getByRole('combobox', { name: 'Secret for material 1' })).toBeInTheDocument()
      await user.click(screen.getByRole('button', { name: 'Save' }))
      expect(
        await screen.findByText('ok is no longer a refresh secret in this workspace.'),
      ).toBeInTheDocument()
      expect(seen.configures).toHaveLength(0)
    })

    it('treats a successful list without a secrets field as empty', async () => {
      // Protobuf JSON may omit an empty repeated field: `{}` is a known-empty list.
      const seen = setup({ secrets: { team: [secret('ok', [TOKEN_URL])] } })
      const { client } = renderApp(<ProvidersPage />, { route: '/providers' })
      const user = userEvent.setup()
      await openConfigure(user)
      await addSecretRow(user, 'client_secret')
      await user.click((await openPicker(user))[0])
      server.use(http.get('/api/gw/:gw/secrets', () => HttpResponse.json({})))
      await act(() => client.refetchQueries({ queryKey: ['gw'] }))
      await screen.findByText(/No secret in this workspace can be used for refresh/)
      await user.click(screen.getByRole('button', { name: 'Save' }))
      expect(
        await screen.findByText('ok is no longer a refresh secret in this workspace.'),
      ).toBeInTheDocument()
      expect(seen.configures).toHaveLength(0)
    })

    it('refuses a selected secret that is no longer refresh-eligible', async () => {
      const secrets = { team: [secret('ok', [TOKEN_URL])] }
      const seen = setup({ secrets })
      const { client } = renderApp(<ProvidersPage />, { route: '/providers' })
      const user = userEvent.setup()
      await openConfigure(user)
      await addSecretRow(user, 'client_secret')
      await user.click((await openPicker(user))[0])
      secrets.team = [secret('ok'), secret('more', [TOKEN_URL])]
      await act(() => client.refetchQueries({ queryKey: ['gw'] }))
      await user.click(screen.getByRole('button', { name: 'Save' }))
      expect(
        await screen.findByText('ok is no longer a refresh secret in this workspace.'),
      ).toBeInTheDocument()
      expect(seen.configures).toHaveLength(0)
    })

    it('keeps selected rows visible when the secrets list fails', async () => {
      const o: Setup = { secrets: { team: [secret('ok', [TOKEN_URL])] } }
      setup(o)
      const { client } = renderApp(<ProvidersPage />, { route: '/providers' })
      const user = userEvent.setup()
      await openConfigure(user)
      await addSecretRow(user, 'client_secret')
      await user.click((await openPicker(user))[0])
      server.use(
        http.get('/api/gw/:gw/secrets', () =>
          HttpResponse.json({ error: 'x', code: 'PermissionDenied' }, { status: 403 }),
        ),
      )
      await act(() => client.refetchQueries({ queryKey: ['gw'] }))
      await screen.findByText(/You don't have permission|denied|access/i)
      expect(screen.getByRole('combobox', { name: 'Secret for material 1' })).toBeInTheDocument()
      expect(screen.getByRole('button', { name: 'Remove secret material 1' })).toBeInTheDocument()
    })

    it('offers no stale secrets and refuses a stale pick after the list fails', async () => {
      const seen = setup({ secrets: { team: [secret('ok', [TOKEN_URL])] } })
      const { client } = renderApp(<ProvidersPage />, { route: '/providers' })
      const user = userEvent.setup()
      await openConfigure(user)
      await addSecretRow(user, 'client_secret')
      await user.click((await openPicker(user))[0])
      server.use(
        http.get('/api/gw/:gw/secrets', () =>
          HttpResponse.json({ error: 'x', code: 'PermissionDenied' }, { status: 403 }),
        ),
      )
      await act(() => client.refetchQueries({ queryKey: ['gw'] }))
      await screen.findByText(/You don't have permission|denied|access/i)
      await user.click(screen.getByRole('combobox', { name: 'Secret for material 1' }))
      await new Promise((r) => setTimeout(r, 50))
      expect(screen.queryAllByRole('option')).toHaveLength(0)
      await user.keyboard('{Escape}')
      await user.click(screen.getByRole('button', { name: 'Save' }))
      expect(
        await screen.findByText(
          'The secret list could not be loaded, so ok cannot be checked. Remove this row or try again later.',
        ),
      ).toBeInTheDocument()
      expect(seen.configures).toHaveLength(0)
    })

    it('treats compatibility as unknown after the profile refetch fails', async () => {
      const seen = setup({
        profile: { tokenUrl: TOKEN_URL },
        secrets: { team: [secret('other', ['https://other.example.test/token'])] },
      })
      const { client } = renderApp(<ProvidersPage />, { route: '/providers' })
      const user = userEvent.setup()
      await openConfigure(user)
      await addSecretRow(user, 'client_secret')
      await screen.findByText(new RegExp(`disabled unless they allow ${TOKEN_URL}`))
      server.use(
        http.post('/api/gw/:gw/call/GetProviderProfile', () =>
          HttpResponse.json({ error: 'x', code: 'PermissionDenied' }, { status: 403 }),
        ),
      )
      await act(() => client.refetchQueries({ queryKey: ['gw'] }))
      await waitFor(() => expect(screen.queryByText(/disabled unless they allow/)).toBeNull())
      const options = await openPicker(user)
      expect(optionNames(options)).toEqual(['other'])
      expect(options[0]).not.toHaveAttribute('aria-disabled', 'true')
      await user.click(options[0])
      await user.click(screen.getByRole('button', { name: 'Save' }))
      await waitFor(() => expect(seen.configures).toHaveLength(1))
      expect(seen.configures[0]).toMatchObject({ material_secrets: { client_secret: 'other' } })
    })

    it('never uses a cached profile for a provider whose profile query is disabled', async () => {
      // "team/gh" loads the team-scoped profile; "other/gh" names the team
      // scope too, an invalid cross-workspace reference: its query is disabled.
      setup({
        providers: [provider('team'), provider('other', 'team')],
        profile: { tokenUrl: TOKEN_URL },
        secrets: {
          team: [secret('ok', [TOKEN_URL])],
          other: [secret('x', ['https://x.example.test/token'])],
        },
      })
      renderApp(<ProvidersPage />, { route: '/providers' })
      act(() => usePreferences.setState({ workspace: ALL_WORKSPACES }))
      const user = userEvent.setup()
      await openConfigure(user, 0)
      await addSecretRow(user, 'client_secret')
      await screen.findByText(new RegExp(`disabled unless they allow ${TOKEN_URL}`))
      await user.keyboard('{Escape}')
      await waitFor(() =>
        expect(screen.queryByRole('dialog', { name: 'Configure credential refresh' })).toBeNull(),
      )
      await user.keyboard('{Escape}')
      await waitFor(() =>
        expect(screen.queryByRole('dialog', { name: /Credential refresh/ })).toBeNull(),
      )
      await openConfigure(user, 1)
      await addSecretRow(user, 'client_secret')
      const options = await openPicker(user)
      expect(optionNames(options)).toEqual(['x'])
      expect(options[0]).not.toHaveAttribute('aria-disabled', 'true')
      expect(screen.queryByText(/disabled unless they allow/)).toBeNull()
    })

    it('still lets the gateway decide when compatibility is unknown', async () => {
      const seen = setup({ secrets: { team: [secret('other', ['https://o.test/t'])] } })
      renderApp(<ProvidersPage />, { route: '/providers' })
      const user = userEvent.setup()
      await openConfigure(user)
      await addSecretRow(user, 'client_secret')
      await user.click((await openPicker(user))[0])
      await user.click(screen.getByRole('button', { name: 'Save' }))
      await waitFor(() => expect(seen.configures).toHaveLength(1))
      expect(seen.configures[0]).toMatchObject({ material_secrets: { client_secret: 'other' } })
    })
  })

  for (const [code, status, text, secretText] of [
    [
      'InvalidArgument',
      400,
      INVALID_SENTENCE,
      'The gateway rejected the input. Check the name, description (max 1024 bytes), labels, value (max 8192 bytes) and endpoints.',
    ],
    [
      'Aborted',
      409,
      'This changed since it was loaded. Reload it and try again.',
      'This secret changed since you opened it. Close and reopen to edit the latest version.',
    ],
  ] as const) {
    it(`shows refresh text, not secret-write text, on ${code}`, async () => {
      setup({
        configure: () =>
          HttpResponse.json(
            {
              error: code === 'Aborted' ? SANITIZED_ERROR.conflict : SANITIZED_ERROR.invalid,
              code,
            },
            { status },
          ),
      })
      renderApp(<ProvidersPage />, { route: '/providers' })
      const user = userEvent.setup()
      await openConfigure(user)
      await user.click(screen.getByRole('button', { name: /Add material/ }))
      await user.type(screen.getByPlaceholderText('name'), 'refresh_token')
      await user.type(screen.getByPlaceholderText('value'), 'abc')
      await user.click(screen.getByRole('button', { name: 'Save' }))
      expect(await screen.findByText(text)).toBeInTheDocument()
      expect(screen.queryByText(secretText)).toBeNull()
    })
  }
})
