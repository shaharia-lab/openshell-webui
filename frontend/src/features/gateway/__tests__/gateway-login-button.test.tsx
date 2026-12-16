import { act, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import {
  GatewayAuthActions,
  GatewayLoginButton,
  GatewayLogoutButton,
} from '../gateway-login-button'
import { POLL_MS } from '@/api/oauth'
import type { Gateway } from '@/api/types'
import { renderGatewayLogin } from '@/features/gateway-registry/login-slot'
import { renderApp } from '@/test/render'
import { server, setSession } from '@/test/server'

const corp: Gateway = {
  name: 'corp',
  endpoint: 'https://gw.example.test',
  auth_mode: 'oidc',
  oidc_issuer: 'https://idp.example.test',
  is_remote: true,
  active: false,
  local: false,
  oidc_token: 'missing',
}

let tab: { opener: unknown; location: { href: string }; close: ReturnType<typeof vi.fn> }

beforeEach(() => {
  tab = { opener: window, location: { href: '' }, close: vi.fn() }
  vi.spyOn(window, 'open').mockReturnValue(tab as unknown as Window)
})

afterEach(() => {
  vi.useRealTimers()
  vi.restoreAllMocks()
})

/** Serves the flow status from a list, one answer per poll (the last repeats). */
function serveFlow(answers: object[]) {
  let n = 0
  server.use(
    http.get('/api/oauth/flows/:id', () =>
      HttpResponse.json(answers[Math.min(n++, answers.length - 1)]),
    ),
  )
}

const poll = () => act(() => vi.advanceTimersByTimeAsync(POLL_MS))

describe('GatewayLoginButton', () => {
  it('starts the browser flow and stays disabled while completing', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true, toFake: ['setTimeout', 'clearTimeout', 'Date'] })
    const logins: string[] = []
    server.use(
      http.post('/api/gateways/:name/login', ({ params }) => {
        logins.push(String(params.name))
        return HttpResponse.json({
          flow_id: 'f1',
          authorize_url: 'http://127.0.0.1:9/authorize?state=s',
        })
      }),
    )
    serveFlow([{ status: 'pending' }, { status: 'completing' }, { status: 'succeeded' }])
    const { client } = renderApp(<GatewayLoginButton gateway={corp} />)
    const invalidate = vi.spyOn(client, 'invalidateQueries')
    const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime })
    await user.click(await screen.findByRole('button', { name: 'Log in' }))
    await waitFor(() => expect(tab.location.href).toBe('http://127.0.0.1:9/authorize?state=s'))
    expect(logins).toEqual(['corp'])
    expect(screen.getByRole('button', { name: 'Log in' })).toBeDisabled()
    await poll()
    await poll()
    expect(await screen.findByText('Finishing sign-in…')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Log in' })).toBeDisabled()
    expect(invalidate).not.toHaveBeenCalledWith({ queryKey: ['gateways'] })
    await poll()
    expect(await screen.findByText('Signed in.')).toBeInTheDocument()
    expect(invalidate).toHaveBeenCalledWith({ queryKey: ['gateways'] })
    expect(invalidate).toHaveBeenCalledWith({ queryKey: ['gw', 'corp'] })
  })

  it('offers Try again after a cancelled flow', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true, toFake: ['setTimeout', 'clearTimeout', 'Date'] })
    let posts = 0
    server.use(
      http.post('/api/gateways/:name/login', () => {
        posts++
        return HttpResponse.json({
          flow_id: 'f1',
          authorize_url: 'http://127.0.0.1:9/authorize?state=s',
        })
      }),
    )
    serveFlow([{ status: 'cancelled' }])
    renderApp(<GatewayLoginButton gateway={corp} />)
    const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime })
    await user.click(await screen.findByRole('button', { name: 'Log in' }))
    await poll()
    expect(
      await screen.findByText('Sign-in was cancelled (for example by a logout).'),
    ).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: 'Try again' }))
    await waitFor(() => expect(posts).toBe(2))
  })

  it('shows the CLI command when the registry is read-only or OAuth is off', async () => {
    setSession({ registry_writable: false })
    const { unmount } = renderApp(<GatewayLoginButton gateway={corp} />)
    expect(await screen.findByText('openshell gateway login corp')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Copy' })).toBeInTheDocument()
    expect(screen.getByText(/The CLI registry is read-only here/)).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Log in' })).not.toBeInTheDocument()
    unmount()

    setSession({ registry_writable: true, oauth_redirect_uri: null })
    renderApp(<GatewayLoginButton gateway={corp} />)
    expect(await screen.findByText('openshell gateway login corp')).toBeInTheDocument()
    expect(screen.queryByText(/The CLI registry is read-only here/)).not.toBeInTheDocument()
  })

  it('is disabled with the read-only reason in --read-only', async () => {
    setSession({ read_only: true })
    renderApp(<GatewayLoginButton gateway={corp} />)
    await waitFor(() => expect(screen.getByRole('button', { name: 'Log in' })).toBeDisabled())
  })

  it('renders nothing for an mTLS gateway', async () => {
    const { container } = renderApp(
      <div data-testid="host">
        <GatewayAuthActions gateway={{ ...corp, auth_mode: 'mtls', oidc_token: undefined }} />
      </div>,
    )
    await waitFor(() => expect(screen.getByTestId('host')).toBeInTheDocument())
    await act(() => new Promise((r) => setTimeout(r, 20)))
    expect(container.querySelector('button')).toBeNull()
  })
})

describe('GatewayLogoutButton', () => {
  it('logs out after confirmation', async () => {
    const logouts: string[] = []
    server.use(
      http.post('/api/gateways/:name/logout', ({ params }) => {
        logouts.push(String(params.name))
        return HttpResponse.json({})
      }),
    )
    const { client } = renderApp(<GatewayLogoutButton gateway={{ ...corp, oidc_token: 'valid' }} />)
    const invalidate = vi.spyOn(client, 'invalidateQueries')
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Log out' }))
    const dialog = await screen.findByRole('alertdialog')
    expect(dialog).toHaveTextContent('Log out of corp?')
    expect(dialog).toHaveTextContent(
      'Open terminals and port forwards keep running until they end.',
    )
    await user.click(screen.getAllByRole('button', { name: 'Log out' }).at(-1)!)
    await waitFor(() => expect(logouts).toEqual(['corp']))
    await waitFor(() => expect(invalidate).toHaveBeenCalledWith({ queryKey: ['gateways'] }))
    expect(invalidate).toHaveBeenCalledWith({ queryKey: ['gw', 'corp'] })
    expect(invalidate).toHaveBeenCalledWith({ queryKey: ['audit'] })
  })

  it('GatewayAuthActions picks Log out for a valid token and Log in otherwise', async () => {
    const { unmount } = renderApp(<GatewayAuthActions gateway={{ ...corp, oidc_token: 'valid' }} />)
    expect(await screen.findByRole('button', { name: 'Log out' })).toBeInTheDocument()
    unmount()
    renderApp(<GatewayAuthActions gateway={{ ...corp, oidc_token: 'expired' }} />)
    expect(await screen.findByRole('button', { name: 'Log in' })).toBeInTheDocument()
  })
})

describe('login slot', () => {
  it('the PR 8 login slot renders the login button', async () => {
    renderApp(<>{renderGatewayLogin?.(corp)}</>)
    expect(await screen.findByRole('button', { name: 'Log in' })).toBeInTheDocument()
  })
})
