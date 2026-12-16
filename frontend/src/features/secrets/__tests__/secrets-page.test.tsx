import type { QueryClient } from '@tanstack/react-query'
import { act, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { delay, http, HttpResponse } from 'msw'
import { toast } from 'sonner'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import SecretsPage from '../secrets-page'
import { SANITIZED_ERROR } from '@/api/errors'
import { qk } from '@/api/queries'
import { ALL_WORKSPACES } from '@/api/types'
import { usePreferences } from '@/lib/preferences'
import { renderApp } from '@/test/render'
import { GW, server, setSession } from '@/test/server'

const VALUE = 'not-a-real-secret-9c1e'
const ENDPOINT = 'https://auth.example.test/token'

const refreshSecret = {
  metadata: { name: 'db', resource_version: '3', labels: { team: 'a' } },
  description: 'Database',
  refresh_use: { allowed_endpoints: [ENDPOINT] },
  value_update_time: '2026-01-01T00:00:00Z',
}
const revealOnly = { metadata: { name: 'pem', resource_version: '1' } }

function listSecrets(secrets: object[] = [refreshSecret, revealOnly]) {
  const seen = { calls: 0 }
  server.use(
    http.get('/api/gw/:gw/secrets', () => {
      seen.calls++
      return HttpResponse.json({ secrets })
    }),
  )
  return seen
}

/** GetSecret returns `version` (after `wait` ms). */
function getSecret(version = '4', wait = 0) {
  server.use(
    http.get('/api/gw/:gw/secrets/:name', async ({ params }) => {
      if (wait) await delay(wait)
      return HttpResponse.json({
        secret: {
          ...refreshSecret,
          metadata: { ...refreshSecret.metadata, name: params.name, resource_version: version },
        },
      })
    }),
  )
}

function capture(
  method: string,
  respond: () => Response | Promise<Response> = () => HttpResponse.json({}),
) {
  const bodies: unknown[] = []
  server.use(
    http.post(`/api/gw/:gw/call/${method}`, async ({ request }) => {
      bodies.push(await request.json())
      return respond()
    }),
  )
  return bodies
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
      .map((m) => [m.state.variables, m.state.data, m.state.error?.message]),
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

const toastText = () => JSON.stringify([success.mock.calls, failure.mock.calls])

async function openCreate(user: ReturnType<typeof userEvent.setup>) {
  // WriteButton swaps its element once the session loads: query again.
  await waitFor(() => expect(screen.getByRole('button', { name: /New secret/ })).toBeEnabled())
  await user.click(screen.getByRole('button', { name: /New secret/ }))
  return screen.findByRole('dialog')
}

async function fillCreate(user: ReturnType<typeof userEvent.setup>, refresh = true) {
  await user.type(screen.getByLabelText('Name'), 'db')
  if (refresh) {
    await user.click(screen.getByRole('radio', { name: /Use for provider refresh/ }))
    await user.type(screen.getByLabelText('Endpoint 1'), ENDPOINT)
  } else {
    await user.click(screen.getByRole('radio', { name: /Reveal-only/ }))
  }
  await user.type(screen.getByLabelText('Secret value'), VALUE)
}

/** A file whose read finishes when `resolve` is called. */
function slowFile(text: string, name: string) {
  const file = new File([text], name)
  let resolve!: () => void
  const done = new Promise<void>((r) => (resolve = r))
  Object.defineProperty(file, 'arrayBuffer', {
    value: async () => {
      await done
      return new TextEncoder().encode(text).buffer
    },
  })
  return { file, resolve: () => act(async () => resolve()) }
}

const rowButton = async (label: string) => {
  await waitFor(() => expect(screen.getByRole('button', { name: label })).toBeEnabled())
  return screen.getByRole('button', { name: label })
}

describe('SecretsPage', () => {
  it('lists secrets with endpoints or reveal-only', async () => {
    listSecrets()
    renderApp(<SecretsPage />, { route: '/secrets' })
    expect(await screen.findByText('db')).toBeInTheDocument()
    expect(screen.getByText('pem')).toBeInTheDocument()
    expect(screen.getByText('Database')).toBeInTheDocument()
    expect(screen.getByText('team=a')).toBeInTheDocument()
    expect(screen.getByText('auth.example.test')).toHaveAttribute('title', ENDPOINT)
    expect(screen.getByText('Reveal-only')).toBeInTheDocument()
  })

  it('asks for one workspace and sends no request for all workspaces', async () => {
    const seen = listSecrets()
    renderApp(<SecretsPage />, { route: '/secrets' })
    act(() => usePreferences.setState({ workspace: ALL_WORKSPACES }))
    expect(
      await screen.findByText(
        'Secrets belong to one workspace. Pick a workspace in the top bar to see its secrets.',
      ),
    ).toBeInTheDocument()
    await new Promise((r) => setTimeout(r, 100))
    expect(seen.calls).toBe(0)
  })

  it('shows not supported and no access distinctly', async () => {
    server.use(
      http.get('/api/gw/:gw/secrets', () =>
        HttpResponse.json({ error: 'x', code: 'Unimplemented' }, { status: 501 }),
      ),
    )
    const first = renderApp(<SecretsPage />, { route: '/secrets' })
    expect(
      await screen.findByText('Workspace secrets are not supported by this gateway.'),
    ).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /Retry/ })).toBeNull()
    first.unmount()

    server.use(
      http.get('/api/gw/:gw/secrets', () =>
        HttpResponse.json({ error: 'x', code: 'PermissionDenied' }, { status: 403 }),
      ),
    )
    renderApp(<SecretsPage />, { route: '/secrets' })
    expect(
      await screen.findByText("You don't have access to workspace secrets in this workspace."),
    ).toBeInTheDocument()
    expect(screen.queryByText(/not supported/)).toBeNull()
    expect(screen.queryByRole('button', { name: /Retry/ })).toBeNull()
  })

  for (const [code, status, text] of [
    ['PermissionDenied', 403, "You don't have access to workspace secrets in this workspace."],
    ['Unimplemented', 501, 'Workspace secrets are not supported by this gateway.'],
  ] as const) {
    it(`hides cached secrets and closes dialogs after ${code} on refetch`, async () => {
      listSecrets([refreshSecret])
      getSecret('3')
      const { client } = renderApp(<SecretsPage />, { route: '/secrets' })
      const user = userEvent.setup()
      await user.click(await rowButton('Replace value of db'))
      await screen.findByRole('dialog')
      server.use(
        http.get('/api/gw/:gw/secrets', () => HttpResponse.json({ error: 'x', code }, { status })),
      )
      await act(() => client.refetchQueries({ queryKey: ['gw'] }))
      expect(await screen.findByText(text)).toBeInTheDocument()
      expect(screen.queryByText('db')).toBeNull()
      expect(screen.queryByRole('button', { name: 'Delete secret db' })).toBeNull()
      await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    })
  }

  it('disables writes in read-only mode', async () => {
    setSession({ read_only: true })
    listSecrets()
    renderApp(<SecretsPage />, { route: '/secrets' })
    await screen.findByText('db')
    await waitFor(() => expect(screen.getByRole('button', { name: /New secret/ })).toBeDisabled())
    for (const name of ['Edit details of db', 'Replace value of db', 'Delete secret db'])
      expect(screen.getByRole('button', { name })).toBeDisabled()
  })
})

