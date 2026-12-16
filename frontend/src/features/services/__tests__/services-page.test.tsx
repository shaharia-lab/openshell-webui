import { act, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { afterEach, describe, expect, it, vi } from 'vitest'

import ServicesPage from '../services-page'
import { ROUTE_ERROR_TEXT } from '../route-stream'
import { usePreferences } from '@/lib/preferences'
import { FakeEventSource } from '@/test/event-source'
import { renderApp } from '@/test/render'
import { server } from '@/test/server'

const web = {
  workspace: 'default',
  sandbox: 'sb',
  name: 'web',
  hostname: 'web.apps.test',
  endpoint: { host: '10.0.0.5', port: 8443 },
  expires_at: '2100-01-01T00:00:00Z',
}
const unnamedRoute = {
  workspace: 'default',
  sandbox: 'sb',
  hostname: 'sb.apps.test',
  endpoint: { host: '10.0.0.5', port: 8443 },
  expires_at: '2100-01-01T00:00:00Z',
}

const serveRoutes = (routes: unknown[], revision = 'r1') =>
  server.use(
    http.get('/api/gw/:gw/service-routes', () =>
      HttpResponse.json({ snapshot: { revision, routes } }),
    ),
  )

const routesCard = () =>
  screen.getByRole('heading', { name: 'Routes' }).closest('[data-slot="card"]') as HTMLElement

const es = () => FakeEventSource.instances[0]

afterEach(() => {
  vi.useRealTimers()
})

describe('Routes section', () => {
  it('shows routes with endpoint copy and no browser links', async () => {
    serveRoutes([web, unnamedRoute])
    renderApp(<ServicesPage />, { route: '/services' })
    expect(await screen.findByText('web.apps.test')).toBeInTheDocument()
    expect(screen.getByRole('heading', { name: 'Routes' })).toBeInTheDocument()
    expect(screen.getAllByText('10.0.0.5:8443')).toHaveLength(2)
    expect(within(routesCard()).getByText('(unnamed)')).toBeInTheDocument()
    expect(screen.getByText('Fresh until')).toBeInTheDocument()
    expect(screen.getByText(/supervisor TLS endpoints, not browser URLs/i)).toBeInTheDocument()
    expect(screen.getByText(/does not mean .*healthy/i)).toBeInTheDocument()
    expect(screen.queryByRole('link', { name: /apps\.test|10\.0\.0\.5/ })).toBeNull()
    expect(within(routesCard()).getAllByRole('link', { name: 'sb' })[0]).toHaveAttribute(
      'href',
      '/sandboxes/default/sb',
    )
  })

  it('hides Fresh until when no route has a refresh hint', async () => {
    serveRoutes([{ ...web, expires_at: undefined }])
    renderApp(<ServicesPage />, { route: '/services' })
    expect(await screen.findByText('web.apps.test')).toBeInTheDocument()
    expect(screen.queryByText('Fresh until')).toBeNull()
  })

  it('shows Live once the stream delivers a snapshot', async () => {
    serveRoutes([web])
    renderApp(<ServicesPage />, { route: '/services' })
    await screen.findByText('web.apps.test')
    expect(screen.queryByText('Live')).toBeNull()
    act(() => es().open())
    act(() => es().message({ snapshot: { revision: 'r1', routes: [web] } }))
    expect(await screen.findByText('Live')).toBeInTheDocument()
  })

  it('marks the list stale when the stream drops', async () => {
    serveRoutes([web])
    renderApp(<ServicesPage />, { route: '/services' })
    await screen.findByText('web.apps.test')
    act(() => es().open())
    act(() => es().message({ snapshot: { revision: 'r1', routes: [web] } }))
    await screen.findByText('Live')
    act(() => es().fail())
    expect(await screen.findByText(/Disconnected, data may be stale/)).toBeInTheDocument()
    expect(screen.getByText(/Last updated/)).toBeInTheDocument()
    expect(screen.queryByText('Live')).toBeNull()
    expect(routesCard()).toHaveAttribute('data-stale', 'true')
    expect(screen.getByText('web.apps.test')).toBeInTheDocument()
  })

  it('marks a route expired when its refresh hint has passed', async () => {
    serveRoutes([{ ...web, expires_at: '2000-01-01T00:00:00Z' }])
    renderApp(<ServicesPage />, { route: '/services' })
    expect(await screen.findByText('(expired)')).toBeInTheDocument()
  })

  it('expiry marks update on a timer while live', async () => {
    // Only the clock is faked: fetches, React Query and findBy keep real timers.
    vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval', 'Date'] })
    const route = () => ({ ...web, expires_at: new Date(Date.now() + 20_000).toISOString() })
    const soon = route()
    serveRoutes([soon])
    renderApp(<ServicesPage />, { route: '/services' })
    await screen.findByText('web.apps.test')
    act(() => es().open())
    act(() => es().message({ snapshot: { revision: 'r1', routes: [soon] } }))
    expect(await screen.findByText('Live')).toBeInTheDocument()
    expect(screen.queryByText('(expired)')).toBeNull()
    act(() => vi.advanceTimersByTime(25_000))
    expect(screen.getByText('(expired)')).toBeInTheDocument()
    expect(screen.getByText('Live')).toBeInTheDocument()
  })

  it('an older gateway shows a notice and the services table still works', async () => {
    server.use(
      http.get('/api/gw/:gw/service-routes', () =>
        HttpResponse.json({ error: 'x', code: 'Unimplemented' }, { status: 501 }),
      ),
      http.get('/api/gw/:gw/services', () =>
        HttpResponse.json({
          services: [
            {
              endpoint: {
                name: 'api',
                sandbox: 'sb',
                target_port: 8080,
                metadata: { workspace: 'default' },
              },
              url: 'http://api.example.test',
            },
          ],
        }),
      ),
    )
    renderApp(<ServicesPage />, { route: '/services' })
    expect(
      await screen.findByText('This gateway does not report service routes.'),
    ).toBeInTheDocument()
    expect(await screen.findByText('api')).toBeInTheDocument()
    expect(within(routesCard()).queryByRole('alert')).toBeNull()
    expect(FakeEventSource.instances).toHaveLength(0)
  })

  it('a permission error is shown in All-workspaces mode', async () => {
    server.use(
      http.get('/api/gw/:gw/service-routes', () =>
        HttpResponse.json(
          { error: 'detail-not-for-browser', code: 'PermissionDenied' },
          { status: 403 },
        ),
      ),
    )
    renderApp(<ServicesPage />, { route: '/services' })
    act(() => usePreferences.setState({ workspace: '*' }))
    expect(await screen.findByRole('heading', { name: 'Routes' })).toBeInTheDocument()
    const alert = await within(routesCard()).findByRole('alert')
    expect(alert).toHaveTextContent(ROUTE_ERROR_TEXT.denied)
    expect(screen.queryByText(/detail-not-for-browser/)).toBeNull()
  })

  it('an initial FailedPrecondition offers Retry, which shows the routes once the gateway is healthy', async () => {
    let healthy = false
    let fetches = 0
    server.use(
      http.get('/api/gw/:gw/service-routes', () => {
        fetches++
        return healthy
          ? HttpResponse.json({ snapshot: { revision: 'r1', routes: [web] } })
          : HttpResponse.json({ error: 'x', code: 'FailedPrecondition' }, { status: 400 })
      }),
    )
    const user = userEvent.setup()
    renderApp(<ServicesPage />, { route: '/services' })
    expect(await within(routesCard()).findByText(ROUTE_ERROR_TEXT.disabled)).toBeInTheDocument()
    expect(fetches).toBe(1)
    healthy = true
    await user.click(within(routesCard()).getByRole('button', { name: 'Retry' }))
    expect(await screen.findByText('web.apps.test')).toBeInTheDocument()
    expect(within(routesCard()).queryByText(ROUTE_ERROR_TEXT.disabled)).toBeNull()
    expect(within(routesCard()).queryByRole('button', { name: 'Retry' })).toBeNull()
    expect(fetches).toBe(2)
    expect(FakeEventSource.instances).toHaveLength(1)
  })

  it('an older gateway offers no Retry', async () => {
    server.use(
      http.get('/api/gw/:gw/service-routes', () =>
        HttpResponse.json({ error: 'x', code: 'Unimplemented' }, { status: 501 }),
      ),
    )
    renderApp(<ServicesPage />, { route: '/services' })
    expect(
      await screen.findByText('This gateway does not report service routes.'),
    ).toBeInTheDocument()
    expect(within(routesCard()).queryByRole('button', { name: 'Retry' })).toBeNull()
  })

  it('shows an empty state when there are no routes', async () => {
    renderApp(<ServicesPage />, { route: '/services' })
    expect(await screen.findByText('No routes')).toBeInTheDocument()
  })
})
