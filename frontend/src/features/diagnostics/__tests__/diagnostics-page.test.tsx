import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { delay, http, HttpResponse } from 'msw'
import { describe, expect, it } from 'vitest'

import DiagnosticsPage from '../diagnostics-page'
import type { Diagnostics } from '@/api/types'
import GatewayPage from '@/features/gateway/gateway-page'
import { renderApp } from '@/test/render'
import { server } from '@/test/server'

const report: Diagnostics = {
  docker: { available: true, version: '27.3.1' },
  gateways: [
    {
      name: 'fake',
      auth_mode: 'plaintext',
      health: 'ok',
      latency_ms: 12,
      oidc_token: null,
      login_prompt_required: false,
    },
    {
      name: 'hang',
      auth_mode: 'mtls',
      health: 'error',
      error: 'timed out',
      oidc_token: null,
      login_prompt_required: false,
    },
    {
      name: 'oidc-gw',
      auth_mode: 'oidc',
      health: 'ok',
      latency_ms: 3,
      oidc_token: { state: 'unreadable' },
      login_prompt_required: false,
    },
  ],
}

function serve(body: Diagnostics, wait = 0) {
  const seen = { calls: 0 }
  server.use(
    http.get('/api/diagnostics', async () => {
      seen.calls++
      if (wait) await delay(wait)
      return HttpResponse.json(body)
    }),
  )
  return seen
}

const rowOf = (name: string) => screen.getByRole('cell', { name }).closest('tr') as HTMLElement

describe('DiagnosticsPage', () => {
  it('shows docker and gateway rows from /api/diagnostics', async () => {
    serve(report)
    renderApp(<DiagnosticsPage />)
    expect(await screen.findByText('version 27.3.1')).toBeInTheDocument()
    expect(screen.getByText('(not set, using default socket)')).toBeInTheDocument()

    await screen.findByRole('cell', { name: 'fake' })
    expect(within(rowOf('fake')).getByText('ok')).toBeInTheDocument()
    expect(within(rowOf('fake')).getByText('12 ms')).toBeInTheDocument()
    expect(within(rowOf('hang')).getByText('timed out')).toBeInTheDocument()
    const oidc = within(rowOf('oidc-gw'))
    expect(oidc.getByText('Token file unreadable')).toBeInTheDocument()
    expect(oidc.getByText('Run `openshell gateway login oidc-gw`')).toBeInTheDocument()
    expect(within(rowOf('fake')).queryByText(/openshell gateway login/)).not.toBeInTheDocument()
  })

  it('shows every token state', async () => {
    const row = (name: string, oidc_token: Diagnostics['gateways'][number]['oidc_token']) => ({
      name,
      auth_mode: 'oidc',
      health: 'ok' as const,
      oidc_token,
      login_prompt_required: false,
    })
    serve({
      docker: { available: true },
      gateways: [
        row('g-missing', { state: 'missing' }),
        row('g-noat', { state: 'no_access_token' }),
        row('g-exp', { state: 'expired', expires_at: '2020-01-01T00:00:00Z' }),
        row('g-valid', { state: 'valid', expires_at: '2999-01-01T00:00:00Z' }),
        row('g-forever', { state: 'valid' }),
        { ...row('g-marker', { state: 'valid' }), login_prompt_required: true },
      ],
    })
    renderApp(<DiagnosticsPage />)
    await screen.findByRole('cell', { name: 'g-missing' })
    expect(within(rowOf('g-missing')).getByText('Missing')).toBeInTheDocument()
    expect(within(rowOf('g-noat')).getByText('No access token')).toBeInTheDocument()
    expect(within(rowOf('g-exp')).getByText('Expired')).toBeInTheDocument()
    expect(within(rowOf('g-valid')).getByText(/^Expires/)).toBeInTheDocument()
    expect(within(rowOf('g-valid')).queryByText(/gateway login/)).not.toBeInTheDocument()
    expect(within(rowOf('g-forever')).getByText('No expiry')).toBeInTheDocument()
    expect(within(rowOf('g-marker')).getByText(/gateway login g-marker/)).toBeInTheDocument()
  })

  it('shows the docker error text', async () => {
    serve({
      docker: { available: false, error: "docker CLI not found on the WebUI's PATH" },
      gateways: [],
    })
    renderApp(<DiagnosticsPage />)
    expect(await screen.findByText("docker CLI not found on the WebUI's PATH")).toBeInTheDocument()
  })

  it('Refresh refetches and is disabled while loading', async () => {
    const seen = serve(report, 150)
    renderApp(<DiagnosticsPage />)
    await screen.findByText('version 27.3.1')
    expect(seen.calls).toBe(1)
    const refresh = screen.getByRole('button', { name: /Refresh/ })
    expect(refresh).toBeEnabled()
    await userEvent.click(refresh)
    await waitFor(() => expect(refresh).toBeDisabled())
    await waitFor(() => expect(refresh).toBeEnabled())
    expect(seen.calls).toBe(2)
  })

  it('links to Diagnostics from the Gateway page', async () => {
    renderApp(<GatewayPage />, { route: '/gateway', path: '/gateway/:tab?' })
    const link = await screen.findByRole('link', { name: /Diagnostics/ })
    expect(link).toHaveAttribute('href', '/diagnostics')
  })
})
