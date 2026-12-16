import { screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { describe, expect, it } from 'vitest'

import { AddGatewayDialog } from '../add-gateway-dialog'
import type { Gateway } from '@/api/types'
import { renderApp } from '@/test/render'
import { server, setSession } from '@/test/server'

const UNREACHABLE =
  'the gateway did not answer a health check; it was added anyway. Check that it is running and the endpoint is correct'

const added = (g: Partial<Gateway> = {}): Gateway => ({
  name: 'openshell',
  endpoint: 'http://127.0.0.1:8080',
  auth_mode: 'plaintext',
  is_remote: false,
  active: true,
  local: true,
  ...g,
})

function capture(response: object, status = 201) {
  const bodies: unknown[] = []
  server.use(
    http.post('/api/gateways', async ({ request }) => {
      bodies.push(await request.json())
      return HttpResponse.json(response, { status })
    }),
  )
  return bodies
}

function open(loginAction?: (g: Gateway) => React.ReactNode) {
  renderApp(<AddGatewayDialog open onOpenChange={() => {}} loginAction={loginAction} />)
  return userEvent.setup()
}

async function fill(user: ReturnType<typeof userEvent.setup>, label: string, value: string) {
  const input = await screen.findByLabelText(label)
  await user.clear(input)
  await user.type(input, value)
}

describe('AddGatewayDialog', () => {
  it('submits a plaintext gateway and shows the reachability warning', async () => {
    const bodies = capture({ gateway: added(), reachable: false, warning: UNREACHABLE })
    const user = open()
    await fill(user, 'Endpoint', 'http://127.0.0.1:8080')
    await user.click(screen.getByRole('radio', { name: /Plaintext/ }))
    await user.click(screen.getByRole('button', { name: 'Add gateway' }))
    expect(await screen.findByText(UNREACHABLE)).toBeInTheDocument()
    expect(screen.getByText(/Added openshell/)).toBeInTheDocument()
    expect(bodies).toEqual([
      { mode: 'plaintext', endpoint: 'http://127.0.0.1:8080', set_default: true },
    ])
  })

  it('shows the CLI command when the registry is read-only', async () => {
    setSession({ registry_writable: false })
    const bodies = capture({})
    const user = open()
    await screen.findByText(/The CLI registry is read-only here/)
    await fill(user, 'Endpoint', 'https://127.0.0.1:17670')
    await user.click(screen.getByRole('radio', { name: /mTLS/ }))
    expect(
      screen.getByText('openshell gateway add --local https://127.0.0.1:17670'),
    ).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Add gateway' })).toBeNull()
    expect(screen.getByRole('button', { name: 'Copy' })).toBeInTheDocument()
    expect(bodies).toEqual([])
  })

  it('read-only: no checkbox without effect, but a note that the command activates', async () => {
    setSession({ registry_writable: false })
    const user = open()
    await screen.findByText(/The CLI registry is read-only here/)
    await fill(user, 'Endpoint', 'http://127.0.0.1:8080')
    await user.click(screen.getByRole('radio', { name: /Plaintext/ }))
    expect(screen.queryByRole('checkbox')).toBeNull()
    expect(
      screen.getByText("This command also makes the gateway the CLI's active one."),
    ).toBeInTheDocument()
  })

  it('an unticked checkbox submits set_default: false', async () => {
    const bodies = capture({ gateway: added({ active: false }), reachable: true })
    const user = open()
    await fill(user, 'Endpoint', 'http://127.0.0.1:8080')
    await user.click(screen.getByRole('radio', { name: /Plaintext/ }))
    expect(screen.queryByText(/This command also makes/)).toBeNull()
    await user.click(screen.getByRole('checkbox', { name: "Make it the CLI's active gateway" }))
    await user.click(screen.getByRole('button', { name: 'Add gateway' }))
    await screen.findByText(/Added openshell/)
    expect(bodies).toEqual([
      { mode: 'plaintext', endpoint: 'http://127.0.0.1:8080', set_default: false },
    ])
  })

  it('read-only: a mode that does not fit the endpoint shows why instead of a command', async () => {
    setSession({ registry_writable: false })
    const user = open()
    await fill(user, 'Endpoint', 'https://gw.example.test')
    await user.click(screen.getByRole('radio', { name: /Plaintext/ }))
    expect(screen.getByText('plaintext gateways need an http:// endpoint')).toBeInTheDocument()
    expect(screen.queryByText(/^openshell gateway add/)).toBeNull()
    expect(screen.queryByRole('button', { name: 'Copy' })).toBeNull()
    await user.click(screen.getByRole('radio', { name: /mTLS/ }))
    expect(
      screen.getByText('openshell gateway add --local https://gw.example.test'),
    ).toBeInTheDocument()
  })

  it('oidc fields appear only in OIDC mode and the command includes them', async () => {
    setSession({ registry_writable: false })
    const user = open()
    await fill(user, 'Endpoint', 'gw.example.test')
    expect(screen.queryByLabelText('Issuer')).toBeNull()
    await user.click(screen.getByRole('radio', { name: /OIDC/ }))
    await fill(user, 'Issuer', 'https://idp.example.test/r')
    await fill(user, 'Scopes', 'a b')
    expect(
      screen.getByText(
        "openshell gateway add https://gw.example.test --oidc-issuer https://idp.example.test/r --oidc-scopes 'a b'",
      ),
    ).toBeInTheDocument()
    await user.click(screen.getByRole('radio', { name: /Plaintext/ }))
    expect(screen.queryByLabelText('Issuer')).toBeNull()
  })

  it('an added OIDC gateway renders the login slot when given', async () => {
    const gw = added({ name: 'gw.example.test', auth_mode: 'oidc', local: false })
    const bodies = capture({ gateway: gw, reachable: true })
    const user = open((g) => <button type="button">Log in to {g.name}</button>)
    await fill(user, 'Endpoint', 'https://gw.example.test')
    await user.click(screen.getByRole('radio', { name: /OIDC/ }))
    await fill(user, 'Issuer', 'https://idp.example.test')
    await user.click(screen.getByRole('button', { name: 'Add gateway' }))
    expect(await screen.findByRole('button', { name: 'Log in to gw.example.test' })).toBeVisible()
    expect(screen.queryByText('openshell gateway login gw.example.test')).toBeNull()
    expect(bodies[0]).toMatchObject({ mode: 'oidc', issuer: 'https://idp.example.test' })
  })

  it('without a login slot an OIDC gateway shows the CLI login command', async () => {
    const gw = added({ name: 'gw.example.test', auth_mode: 'oidc', local: false })
    capture({ gateway: gw, reachable: true, env_override: 'other' })
    const user = open()
    await fill(user, 'Endpoint', 'https://gw.example.test')
    await user.click(screen.getByRole('radio', { name: /OIDC/ }))
    await fill(user, 'Issuer', 'https://idp.example.test')
    await user.click(screen.getByRole('button', { name: 'Add gateway' }))
    expect(await screen.findByText('openshell gateway login gw.example.test')).toBeInTheDocument()
    expect(
      screen.getByText('OPENSHELL_GATEWAY=other overrides the CLI default.'),
    ).toBeInTheDocument()
  })

  it('a server error is shown inline, not as a toast', async () => {
    capture({ error: 'a gateway with this name already exists' }, 409)
    const user = open()
    await fill(user, 'Endpoint', 'http://127.0.0.1:8080')
    await user.click(screen.getByRole('radio', { name: /Plaintext/ }))
    await user.click(screen.getByRole('button', { name: 'Add gateway' }))
    const alert = await screen.findByText('a gateway with this name already exists')
    expect(alert.closest('[role="dialog"]')).not.toBeNull()
    await waitFor(() => expect(screen.getAllByText(/already exists/)).toHaveLength(1))
  })

  it('names the ssh and edge cases that need the CLI', async () => {
    open()
    expect(
      await screen.findByText(/ssh:\/\/ remote gateways and Cloudflare edge gateways/),
    ).toBeInTheDocument()
  })
})
