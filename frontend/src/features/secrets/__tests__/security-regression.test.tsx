/**
 * End-to-end leak checks (defense in depth): the backend here is broken on
 * purpose and echoes the value in its error text. Whatever the backend does,
 * no value may reach the DOM, the query or mutation caches, a toast,
 * localStorage or the URL, and the user sees only fixed text.
 */
import type { QueryClient } from '@tanstack/react-query'
import { act, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import type { createMemoryRouter } from 'react-router'
import { toast } from 'sonner'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { createSecretErrorText, secretErrorMessage } from '../errors'
import SecretsPage from '../secrets-page'
import { ApiError, safeErrorMessage } from '@/api/errors'
import ProvidersPage from '@/features/providers/providers-page'
import { refreshErrorMessage } from '@/features/providers/refresh-request'
import { renderApp } from '@/test/render'
import { server } from '@/test/server'

const VALUE = 'not-a-real-secret-leak-4b2d'

/** Unsanitized failures a broken backend could send. */
const FAILURES = [
  { status: 400, body: { error: `bad value ${VALUE}`, code: 'InvalidArgument' } },
  { status: 500, body: { error: `internal: ${VALUE}` } },
  { status: 409, body: { error: `conflict on ${VALUE}`, code: 'Aborted', reason: VALUE } },
]

const fixedText = (f: (typeof FAILURES)[number]) =>
  secretErrorMessage(new ApiError(f.body.error, f.status, f.body.code, f.body.reason))
/** CreateSecret has no version: its Aborted is "interrupted", not stale. */
const createText = (f: (typeof FAILURES)[number]) =>
  safeErrorMessage(
    new ApiError(f.body.error, f.status, f.body.code, f.body.reason),
    createSecretErrorText,
  )
/** ConfigureProviderRefresh shows refresh texts, not secret-write texts. */
const refreshText = (f: (typeof FAILURES)[number]) =>
  refreshErrorMessage(new ApiError(f.body.error, f.status, f.body.code, f.body.reason))

let calls: unknown[][]
beforeEach(() => {
  calls = []
  for (const kind of ['success', 'error', 'message', 'info', 'warning'] as const)
    vi.spyOn(toast, kind).mockImplementation((...args: unknown[]) => {
      calls.push(args)
      return 0
    })
})
afterEach(() => vi.restoreAllMocks())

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

function assertNoLeak(qc: QueryClient, router: ReturnType<typeof createMemoryRouter>) {
  expect(document.body.textContent).not.toContain(VALUE)
  expect(document.body.innerHTML).not.toContain(VALUE)
  expect(cacheText(qc)).not.toContain(VALUE)
  expect(JSON.stringify(calls)).not.toContain(VALUE)
  expect(JSON.stringify({ ...localStorage })).not.toContain(VALUE)
  expect(JSON.stringify(router.state.location)).not.toContain(VALUE)
}

function failWith(method: string, f: (typeof FAILURES)[number]) {
  const sent: string[] = []
  server.use(
    http.post(`/api/gw/:gw/call/${method}`, async ({ request }) => {
      sent.push(await request.text())
      return HttpResponse.json(f.body, { status: f.status })
    }),
  )
  return sent
}

type User = ReturnType<typeof userEvent.setup>

async function openCreate(user: User) {
  await waitFor(() => expect(screen.getByRole('button', { name: /New secret/ })).toBeEnabled())
  await user.click(screen.getByRole('button', { name: /New secret/ }))
  await screen.findByRole('dialog')
  await user.type(screen.getByLabelText('Name'), 'db')
  await user.click(screen.getByRole('radio', { name: /Reveal-only/ }))
}

describe('secret values never leak, even from a backend that echoes them', () => {
  for (const f of FAILURES) {
    describe(`HTTP ${f.status}`, () => {
      it('create secret (typed value)', async () => {
        server.use(http.get('/api/gw/:gw/secrets', () => HttpResponse.json({})))
        const sent = failWith('CreateSecret', f)
        const { client, router } = renderApp(<SecretsPage />, { route: '/secrets' })
        const user = userEvent.setup()
        await openCreate(user)
        await user.type(screen.getByLabelText('Secret value'), VALUE)
        await user.click(screen.getByRole('button', { name: 'Create secret' }))
        expect(await screen.findByText(createText(f))).toBeInTheDocument()
        expect(sent.join()).toContain(VALUE)
        assertNoLeak(client, router)
      })

      it('create secret (loaded file)', async () => {
        server.use(http.get('/api/gw/:gw/secrets', () => HttpResponse.json({})))
        const sent = failWith('CreateSecret', f)
        const { client, router } = renderApp(<SecretsPage />, { route: '/secrets' })
        const user = userEvent.setup()
        await openCreate(user)
        await user.upload(screen.getByLabelText('Secret file'), new File([`${VALUE}\n`], 'k.pem'))
        await screen.findByText(/Loaded k\.pem/)
        await user.click(screen.getByRole('button', { name: 'Create secret' }))
        expect(await screen.findByText(createText(f))).toBeInTheDocument()
        expect(sent.join()).toContain(VALUE)
        assertNoLeak(client, router)
      })

      it('replace value', async () => {
        server.use(
          http.get('/api/gw/:gw/secrets', () =>
            HttpResponse.json({ secrets: [{ metadata: { name: 'db' } }] }),
          ),
          http.get('/api/gw/:gw/secrets/:name', () =>
            HttpResponse.json({ secret: { metadata: { name: 'db', resource_version: '2' } } }),
          ),
        )
        const sent = failWith('UpdateSecret', f)
        const { client, router } = renderApp(<SecretsPage />, { route: '/secrets' })
        const user = userEvent.setup()
        await waitFor(() =>
          expect(screen.getByRole('button', { name: 'Replace value of db' })).toBeEnabled(),
        )
        await user.click(screen.getByRole('button', { name: 'Replace value of db' }))
        await user.type(await screen.findByLabelText('Secret value'), VALUE)
        await user.click(screen.getByRole('button', { name: 'Replace value' }))
        expect(await screen.findByText(fixedText(f))).toBeInTheDocument()
        expect(sent.join()).toContain(VALUE)
        assertNoLeak(client, router)
      })

      it('configure refresh with inline material', async () => {
        server.use(
          http.get('/api/gw/:gw/providers', () =>
            HttpResponse.json({
              providers: [
                {
                  metadata: { name: 'gh', workspace: 'default' },
                  type: 'github',
                  credentials: { TOKEN: '[redacted]' },
                },
              ],
            }),
          ),
          http.post('/api/gw/:gw/call/GetProviderRefreshStatus', () => HttpResponse.json({})),
          http.post('/api/gw/:gw/call/GetProviderProfile', () =>
            HttpResponse.json({ error: 'x', code: 'NotFound' }, { status: 404 }),
          ),
        )
        const sent = failWith('ConfigureProviderRefresh', f)
        const { client, router } = renderApp(<ProvidersPage />, { route: '/providers' })
        const user = userEvent.setup()
        await user.click(await screen.findByRole('button', { name: 'Actions for gh' }))
        await user.click(await screen.findByRole('menuitem', { name: /Credential refresh/ }))
        await waitFor(() =>
          expect(screen.getByRole('button', { name: /Configure refresh/ })).toBeEnabled(),
        )
        await user.click(screen.getByRole('button', { name: /Configure refresh/ }))
        await user.click(await screen.findByRole('button', { name: /Add material/ }))
        await user.type(screen.getByPlaceholderText('name'), 'client_secret')
        await user.type(screen.getByPlaceholderText('value'), VALUE)
        await user.click(screen.getByRole('button', { name: 'Save' }))
        expect(await screen.findByText(refreshText(f))).toBeInTheDocument()
        expect(sent.join()).toContain(VALUE)
        assertNoLeak(client, router)
        act(() => undefined)
      })
    })
  }
})