describe('Create secret', () => {
  it('requires an explicit refresh-use choice', async () => {
    listSecrets([])
    renderApp(<SecretsPage />, { route: '/secrets' })
    const user = userEvent.setup()
    await openCreate(user)
    const refresh = screen.getByRole('radio', { name: /Use for provider refresh/ })
    const reveal = screen.getByRole('radio', { name: /Reveal-only/ })
    expect(refresh).not.toBeChecked()
    expect(reveal).not.toBeChecked()
    expect(screen.getByRole('button', { name: 'Create secret' })).toBeDisabled()
    await user.click(reveal)
    expect(screen.getByText(/cannot be used for provider refresh/)).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Create secret' })).toBeEnabled()
  })

  it('creates a refresh secret without keeping the value', async () => {
    listSecrets([])
    const bodies = capture('CreateSecret', () =>
      HttpResponse.json({ secret: { metadata: { name: 'db' } } }),
    )
    const { client } = renderApp(<SecretsPage />, { route: '/secrets' })
    const user = userEvent.setup()
    await openCreate(user)
    await fillCreate(user)
    await user.click(screen.getByRole('button', { name: 'Create secret' }))
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(bodies).toEqual([
      { name: 'db', value: VALUE, refresh_use: { allowed_endpoints: [ENDPOINT] } },
    ])
    expect(success).toHaveBeenCalledWith('Secret db created.')
    expect(screen.queryByDisplayValue(VALUE)).toBeNull()
    expect(cacheText(client)).not.toContain(VALUE)
    expect(toastText()).not.toContain(VALUE)
    expect(JSON.stringify({ ...localStorage })).not.toContain(VALUE)
  })

  it('creates a reveal-only secret without refresh_use', async () => {
    listSecrets([])
    const bodies = capture('CreateSecret')
    renderApp(<SecretsPage />, { route: '/secrets' })
    const user = userEvent.setup()
    await openCreate(user)
    await fillCreate(user, false)
    await user.type(screen.getByLabelText('Description'), 'Deploy key')
    await user.click(screen.getByRole('button', { name: 'Create secret' }))
    await waitFor(() => expect(bodies).toHaveLength(1))
    expect(bodies[0]).toEqual({ name: 'db', value: VALUE, description: 'Deploy key' })
  })

  it('refuses an empty value and invalid endpoints before sending', async () => {
    listSecrets([])
    const bodies = capture('CreateSecret')
    renderApp(<SecretsPage />, { route: '/secrets' })
    const user = userEvent.setup()
    await openCreate(user)
    await user.type(screen.getByLabelText('Name'), 'db')
    await user.click(screen.getByRole('radio', { name: /Use for provider refresh/ }))
    await user.type(screen.getByLabelText('Endpoint 1'), 'http://auth.example.test/t')
    await user.click(screen.getByRole('button', { name: 'Create secret' }))
    expect(await screen.findByText(/Use an https URL/)).toBeInTheDocument()
    await user.clear(screen.getByLabelText('Endpoint 1'))
    await user.type(screen.getByLabelText('Endpoint 1'), ENDPOINT)
    await user.click(screen.getByRole('button', { name: 'Create secret' }))
    expect(await screen.findByText('Enter a value.')).toBeInTheDocument()
    expect(bodies).toHaveLength(0)
  })

  it('clears the value and shows fixed text on failure', async () => {
    listSecrets([])
    capture('CreateSecret', () =>
      HttpResponse.json(
        { error: SANITIZED_ERROR.invalid, code: 'InvalidArgument' },
        { status: 400 },
      ),
    )
    renderApp(<SecretsPage />, { route: '/secrets' })
    const user = userEvent.setup()
    await openCreate(user)
    await fillCreate(user)
    await user.click(screen.getByRole('button', { name: 'Create secret' }))
    expect(
      await screen.findByText(/The gateway rejected the input\. Check the name/),
    ).toBeInTheDocument()
    expect((screen.getByLabelText('Secret value') as HTMLInputElement).value).toBe('')
    expect(failure).not.toHaveBeenCalled()
  })

  it('an interrupted create is not reported as a stale version', async () => {
    listSecrets([])
    const bodies = capture('CreateSecret', () =>
      HttpResponse.json({ error: SANITIZED_ERROR.conflict, code: 'Aborted' }, { status: 409 }),
    )
    renderApp(<SecretsPage />, { route: '/secrets' })
    const user = userEvent.setup()
    await openCreate(user)
    await fillCreate(user, false)
    await user.click(screen.getByRole('button', { name: 'Create secret' }))
    expect(
      await screen.findByText('Creating the secret was interrupted. Try again.'),
    ).toBeInTheDocument()
    expect(screen.queryByText(/This secret changed since you opened it/)).toBeNull()
    expect(bodies).toHaveLength(1)
  })

  it('submits once while pending', async () => {
    listSecrets([])
    const bodies = capture('CreateSecret', async () => {
      await delay(200)
      return HttpResponse.json({})
    })
    renderApp(<SecretsPage />, { route: '/secrets' })
    const user = userEvent.setup()
    await openCreate(user)
    await fillCreate(user)
    await user.dblClick(screen.getByRole('button', { name: 'Create secret' }))
    await user.keyboard('{Enter}')
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(bodies).toHaveLength(1)
  })

  it('disables submit while a file is being read', async () => {
    listSecrets([])
    const bodies = capture('CreateSecret')
    renderApp(<SecretsPage />, { route: '/secrets' })
    const user = userEvent.setup()
    await openCreate(user)
    await user.type(screen.getByLabelText('Name'), 'db')
    await user.click(screen.getByRole('radio', { name: /Reveal-only/ }))
    const slow = slowFile('line1\nline2\n', 'key.pem')
    await user.upload(screen.getByLabelText('Secret file'), slow.file)
    expect(screen.getByRole('button', { name: 'Create secret' })).toBeDisabled()
    await slow.resolve()
    expect(screen.getByRole('button', { name: 'Create secret' })).toBeEnabled()
    await user.click(screen.getByRole('button', { name: 'Create secret' }))
    await waitFor(() => expect(bodies).toHaveLength(1))
    expect(bodies[0]).toEqual({ name: 'db', value: 'line1\nline2\n' })
  })

  it('a failed file load blocks submit and never sends the typed value', async () => {
    listSecrets([])
    const bodies = capture('CreateSecret')
    renderApp(<SecretsPage />, { route: '/secrets' })
    const user = userEvent.setup()
    await openCreate(user)
    await fillCreate(user, false)
    await user.upload(
      screen.getByLabelText('Secret file'),
      new File([new Uint8Array([0xff, 0xfe])], 'bad.bin'),
    )
    expect(await screen.findByText('The file is not valid UTF-8 text.')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Create secret' })).toBeDisabled()
    await user.keyboard('{Enter}')
    expect(bodies).toHaveLength(0)
    await user.type(screen.getByLabelText('Secret value'), 'other-not-real')
    await user.click(screen.getByRole('button', { name: 'Create secret' }))
    await waitFor(() => expect(bodies).toHaveLength(1))
    expect(bodies[0]).toEqual({ name: 'db', value: 'other-not-real' })
  })

  it('drops a file read that finishes after the dialog closes', async () => {
    listSecrets([])
    const bodies = capture('CreateSecret')
    renderApp(<SecretsPage />, { route: '/secrets' })
    const user = userEvent.setup()
    await openCreate(user)
    const slow = slowFile('abc', 'a.pem')
    await user.upload(screen.getByLabelText('Secret file'), slow.file)
    await user.click(screen.getByRole('button', { name: 'Cancel' }))
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    await slow.resolve()
    await openCreate(user)
    expect(screen.queryByText(/Loaded/)).toBeNull()
    expect((screen.getByLabelText('Secret value') as HTMLInputElement).value).toBe('')
    expect(bodies).toHaveLength(0)
  })

  it('builds labels safely', async () => {
    listSecrets([])
    const bodies = capture('CreateSecret')
    renderApp(<SecretsPage />, { route: '/secrets' })
    const user = userEvent.setup()
    await openCreate(user)
    await fillCreate(user, false)
    await user.click(screen.getByRole('button', { name: /Add label/ }))
    const keys = screen.getAllByPlaceholderText('team')
    await user.type(keys[0], '__proto__')
    await user.type(screen.getAllByPlaceholderText('value')[0], 'x')
    await user.click(screen.getByRole('button', { name: 'Create secret' }))
    // "__proto__" is not a valid label key: refused in the form.
    expect(await screen.findByText(/__proto__ is not a valid label key/)).toBeInTheDocument()
    expect(bodies).toHaveLength(0)
    // "constructor" is valid and arrives as an own property.
    await user.clear(keys[0])
    await user.type(keys[0], 'constructor')
    await user.type(screen.getByLabelText('Secret value'), VALUE)
    await user.click(screen.getByRole('button', { name: 'Create secret' }))
    await waitFor(() => expect(bodies).toHaveLength(1))
    const labels = (bodies[0] as { labels: Record<string, string> }).labels
    expect(Object.hasOwn(labels, 'constructor')).toBe(true)
    expect(labels.constructor).toBe('x')
    expect(({} as Record<string, unknown>).x).toBeUndefined()
  })

  it('closes dialogs when the workspace changes', async () => {
    listSecrets([])
    const bodies = capture('CreateSecret')
    renderApp(<SecretsPage />, { route: '/secrets' })
    const user = userEvent.setup()
    await openCreate(user)
    await user.type(screen.getByLabelText('Secret value'), VALUE)
    act(() => usePreferences.setState({ workspace: 'other' }))
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(screen.queryByDisplayValue(VALUE)).toBeNull()
    expect(bodies).toHaveLength(0)
  })
})

describe('Edit, replace and delete', () => {
  it('edits only changed metadata with the version fetched at open', async () => {
    listSecrets([refreshSecret])
    getSecret('4', 200)
    const bodies = capture('UpdateSecret')
    const { client } = renderApp(<SecretsPage />, { route: '/secrets' })
    client.setQueryData(qk.gwRead(GW, 'secrets/db', { workspace: 'default' }), {
      secret: refreshSecret,
    })
    const user = userEvent.setup()
    await user.click(await rowButton('Edit details of db'))
    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getByLabelText('Loading')).toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: 'Save' })).toBeDisabled()
    const description = await within(dialog).findByLabelText('Description')
    expect(description).toHaveValue('Database')
    expect(within(dialog).getByText(ENDPOINT)).toBeInTheDocument()
    expect(
      within(dialog).getByText(/Set at creation; change with the OpenShell CLI/),
    ).toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: 'Save' })).toBeDisabled()
    await user.clear(description)
    await user.click(within(dialog).getByRole('button', { name: 'Save' }))
    await waitFor(() => expect(bodies).toHaveLength(1))
    expect(bodies[0]).toEqual({ name: 'db', description: '', expected_resource_version: '4' })
  })

  it('sends an emptied label set as present', async () => {
    listSecrets([refreshSecret])
    getSecret('4')
    const bodies = capture('UpdateSecret')
    renderApp(<SecretsPage />, { route: '/secrets' })
    const user = userEvent.setup()
    await user.click(await rowButton('Edit details of db'))
    const dialog = await screen.findByRole('dialog')
    await within(dialog).findByLabelText('Description')
    await user.click(within(dialog).getByRole('button', { name: /Remove/ }))
    await user.click(within(dialog).getByRole('button', { name: 'Save' }))
    await waitFor(() => expect(bodies).toHaveLength(1))
    expect(bodies[0]).toEqual({
      name: 'db',
      labels: { labels: {} },
      expected_resource_version: '4',
    })
  })

  it('shows the stale-version message', async () => {
    listSecrets([refreshSecret])
    getSecret('4')
    capture('UpdateSecret', () =>
      HttpResponse.json(
        { error: SANITIZED_ERROR.secretStale, code: 'FailedPrecondition' },
        { status: 400 },
      ),
    )
    renderApp(<SecretsPage />, { route: '/secrets' })
    const user = userEvent.setup()
    await user.click(await rowButton('Edit details of db'))
    const description = await screen.findByLabelText('Description')
    await user.type(description, ' v2')
    await user.click(screen.getByRole('button', { name: 'Save' }))
    expect(
      await screen.findByText(
        'This secret changed since you opened it. Close and reopen to edit the latest version.',
      ),
    ).toBeInTheDocument()
    expect(failure).not.toHaveBeenCalled()
  })

  it('replaces the value with the expected version', async () => {
    listSecrets([refreshSecret])
    getSecret('4', 100)
    const bodies = capture('UpdateSecret')
    const { client } = renderApp(<SecretsPage />, { route: '/secrets' })
    const user = userEvent.setup()
    await user.click(await rowButton('Replace value of db'))
    const dialog = await screen.findByRole('dialog')
    expect(
      within(dialog).getByText(
        'The old value is discarded. Providers that refresh from this secret use the new value from their next refresh.',
      ),
    ).toBeInTheDocument()
    await user.type(await within(dialog).findByLabelText('Secret value'), VALUE)
    await user.click(within(dialog).getByRole('button', { name: 'Replace value' }))
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(bodies).toEqual([{ name: 'db', value: VALUE, expected_resource_version: '4' }])
    expect(cacheText(client)).not.toContain(VALUE)
    expect(toastText()).not.toContain(VALUE)
  })

  it('a failed file load blocks Replace value and never sends the typed value', async () => {
    listSecrets([refreshSecret])
    getSecret('4')
    const bodies = capture('UpdateSecret')
    renderApp(<SecretsPage />, { route: '/secrets' })
    const user = userEvent.setup()
    await user.click(await rowButton('Replace value of db'))
    const dialog = await screen.findByRole('dialog')
    await user.type(await within(dialog).findByLabelText('Secret value'), VALUE)
    await user.upload(
      within(dialog).getByLabelText('Secret file'),
      new File(['a'.repeat(8193)], 'big.txt'),
    )
    expect(await within(dialog).findByText(/The file must be 1 to 8192 bytes/)).toBeInTheDocument()
    expect(within(dialog).getByRole('button', { name: 'Replace value' })).toBeDisabled()
    await user.keyboard('{Enter}')
    expect(bodies).toHaveLength(0)
    await user.type(within(dialog).getByLabelText('Secret value'), 'other-not-real')
    await user.click(within(dialog).getByRole('button', { name: 'Replace value' }))
    await waitFor(() => expect(bodies).toHaveLength(1))
    expect(bodies[0]).toEqual({
      name: 'db',
      value: 'other-not-real',
      expected_resource_version: '4',
    })
  })

  it('explains why a referenced secret cannot be deleted', async () => {
    listSecrets([refreshSecret])
    getSecret('3')
    capture('DeleteSecret', () =>
      HttpResponse.json(
        { error: SANITIZED_ERROR.secretInUse, code: 'FailedPrecondition' },
        { status: 400 },
      ),
    )
    renderApp(<SecretsPage />, { route: '/secrets' })
    const user = userEvent.setup()
    await user.click(await rowButton('Delete secret db'))
    const dialog = await screen.findByRole('alertdialog')
    expect(
      within(dialog).getByText('The secret and its value are deleted. This cannot be undone.'),
    ).toBeInTheDocument()
    expect(dialog.textContent).not.toMatch(/fail/i)
    await user.click(within(dialog).getByRole('button', { name: 'Delete secret' }))
    expect(
      await within(dialog).findByText(
        'This secret is used by a provider refresh configuration. Remove or replace those references before deleting it.',
      ),
    ).toBeInTheDocument()
    expect(failure).not.toHaveBeenCalled()
  })

  describe('delete checks the secret is still the one listed', () => {
    const listed = { ...refreshSecret, metadata: { ...refreshSecret.metadata, id: 'id-1' } }
    const fresh = (metadata: object) =>
      server.use(
        http.get('/api/gw/:gw/secrets/:name', () =>
          HttpResponse.json({
            secret: { ...listed, metadata: { ...listed.metadata, ...metadata } },
          }),
        ),
      )
    const CHANGED =
      'This secret was changed or recreated since the list was loaded. Check it and delete again.'

    it('deletes when id and version are unchanged', async () => {
      listSecrets([listed])
      fresh({})
      const bodies = capture('DeleteSecret')
      renderApp(<SecretsPage />, { route: '/secrets' })
      const user = userEvent.setup()
      await user.click(await rowButton('Delete secret db'))
      const dialog = await screen.findByRole('alertdialog')
      await user.click(within(dialog).getByRole('button', { name: 'Delete secret' }))
      await waitFor(() => expect(bodies).toHaveLength(1))
      expect(bodies[0]).toEqual({ name: 'db' })
    })

    for (const [what, metadata] of [
      ['recreated (new id)', { id: 'id-2' }],
      ['changed (new resource version)', { resource_version: '9' }],
    ] as const) {
      it(`refuses when the secret was ${what}`, async () => {
        listSecrets([listed])
        fresh(metadata)
        const bodies = capture('DeleteSecret')
        renderApp(<SecretsPage />, { route: '/secrets' })
        const user = userEvent.setup()
        await user.click(await rowButton('Delete secret db'))
        const dialog = await screen.findByRole('alertdialog')
        await user.click(within(dialog).getByRole('button', { name: 'Delete secret' }))
        expect(await within(dialog).findByText(CHANGED)).toBeInTheDocument()
        expect(bodies).toHaveLength(0)
      })
    }

    it('refuses when the fresh read fails', async () => {
      listSecrets([listed])
      server.use(
        http.get('/api/gw/:gw/secrets/:name', () =>
          HttpResponse.json({ error: 'x', code: 'NotFound' }, { status: 404 }),
        ),
      )
      const bodies = capture('DeleteSecret')
      renderApp(<SecretsPage />, { route: '/secrets' })
      const user = userEvent.setup()
      await user.click(await rowButton('Delete secret db'))
      const dialog = await screen.findByRole('alertdialog')
      await user.click(within(dialog).getByRole('button', { name: 'Delete secret' }))
      await waitFor(() =>
        expect(within(dialog).getByRole('button', { name: 'Delete secret' })).toBeEnabled(),
      )
      await new Promise((r) => setTimeout(r, 100))
      expect(bodies).toHaveLength(0)
      expect(screen.getByRole('alertdialog')).toBeInTheDocument()
    })
  })
})
