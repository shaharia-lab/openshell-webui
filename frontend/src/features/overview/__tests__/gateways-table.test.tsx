import { fireEvent, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { describe, expect, it, vi } from 'vitest'

import { GatewaysTable } from '../gateways-table'
import type { Gateway } from '@/api/types'
import { usePreferences } from '@/lib/preferences'
import { renderApp } from '@/test/render'
import { gateway, GW, server, setSession } from '@/test/server'

const oidc = (name: string, oidc_token: Gateway['oidc_token']): Gateway => ({
  name,
  endpoint: `https://${name}.example.test`,
  auth_mode: 'oidc',
  oidc_issuer: 'https://idp.example.test',
  is_remote: true,
  active: false,
  local: false,
  oidc_token,
})

const row = (name: string) => screen.getByText(name).closest('tr')!

describe('GatewaysTable sign-in column', () => {
  it('shows Log in without a valid token and Log out with one', async () => {
    vi.spyOn(window, 'open').mockReturnValue(null)
    server.use(
      http.get('/api/gateways', () =>
        HttpResponse.json([
          gateway,
          oidc('corp', 'expired'),
          oidc('idp2', 'valid'),
          oidc('idp3', 'unreadable'),
          { ...gateway, name: 'plain', auth_mode: 'plaintext', active: false },
        ]),
      ),
    )
    renderApp(<GatewaysTable />)
    expect(await screen.findByRole('columnheader', { name: 'Sign-in' })).toBeInTheDocument()
    await waitFor(() =>
      expect(within(row('corp')).getByRole('button', { name: 'Log in' })).toBeInTheDocument(),
    )
    expect(within(row('corp')).getByText('Expired')).toBeInTheDocument()
    expect(within(row('idp2')).getByRole('button', { name: 'Log out' })).toBeInTheDocument()
    expect(within(row('idp3')).getByText('Unreadable')).toBeInTheDocument()
    expect(within(row('idp3')).getByRole('button', { name: 'Log in' })).toBeInTheDocument()
    expect(within(row('plain')).queryByRole('button', { name: /Log (in|out)/ })).toBeNull()
    expect(within(row(GW)).queryByRole('button', { name: /Log (in|out)/ })).toBeNull()

    await userEvent.click(within(row('corp')).getByRole('button', { name: 'Log in' }))
    expect(usePreferences.getState().gateway).toBe(GW)
  })

  it('a click on a disabled sign-in control does not select the row', async () => {
    setSession({ read_only: true })
    server.use(
      http.get('/api/gateways', () => HttpResponse.json([gateway, oidc('corp', 'missing')])),
    )
    renderApp(<GatewaysTable />)
    await waitFor(() =>
      expect(within(row('corp')).getByRole('button', { name: 'Log in' })).toBeDisabled(),
    )
    // A disabled button gets no pointer events; the click lands on its wrapper.
    fireEvent.click(within(row('corp')).getByRole('button', { name: 'Log in' }).parentElement!)
    expect(usePreferences.getState().gateway).toBe(GW)
    fireEvent.click(row('corp'))
    expect(usePreferences.getState().gateway).toBe('corp')
  })
})
