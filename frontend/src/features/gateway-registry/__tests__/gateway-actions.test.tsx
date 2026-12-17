import { screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { describe, expect, it } from 'vitest'

import { useGatewayActions } from '../gateway-actions'
import type { Gateway } from '@/api/types'
import { GatewaySwitcher } from '@/components/layout/gateway-switcher'
import { SidebarProvider } from '@/components/ui/sidebar'
import { GatewaysTable } from '@/features/overview/gateways-table'
import { useEnsureGateway } from '@/hooks/use-scope'
import { usePreferences } from '@/lib/preferences'
import { renderApp } from '@/test/render'
import { GW, gateway, server, setSession } from '@/test/server'

const other: Gateway = { ...gateway, name: 'b', active: false, endpoint: 'https://gw-b.test' }

/** A registry of `list`; DELETE removes from it. Returns the deleted names. */
function registry(list: Gateway[]) {
  const deleted: string[] = []
  const defaults: string[] = []
  server.use(
    http.get('/api/gateways', () =>
      HttpResponse.json(list.filter((g) => !deleted.includes(g.name))),
    ),
    http.delete('/api/gateways/:name', ({ params }) => {
      deleted.push(String(params.name))
      return new HttpResponse(null, { status: 204 })
    }),
    http.post('/api/gateways/:name/default', ({ params }) => {
      defaults.push(String(params.name))
      return HttpResponse.json({ active: params.name })
    }),
  )
  return { deleted, defaults }
}

function Actions({ g }: { g: Gateway }) {
  useEnsureGateway()
  const actions = useGatewayActions()
  return (
    <>
      <button type="button" onClick={() => actions.remove(g)}>
        remove it
      </button>
      <button type="button" onClick={() => actions.setDefault(g)}>
        default it
      </button>
      {actions.dialog}
    </>
  )
}

async function confirmRemove(user: ReturnType<typeof userEvent.setup>, name: string) {
  await user.type(await screen.findByLabelText(/to confirm/), name)
  await user.click(screen.getByRole('button', { name: 'Remove' }))
}

describe('gateway actions', () => {
  it('remove confirms with the gateway name and calls DELETE', async () => {
    const seen = registry([gateway, other])
    renderApp(<Actions g={gateway} />)
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'remove it' }))
    expect(await screen.findByText(`Remove gateway "${GW}"?`)).toBeInTheDocument()
    expect(screen.getByText(/The gateway service keeps running/)).toBeInTheDocument()
    expect(
      screen.getByText(new RegExp(`mTLS certificates are kept in gateways/${GW}/mtls/`)),
    ).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Remove' })).toBeDisabled()
    await confirmRemove(user, GW)
    await waitFor(() => expect(seen.deleted).toEqual([GW]))
  })

  it('removing the selected gateway falls back to another one', async () => {
    registry([gateway, other])
    renderApp(<Actions g={gateway} />)
    expect(usePreferences.getState().gateway).toBe(GW)
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'remove it' }))
    await confirmRemove(user, GW)
    await waitFor(() => expect(usePreferences.getState().gateway).toBe('b'))
  })

  it('set as CLI default posts and toasts', async () => {
    const seen = registry([gateway, other])
    renderApp(<Actions g={other} />)
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'default it' }))
    expect(await screen.findByText('"b" is now the CLI default')).toBeInTheDocument()
    expect(seen.defaults).toEqual(['b'])
  })

  it('read-only registry shows the remove command instead of a confirm', async () => {
    setSession({ registry_writable: false })
    const seen = registry([gateway])
    renderApp(<Actions g={gateway} />)
    const user = userEvent.setup()
    await screen.findByRole('button', { name: 'remove it' })
    await waitFor(() => expect(screen.getByRole('button', { name: 'remove it' })).toBeEnabled())
    // The session must be loaded before the action decides.
    await new Promise((r) => setTimeout(r, 50))
    await user.click(screen.getByRole('button', { name: 'remove it' }))
    expect(await screen.findByText(`openshell gateway remove ${GW}`)).toBeInTheDocument()
    expect(screen.queryByLabelText(/to confirm/)).toBeNull()
    await user.keyboard('{Escape}')
    await user.click(screen.getByRole('button', { name: 'default it' }))
    expect(await screen.findByText(`openshell gateway select ${GW}`)).toBeInTheDocument()
    expect(seen.deleted).toEqual([])
    expect(seen.defaults).toEqual([])
  })

  it('the table offers set default and remove per row', async () => {
    const seen = registry([gateway, other])
    renderApp(<GatewaysTable />)
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Actions for b' }))
    // Opening the menu does not select the row.
    expect(usePreferences.getState().gateway).toBe(GW)
    await user.click(await screen.findByRole('menuitem', { name: 'Set as CLI default' }))
    await waitFor(() => expect(seen.defaults).toEqual(['b']))
    expect(usePreferences.getState().gateway).toBe(GW)
    // The CLI active gateway has no "Set as CLI default".
    await user.click(screen.getByRole('button', { name: `Actions for ${GW}` }))
    expect(await screen.findByRole('menuitem', { name: 'Remove…' })).toBeInTheDocument()
    expect(screen.queryByRole('menuitem', { name: 'Set as CLI default' })).toBeNull()
  })

  it('actions are disabled in read-only mode', async () => {
    setSession({ read_only: true })
    registry([gateway, other])
    renderApp(<GatewaysTable />)
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Actions for b' }))
    const remove = await screen.findByRole('menuitem', { name: 'Remove…' })
    expect(remove).toHaveAttribute('aria-disabled', 'true')
    expect(screen.getByRole('menuitem', { name: 'Set as CLI default' })).toHaveAttribute(
      'aria-disabled',
      'true',
    )
    expect(screen.getByText('The WebUI runs in read-only mode.')).toBeInTheDocument()
  })

  it('switcher offers Add gateway… when writable', async () => {
    registry([gateway])
    renderApp(
      <SidebarProvider>
        <GatewaySwitcher />
      </SidebarProvider>,
    )
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: /OpenShell WebUI/ }))
    await user.click(await screen.findByRole('menuitem', { name: 'Add gateway…' }))
    expect(await screen.findByRole('dialog', { name: 'Add gateway' })).toBeInTheDocument()
  })

  it('switcher keeps the CLI hint when the WebUI is read-only', async () => {
    setSession({ read_only: true })
    registry([gateway])
    renderApp(
      <SidebarProvider>
        <GatewaySwitcher />
      </SidebarProvider>,
    )
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: /OpenShell WebUI/ }))
    expect(await screen.findByText(/Add one with/)).toBeInTheDocument()
    expect(screen.queryByRole('menuitem', { name: 'Add gateway…' })).toBeNull()
  })
})
