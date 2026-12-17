import type { QueryClient } from '@tanstack/react-query'
import { screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { describe, expect, it } from 'vitest'

import { CredentialRefreshSheet } from '../credential-refresh-sheet'
import type { Provider } from '@/gen/datamodel'
import { renderApp } from '@/test/render'
import { GW, server } from '@/test/server'

const SENTINEL = 'SENTINEL-fake-material-7'
const provider: Provider = {
  metadata: { name: 'gh', workspace: 'default' },
  credentials: { GITHUB_TOKEN: 'redacted' },
}

/** Everything TanStack keeps: query keys, data and errors; mutation variables, data and errors. */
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

function serve(configure: () => Response) {
  const sent: string[] = []
  server.use(
    http.post('/api/gw/:gw/call/GetProviderRefreshStatus', () =>
      HttpResponse.json({ credentials: [] }),
    ),
    http.post('/api/gw/:gw/call/ConfigureProviderRefresh', async ({ request }) => {
      sent.push(await request.text())
      return configure()
    }),
  )
  return sent
}

async function submitMaterial() {
  const user = userEvent.setup()
  const open = () => screen.getByRole('button', { name: /Configure refresh/ })
  await waitFor(() => expect(open()).toBeEnabled())
  await user.click(open())
  await user.click(await screen.findByRole('button', { name: /Add material/ }))
  await user.type(screen.getByRole('textbox', { name: 'Key' }), 'refresh_token')
  await user.type(screen.getByLabelText('Value'), SENTINEL)
  await user.click(screen.getByRole('button', { name: 'Save' }))
}

describe('configure credential refresh', () => {
  it('keeps the material out of the query and mutation caches on success', async () => {
    const sent = serve(() => HttpResponse.json({}))
    const { client } = renderApp(
      <CredentialRefreshSheet gw={GW} provider={provider} onOpenChange={() => {}} />,
    )
    await submitMaterial()
    await waitFor(() => expect(sent).toHaveLength(1))
    expect(sent[0]).toContain(SENTINEL)
    expect(await screen.findByText('Refresh configured for GITHUB_TOKEN.')).toBeInTheDocument()
    await waitFor(() => expect(screen.queryByRole('button', { name: 'Save' })).toBeNull())
    expect(cacheText(client)).not.toContain(SENTINEL)
    expect(client.getMutationCache().getAll()).toHaveLength(0)
  })

  it('keeps the material out of the caches and the form on failure', async () => {
    const sent = serve(() =>
      HttpResponse.json({ error: 'request failed', code: 'Internal' }, { status: 500 }),
    )
    const { client } = renderApp(
      <CredentialRefreshSheet gw={GW} provider={provider} onOpenChange={() => {}} />,
    )
    await submitMaterial()
    await waitFor(() => expect(sent).toHaveLength(1))
    // The dialog stays open with a fixed error text; the value field is emptied.
    expect(await screen.findByRole('button', { name: 'Save' })).toBeEnabled()
    await waitFor(() => expect(screen.getByLabelText('Value')).toHaveValue(''))
    expect(screen.getByRole('textbox', { name: 'Key' })).toHaveValue('refresh_token')
    expect(cacheText(client)).not.toContain(SENTINEL)
    expect(client.getMutationCache().getAll()).toHaveLength(0)
  })
})
