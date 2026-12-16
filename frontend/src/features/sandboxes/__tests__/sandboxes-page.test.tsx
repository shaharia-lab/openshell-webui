import { screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { toast } from 'sonner'
import { afterEach, describe, expect, it } from 'vitest'

import SandboxesPage from '../sandboxes-page'
import type { CreateSandboxRequest, UpdateConfigRequest } from '@/gen/openshell'
import { renderApp } from '@/test/render'
import { server, setSession } from '@/test/server'

const sandbox = (name: string, phase: string) => ({
  metadata: { id: name, name, workspace: 'default', created_time: '2026-01-01T00:00:00Z' },
  spec: { template: { image: 'ubuntu:24.04' }, providers: ['github'] },
  status: { phase, current_policy_version: 3 },
})

/** Clicks "New sandbox" once the session has loaded and enabled it. */
async function openCreate(user: ReturnType<typeof userEvent.setup>) {
  await waitFor(() => expect(screen.getByRole('button', { name: /New sandbox/ })).toBeEnabled())
  await user.click(screen.getByRole('button', { name: /New sandbox/ }))
}

const detailRoute = [{ path: '/sandboxes/:workspace/:name', element: <p>detail page</p> }]

describe('SandboxesPage', () => {
  it('lists sandboxes with their phase', async () => {
    server.use(
      http.get('/api/gw/:gw/sandboxes', () =>
        HttpResponse.json({
          sandboxes: [
            sandbox('web', 'SANDBOX_PHASE_READY'),
            sandbox('job', 'SANDBOX_PHASE_STOPPED'),
          ],
        }),
      ),
    )
    renderApp(<SandboxesPage />, { route: '/sandboxes' })
    expect(await screen.findByRole('link', { name: 'web' })).toHaveAttribute(
      'href',
      '/sandboxes/default/web',
    )
    expect(screen.getByText('Ready')).toBeInTheDocument()
    expect(screen.getByText('Stopped')).toBeInTheDocument()
    expect(screen.getAllByText('v3')).toHaveLength(2)
  })

  it('shows an empty state, with creation disabled in read-only mode', async () => {
    setSession({ read_only: true })
    renderApp(<SandboxesPage />, { route: '/sandboxes' })
    expect(await screen.findByText('No sandboxes yet')).toBeInTheDocument()
    await waitFor(() => expect(screen.getByRole('button', { name: /New sandbox/ })).toBeDisabled())
  })

  it('shows the error and offers a retry when the gateway fails', async () => {
    server.use(
      http.get('/api/gw/:gw/sandboxes', () =>
        HttpResponse.json(
          { error: 'permission denied', code: 'PermissionDenied' },
          { status: 403 },
        ),
      ),
    )
    renderApp(<SandboxesPage />, { route: '/sandboxes' })
    expect(await screen.findByText('permission denied')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: /Retry/ })).toBeInTheDocument()
  })
})

describe('Create sandbox', () => {
  it('creates the sandbox, then merges the network rules into the default policy', async () => {
    const calls: Record<string, unknown> = {}
    server.use(
      http.post('/api/gw/:gw/call/:method', async ({ request, params }) => {
        calls[params.method as string] = await request.json()
        return HttpResponse.json(params.method === 'UpdateConfig' ? { version: 2 } : {})
      }),
    )
    const { router } = renderApp(<SandboxesPage />, { route: '/sandboxes', routes: detailRoute })
    const user = userEvent.setup()

    await openCreate(user)
    await user.click(await screen.findByRole('button', { name: 'Create sandbox' }))
    expect(await screen.findByText('Enter a name.')).toBeInTheDocument()

    await user.type(screen.getByLabelText('Name'), 'agent-1')
    await user.click(screen.getByRole('button', { name: /Network access/ }))
    await user.type(screen.getByLabelText('Binary path'), '/usr/bin/curl')
    await user.type(screen.getByLabelText('Host and port'), 'api.github.com:443')
    await user.click(screen.getByRole('button', { name: 'Create sandbox' }))

    await waitFor(() => expect(router.state.location.pathname).toBe('/sandboxes/default/agent-1'))
    const create = calls.CreateSandbox as CreateSandboxRequest
    expect(create.name).toBe('agent-1')
    expect(create.spec?.policy).toBeUndefined()
    const update = calls.UpdateConfig as UpdateConfigRequest
    expect(update.sandbox).toBe('agent-1')
    expect(update.merge_operations).toEqual([
      {
        add_rule: {
          rule_name: 'allow_api_github_com_443',
          rule: {
            name: 'allow_api_github_com_443',
            endpoints: [
              {
                host: 'api.github.com',
                port: 443,
                protocol: 'rest',
                access: 'NETWORK_ACCESS_PRESET_READ_WRITE',
                enforcement: 'NETWORK_ENFORCEMENT_MODE_ENFORCE',
              },
            ],
            binaries: [{ path: '/usr/bin/curl' }],
          },
        },
      },
    ])
  })

  it('shows a gateway error inside the dialog and keeps the input', async () => {
    server.use(
      http.post('/api/gw/:gw/call/CreateSandbox', () =>
        HttpResponse.json(
          { error: 'sandbox agent-1 already exists', code: 'AlreadyExists' },
          { status: 409 },
        ),
      ),
    )
    renderApp(<SandboxesPage />, { route: '/sandboxes', routes: detailRoute })
    const user = userEvent.setup()
    await openCreate(user)
    await user.type(await screen.findByLabelText('Name'), 'agent-1')
    await user.click(screen.getByRole('button', { name: 'Create sandbox' }))
    expect(await screen.findByText('sandbox agent-1 already exists')).toBeInTheDocument()
    expect(screen.getByLabelText('Name')).toHaveValue('agent-1')
  })
})

