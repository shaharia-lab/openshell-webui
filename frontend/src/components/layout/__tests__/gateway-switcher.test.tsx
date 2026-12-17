import { act, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { describe, expect, it, vi } from 'vitest'

import { GatewayStatus } from '../gateway-status'
import { GatewaySwitcher } from '../gateway-switcher'
import { SidebarProvider } from '@/components/ui/sidebar'
import { usePreferences } from '@/lib/preferences'
import { renderApp } from '@/test/render'
import { gateway, GW, server } from '@/test/server'

function serve(authMode: string) {
  server.use(
    http.get('/api/gateways', () =>
      HttpResponse.json([
        {
          ...gateway,
          auth_mode: authMode,
          oidc_token: authMode === 'oidc' ? 'missing' : undefined,
        },
      ]),
    ),
    http.get('/api/gw/:gw/health', () =>
      HttpResponse.json(
        { error: `no OIDC token; run \`openshell gateway login ${GW}\``, code: 'Unauthenticated' },
        { status: 401 },
      ),
    ),
  )
}

const renderBoth = () =>
  renderApp(
    <SidebarProvider>
      <GatewaySwitcher />
      <GatewayStatus />
    </SidebarProvider>,
  )

describe('GatewaySwitcher signed-out state', () => {
  it('offers Log in from the switcher when the selected OIDC gateway is signed out', async () => {
    serve('oidc')
    renderBoth()
    expect(await screen.findByText(`${GW} · signed out`)).toBeInTheDocument()
    expect(await screen.findByText('Signed out')).toBeInTheDocument()
    expect(screen.queryByText('Unreachable')).not.toBeInTheDocument()
    await userEvent.click(screen.getByText(`${GW} · signed out`))
    await userEvent.click(await screen.findByRole('menuitem', { name: `Log in to ${GW}…` }))
    const dialog = await screen.findByRole('dialog')
    expect(dialog).toHaveTextContent(`Log in to ${GW}`)
    expect(await screen.findByRole('button', { name: 'Log in' })).toBeInTheDocument()
  })

  it('keeps Unreachable for a non-OIDC gateway', async () => {
    serve('mtls')
    renderBoth()
    expect(await screen.findByText('Unreachable')).toBeInTheDocument()
    expect(screen.getByText(`${GW} · remote`)).toBeInTheDocument()
    expect(screen.queryByText('Signed out')).not.toBeInTheDocument()
  })

  it('the login dialog starts fresh for another gateway', async () => {
    vi.spyOn(window, 'open').mockReturnValue(null)
    const other = {
      ...gateway,
      name: 'other',
      auth_mode: 'oidc',
      oidc_token: 'missing',
      active: false,
    }
    server.use(
      http.get('/api/gateways', () =>
        HttpResponse.json([{ ...gateway, auth_mode: 'oidc', oidc_token: 'missing' }, other]),
      ),
      http.get('/api/gw/:gw/health', () =>
        HttpResponse.json({ error: 'no OIDC token', code: 'Unauthenticated' }, { status: 401 }),
      ),
      http.post('/api/gateways/:name/login', () =>
        HttpResponse.json({ error: 'nope' }, { status: 502 }),
      ),
    )
    renderBoth()
    await userEvent.click(await screen.findByText(`${GW} · signed out`))
    await userEvent.click(await screen.findByRole('menuitem', { name: `Log in to ${GW}…` }))
    await userEvent.click(await screen.findByRole('button', { name: 'Log in' }))
    expect(await screen.findByRole('button', { name: 'Try again' })).toBeInTheDocument()
    act(() => usePreferences.getState().setGateway('other'))
    expect(await screen.findByText('Log in to other')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Try again' })).not.toBeInTheDocument()
    expect(screen.queryByText('Sign-in failed')).not.toBeInTheDocument()
  })
})
