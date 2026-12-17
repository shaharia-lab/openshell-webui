import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { describe, expect, it } from 'vitest'

import { PortForwardsCard } from '../port-forwards-card'
import { PortForwardsSection } from '../port-forwards-section'
import type { ForwardInfo } from '@/api/types'
import { renderApp } from '@/test/render'
import { GW, server, setSession } from '@/test/server'

const fwd = (over: Partial<ForwardInfo> = {}): ForwardInfo => ({
  id: 'f1',
  gw: GW,
  workspace: 'default',
  sandbox: 'sb',
  target: { kind: 'tcp', target_host: '127.0.0.1', target_port: 8080 },
  local_addr: '127.0.0.1:54321',
  created_at: '2026-12-16T00:00:00Z',
  connections: 0,
  ...over,
})

function serveList(list: ForwardInfo[]) {
  server.use(http.get('/api/forwards', () => HttpResponse.json(list)))
}

const card = () => <PortForwardsCard gw={GW} sandbox="sb" workspace="default" />

async function openDialog() {
  const user = userEvent.setup()
  // WriteButton re-renders once the session loads, so query again while waiting.
  const button = () => screen.getByRole('button', { name: /Forward port/ })
  await waitFor(() => expect(button()).toBeEnabled())
  await user.click(button())
  return { user, dialog: await screen.findByRole('dialog') }
}

describe('PortForwardsCard', () => {
  it("the card lists only this sandbox's forwards with a clickable local link", async () => {
    serveList([fwd(), fwd({ id: 'f2', sandbox: 'other', local_addr: '127.0.0.1:60000' })])
    renderApp(card())
    const link = await screen.findByRole('link', { name: '127.0.0.1:54321' })
    expect(link).toHaveAttribute('href', 'http://127.0.0.1:54321')
    expect(screen.queryByText('127.0.0.1:60000')).toBeNull()
  })

  it('the dialog posts kind tcp and omits an empty local port', async () => {
    serveList([])
    const bodies: unknown[] = []
    server.use(
      http.post('/api/gw/:gw/sandboxes/:name/forwards', async ({ request }) => {
        bodies.push(await request.json())
        return HttpResponse.json(fwd())
      }),
    )
    renderApp(card())
    const { user, dialog } = await openDialog()
    await user.type(within(dialog).getByLabelText('Port in the sandbox'), '8080')
    await user.click(within(dialog).getByRole('button', { name: 'Start' }))
    await waitFor(() => expect(bodies).toHaveLength(1))
    expect(bodies[0]).toEqual({ kind: 'tcp', target_host: '127.0.0.1', target_port: 8080 })
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
  })

  it('the dialog shows a 409 inline', async () => {
    serveList([])
    server.use(
      http.post('/api/gw/:gw/sandboxes/:name/forwards', () =>
        HttpResponse.json({ error: 'the local port is already in use' }, { status: 409 }),
      ),
    )
    renderApp(card())
    const { user, dialog } = await openDialog()
    await user.type(within(dialog).getByLabelText('Port in the sandbox'), '8080')
    await user.type(within(dialog).getByLabelText('Local port'), '5000')
    await user.click(within(dialog).getByRole('button', { name: 'Start' }))
    expect(await within(dialog).findByText('the local port is already in use')).toBeInTheDocument()
    expect(screen.getByRole('dialog')).toBeInTheDocument()
  })

  it('Stop sends DELETE for that forward', async () => {
    serveList([fwd()])
    const deleted: string[] = []
    server.use(
      http.delete('/api/forwards/:id', ({ params }) => {
        deleted.push(String(params.id))
        return HttpResponse.json({})
      }),
    )
    renderApp(card())
    const user = userEvent.setup()
    const stop = () => screen.getByRole('button', { name: 'Stop forward 127.0.0.1:54321' })
    await waitFor(() => expect(stop()).toBeEnabled())
    await user.click(stop())
    await waitFor(() => expect(deleted).toEqual(['f1']))
  })

  it('an ended forward shows its reason, plain-text address and Remove', async () => {
    serveList([
      fwd({ ended_at: '2026-12-16T00:01:00Z', last_error: 'the sandbox no longer exists' }),
    ])
    renderApp(card())
    expect(await screen.findByText('Ended')).toBeInTheDocument()
    expect(screen.getByText('the sandbox no longer exists')).toBeInTheDocument()
    expect(screen.getByText('127.0.0.1:54321')).toBeInTheDocument()
    expect(screen.queryByRole('link', { name: /54321/ })).toBeNull()
    expect(
      screen.getByRole('button', { name: 'Remove forward 127.0.0.1:54321' }),
    ).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /Stop forward/ })).toBeNull()
  })

  it('the dialog states the port has no authentication and where 127.0.0.1 is', async () => {
    serveList([])
    renderApp(card())
    const { dialog } = await openDialog()
    expect(
      within(dialog).getByText(
        'The forwarded port has no authentication of its own: any process on the machine running the WebUI can connect to it.',
      ),
    ).toBeInTheDocument()
    expect(
      within(dialog).getByText(
        '127.0.0.1 is the machine running the WebUI, which may not be the machine running this browser.',
      ),
    ).toBeInTheDocument()
  })

  it('read-only disables Forward port and Stop', async () => {
    setSession({ read_only: true })
    serveList([fwd()])
    const { client } = renderApp(card())
    // Before the session loads every WriteButton is disabled; wait for the real answer.
    await waitFor(() => expect(client.getQueryData(['session'])).toBeDefined())
    const stop = await screen.findByRole('button', { name: 'Stop forward 127.0.0.1:54321' })
    expect(stop).toBeDisabled()
    expect(screen.getByRole('button', { name: /Forward port/ })).toBeDisabled()
  })

  it('the card renders the forward-actions slot', async () => {
    serveList([])
    const { container } = renderApp(card())
    await screen.findByText('No port forwards.')
    expect(container.querySelector('[data-slot="forward-actions"]')).not.toBeNull()
  })
})

describe('PortForwardsSection', () => {
  it('the section lists forwards of every gateway', async () => {
    serveList([
      fwd(),
      fwd({ id: 'f2', gw: 'other-gw', sandbox: 'remote', local_addr: '127.0.0.1:60000' }),
    ])
    renderApp(<PortForwardsSection />)
    expect(await screen.findByRole('link', { name: 'sb' })).toHaveAttribute(
      'href',
      '/sandboxes/default/sb',
    )
    expect(screen.getByText('remote')).toBeInTheDocument()
    expect(screen.queryByRole('link', { name: 'remote' })).toBeNull()
    expect(screen.getByText(/other-gw/)).toBeInTheDocument()
  })
})