describe('Sandbox lifecycle from the list', () => {
  afterEach(() => {
    toast.dismiss()
  })

  it('bulk start re-checks each sandbox and reports suspended ones', async () => {
    const calls: unknown[] = []
    const fresh: Record<string, string> = {
      web: 'SANDBOX_PHASE_STOPPED',
      held: 'SANDBOX_PHASE_SUSPENDED',
    }
    server.use(
      http.get('/api/gw/:gw/sandboxes', () =>
        HttpResponse.json({
          sandboxes: [
            sandbox('web', 'SANDBOX_PHASE_STOPPED'),
            sandbox('held', 'SANDBOX_PHASE_STOPPED'),
          ],
        }),
      ),
      http.get('/api/gw/:gw/sandboxes/:name', ({ params }) =>
        HttpResponse.json({
          sandbox: sandbox(params.name as string, fresh[params.name as string]),
        }),
      ),
      http.post('/api/gw/:gw/call/StartSandbox', async ({ request }) => {
        calls.push(await request.json())
        return HttpResponse.json({})
      }),
    )
    renderApp(<SandboxesPage />, { route: '/sandboxes' })
    const user = userEvent.setup()
    await user.click(await screen.findByRole('checkbox', { name: 'Select web' }))
    await user.click(screen.getByRole('checkbox', { name: 'Select held' }))
    await waitFor(() => expect(screen.getByRole('button', { name: /Start/ })).toBeEnabled())
    await user.click(screen.getByRole('button', { name: /Start/ }))
    expect(
      await screen.findByText(
        'Skipped 1 suspended sandbox: held. Use Resume or start it on its own page.',
      ),
    ).toBeInTheDocument()
    expect(calls).toEqual([{ name: 'web' }])
  })

  it('bulk_start_starts_each_sandbox_right_after_its_check', async () => {
    const calls: unknown[] = []
    let releaseSlow: () => void = () => {}
    const slow = new Promise<void>((r) => (releaseSlow = r))
    server.use(
      http.get('/api/gw/:gw/sandboxes', () =>
        HttpResponse.json({
          sandboxes: [
            sandbox('fast', 'SANDBOX_PHASE_STOPPED'),
            sandbox('slow', 'SANDBOX_PHASE_STOPPED'),
          ],
        }),
      ),
      http.get('/api/gw/:gw/sandboxes/:name', async ({ params }) => {
        if (params.name === 'slow') await slow
        return HttpResponse.json({
          sandbox: sandbox(params.name as string, 'SANDBOX_PHASE_STOPPED'),
        })
      }),
      http.post('/api/gw/:gw/call/StartSandbox', async ({ request }) => {
        calls.push(await request.json())
        return HttpResponse.json({})
      }),
    )
    renderApp(<SandboxesPage />, { route: '/sandboxes' })
    const user = userEvent.setup()
    await user.click(await screen.findByRole('checkbox', { name: 'Select fast' }))
    await user.click(screen.getByRole('checkbox', { name: 'Select slow' }))
    await waitFor(() => expect(screen.getByRole('button', { name: /Start/ })).toBeEnabled())
    await user.click(screen.getByRole('button', { name: /Start/ }))
    // fast is started while slow's check is still running.
    await waitFor(() => expect(calls).toEqual([{ name: 'fast' }]))
    releaseSlow()
    await waitFor(() => expect(calls).toEqual([{ name: 'fast' }, { name: 'slow' }]))
    expect(await screen.findByText('Starting 2 sandboxes.')).toBeInTheDocument()
  })

  it('the row menu offers Resume on a suspended sandbox and Suspend on a ready one', async () => {
    server.use(
      http.get('/api/gw/:gw/sandboxes', () =>
        HttpResponse.json({
          sandboxes: [
            sandbox('web', 'SANDBOX_PHASE_READY'),
            sandbox('held', 'SANDBOX_PHASE_SUSPENDED'),
          ],
        }),
      ),
    )
    renderApp(<SandboxesPage />, { route: '/sandboxes' })
    const user = userEvent.setup()
    await user.click(await screen.findByRole('button', { name: 'Actions for held' }))
    expect(await screen.findByRole('menuitem', { name: /Resume/ })).toBeInTheDocument()
    expect(screen.getByRole('menuitem', { name: /Start/ })).toBeInTheDocument()
    expect(screen.queryByRole('menuitem', { name: /Suspend/ })).toBeNull()
    await user.keyboard('{Escape}')
    await user.click(screen.getByRole('button', { name: 'Actions for web' }))
    expect(await screen.findByRole('menuitem', { name: /Suspend/ })).toBeInTheDocument()
    expect(screen.getByRole('menuitem', { name: /Stop/ })).toBeInTheDocument()
    expect(screen.queryByRole('menuitem', { name: /Resume/ })).toBeNull()
  })
})
