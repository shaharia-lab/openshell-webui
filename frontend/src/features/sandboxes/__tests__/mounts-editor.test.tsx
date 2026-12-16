import { act, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { describe, expect, it } from 'vitest'

import SandboxesPage from '../sandboxes-page'
import type { Gateway, HostDirEntry, HostDirListing } from '@/api/types'
import type { CreateSandboxRequest } from '@/gen/openshell'
import { usePreferences } from '@/lib/preferences'
import { qk } from '@/api/queries'
import { renderApp } from '@/test/render'
import { gateway, GW, server } from '@/test/server'

const ROOT = '/h/WS'

const dir = (name: string, over: Partial<HostDirEntry> = {}): HostDirEntry => ({
  name,
  path: `${ROOT}/${name}`,
  readable: true,
  symlink: false,
  hidden: false,
  ...over,
})

const listing = (path: string, entries: HostDirEntry[] = []): HostDirListing => ({
  path,
  parent: path === ROOT ? null : ROOT,
  entries,
  truncated: false,
})

const ROOT_ENTRIES = [
  dir('.cache', { hidden: true }),
  dir('docs'),
  dir('link', { symlink: true }),
  dir('locked', { readable: false }),
  dir('proj'),
  dir('src'),
]

const info = (driver: string, gpu = false) => ({
  compute_drivers: [
    {
      name: driver,
      capabilities: gpu
        ? { resource_capabilities: { gpu: { default_selection_supported: true } } }
        : {},
    },
  ],
})

const deferred = () => {
  let resolve!: () => void
  const promise = new Promise<void>((r) => (resolve = r))
  return { promise, resolve }
}

interface Setup {
  gateways?: Gateway[]
  roots?: { path: string; label: string }[]
  /** Driver per gateway name. */
  drivers?: Record<string, string>
  gpu?: boolean
  templates?: string[]
}

/** Calls the gateway received, by method. */
function setup({
  gateways = [{ ...gateway, local: true }],
  roots = [{ path: ROOT, label: '~/WS' }],
  drivers = { [GW]: 'vm' },
  gpu = false,
  templates = [],
}: Setup = {}) {
  const calls: Record<string, unknown> = {}
  server.use(
    http.get('/api/gateways', () => HttpResponse.json(gateways)),
    http.get('/api/local/mount-roots', () => HttpResponse.json({ roots })),
    http.get('/api/local/dirs', ({ request }) => {
      const path = new URL(request.url).searchParams.get('path') ?? ''
      return HttpResponse.json(listing(path, path === ROOT ? ROOT_ENTRIES : []))
    }),
    http.get('/api/gw/:gw/info', ({ params }) =>
      HttpResponse.json(info(drivers[params.gw as string] ?? 'vm', gpu)),
    ),
    http.get('/api/gw/:gw/templates', () =>
      HttpResponse.json({
        templates: templates.map((name) => ({ metadata: { name }, spec: {} })),
      }),
    ),
    http.post('/api/gw/:gw/call/:method', async ({ request, params }) => {
      calls[params.method as string] = await request.json()
      return HttpResponse.json({})
    }),
  )
  return calls
}

type User = ReturnType<typeof userEvent.setup>

async function openCreate(user: User) {
  await waitFor(() => expect(screen.getByRole('button', { name: /New sandbox/ })).toBeEnabled())
  await user.click(screen.getByRole('button', { name: /New sandbox/ }))
  await screen.findByLabelText('Name')
}

const mountsTrigger = () => screen.queryByRole('button', { name: /^Mounts/ })

async function openMounts(user: User) {
  await waitFor(() => expect(mountsTrigger()).toBeInTheDocument())
  await user.click(mountsTrigger()!)
}

const picker = () => screen.getByRole('dialog', { name: 'Choose a folder' })

async function selectEnabled() {
  await waitFor(() =>
    expect(within(picker()).getByRole('button', { name: 'Select this folder' })).toBeEnabled(),
  )
}

/** Opens the picker with "Add mount" and picks ROOT/<name>. */
async function addMount(user: User, name: string) {
  await user.click(screen.getByRole('button', { name: /Add mount/ }))
  await user.click(await within(picker()).findByRole('button', { name: /^~\/WS/ }))
  await user.click(await within(picker()).findByRole('button', { name: new RegExp(`^${name}`) }))
  await selectEnabled()
  await user.click(within(picker()).getByRole('button', { name: 'Select this folder' }))
  await waitFor(() => expect(screen.queryByRole('dialog', { name: 'Choose a folder' })).toBeNull())
}

const targets = () => screen.queryAllByLabelText('Target') as HTMLInputElement[]

async function start(s: Setup = {}) {
  const calls = setup(s)
  const { client } = renderApp(<SandboxesPage />, { route: '/sandboxes', routes: [] })
  const user = userEvent.setup()
  await openCreate(user)
  return { user, calls, client }
}

describe('Mounts section', () => {
  it('picking_folder_fills_target', async () => {
    const { user, calls } = await start()
    await openMounts(user)
    await addMount(user, 'proj')
    expect(screen.getByText(`${ROOT}/proj`)).toBeInTheDocument()
    expect(targets()[0]).toHaveValue('/sandbox/proj')
    expect(mountsTrigger()).toHaveTextContent('1 of 3')
    expect(screen.getByText('The sandbox can read every file in this folder.')).toBeInTheDocument()

    await user.type(screen.getByLabelText('Name'), 'agent-1')
    await user.click(screen.getByRole('button', { name: 'Create sandbox' }))
    await waitFor(() => expect(calls.CreateSandbox).toBeDefined())
    const body = calls.CreateSandbox as CreateSandboxRequest
    expect(body.spec?.template?.driver_config).toEqual({
      vm: {
        mounts: [
          { type: 'bind', source: `${ROOT}/proj`, target: '/sandbox/proj', read_only: true },
        ],
      },
    })
  })

  it('editing_target_stops_autofill', async () => {
    const { user } = await start()
    await openMounts(user)
    await addMount(user, 'proj')
    await user.clear(targets()[0])
    await user.type(targets()[0], '/sandbox/work')
    // Browse again: the typed target stays.
    await user.click(screen.getByRole('button', { name: /Browse/ }))
    await user.click(await within(picker()).findByRole('button', { name: /^~\/WS/ }))
    await user.click(await within(picker()).findByRole('button', { name: /^docs/ }))
    await selectEnabled()
    await user.click(within(picker()).getByRole('button', { name: 'Select this folder' }))
    await waitFor(() =>
      expect(screen.queryByRole('dialog', { name: 'Choose a folder' })).toBeNull(),
    )
    await waitFor(() => expect(screen.getByText(`${ROOT}/docs`)).toBeInTheDocument())
    expect(targets()[0]).toHaveValue('/sandbox/work')
  })

  it('add_disabled_at_limit', async () => {
    const { user } = await start()
    await openMounts(user)
    await addMount(user, 'proj')
    await addMount(user, 'docs')
    expect(screen.getByRole('button', { name: /Add mount/ })).toBeEnabled()
    await addMount(user, 'src')
    expect(targets()).toHaveLength(3)
    expect(screen.getByRole('button', { name: /Add mount/ })).toBeDisabled()
    expect(mountsTrigger()).toHaveTextContent('3 of 3')
  })

  it('symlink_entry_not_selectable', async () => {
    const { user } = await start()
    await openMounts(user)
    await user.click(screen.getByRole('button', { name: /Add mount/ }))
    await user.click(await within(picker()).findByRole('button', { name: /^~\/WS/ }))
    const link = await within(picker()).findByRole('button', { name: /^link/ })
    expect(link).toBeDisabled()
    expect(link).toHaveTextContent(/symlink/i)
    expect(within(picker()).getByRole('button', { name: /^locked/ })).toBeDisabled()
    // Hidden folders only with the switch.
    expect(within(picker()).queryByRole('button', { name: /^\.cache/ })).toBeNull()
    await user.click(within(picker()).getByRole('switch', { name: 'Show hidden' }))
    expect(within(picker()).getByRole('button', { name: /^\.cache/ })).toBeInTheDocument()
  })

  it('section_hidden_for_remote_gateway', async () => {
    await start({ gateways: [{ ...gateway, local: false }] })
    await new Promise((r) => setTimeout(r, 50))
    expect(mountsTrigger()).toBeNull()
  })

  it('section_hidden_without_roots', async () => {
    await start({ roots: [] })
    await new Promise((r) => setTimeout(r, 50))
    expect(mountsTrigger()).toBeNull()
  })

  it('section_hidden_with_template', async () => {
    const { user } = await start({ templates: ['base'] })
    await waitFor(() => expect(mountsTrigger()).toBeInTheDocument())
    await user.click(screen.getByLabelText('Template'))
    await user.click(await screen.findByRole('option', { name: 'base' }))
    await waitFor(() => expect(mountsTrigger()).toBeNull())
  })

  it('section_hidden_for_unsupported_driver', async () => {
    await start({ drivers: { [GW]: 'kubernetes' } })
    await new Promise((r) => setTimeout(r, 50))
    expect(mountsTrigger()).toBeNull()
  })

  it('mounts_cleared_when_not_allowed', async () => {
    const { user, calls } = await start({ templates: ['base'] })
    await openMounts(user)
    await addMount(user, 'proj')
    const pickTemplate = async (name: string) => {
      await user.click(screen.getByLabelText('Template'))
      await user.click(await screen.findByRole('option', { name }))
    }
    await pickTemplate('base')
    await waitFor(() => expect(mountsTrigger()).toBeNull())
    // Back without a template, the mounts are gone.
    await pickTemplate('None')
    await waitFor(() => expect(mountsTrigger()).toHaveTextContent('None'))
    await addMount(user, 'proj')
    await pickTemplate('base')
    await waitFor(() => expect(mountsTrigger()).toBeNull())
    await user.type(screen.getByLabelText('Name'), 'agent-1')
    await user.click(screen.getByRole('button', { name: 'Create sandbox' }))
    await waitFor(() => expect(calls.CreateSandbox).toBeDefined())
    expect(JSON.stringify(calls.CreateSandbox)).not.toContain('driver_config')
  })

  it('select_disabled_until_listing_matches', async () => {
    const { user } = await start()
    const gate = deferred()
    server.use(
      http.get('/api/local/dirs', async ({ request }) => {
        const path = new URL(request.url).searchParams.get('path') ?? ''
        if (path === `${ROOT}/proj`) await gate.promise
        return HttpResponse.json(listing(path, path === ROOT ? ROOT_ENTRIES : []))
      }),
    )
    await openMounts(user)
    await user.click(screen.getByRole('button', { name: /Add mount/ }))
    await user.click(await within(picker()).findByRole('button', { name: /^~\/WS/ }))
    await selectEnabled()
    await user.click(await within(picker()).findByRole('button', { name: /^proj/ }))
    const select = within(picker()).getByRole('button', { name: 'Select this folder' })
    expect(select).toBeDisabled()
    await new Promise((r) => setTimeout(r, 50))
    expect(select).toBeDisabled()
    gate.resolve()
    await waitFor(() => expect(select).toBeEnabled())
  })

  it('writable_needs_confirmation', async () => {
    const { user } = await start()
    await openMounts(user)
    await addMount(user, 'proj')
    const ro = screen.getByRole('checkbox', { name: 'Read-only' })
    expect(ro).toBeChecked()
    await user.click(ro)
    const confirm = await screen.findByRole('alertdialog')
    expect(confirm).toHaveTextContent(`Let the sandbox change or delete files in ${ROOT}/proj?`)
    expect(ro).toBeChecked()
    await user.click(within(confirm).getByRole('button', { name: 'Make writable' }))
    await waitFor(() =>
      expect(screen.getByRole('checkbox', { name: 'Read-only' })).not.toBeChecked(),
    )
    expect(
      screen.getByText('The sandbox can change or delete files in this folder.'),
    ).toBeInTheDocument()
  })

  it('picking_another_folder_resets_read_only', async () => {
    const { user } = await start()
    await openMounts(user)
    await addMount(user, 'proj')
    await user.click(screen.getByRole('checkbox', { name: 'Read-only' }))
    const confirm = await screen.findByRole('alertdialog')
    await user.click(within(confirm).getByRole('button', { name: 'Make writable' }))
    await waitFor(() =>
      expect(screen.getByRole('checkbox', { name: 'Read-only' })).not.toBeChecked(),
    )
    // Another folder needs its own confirmation: the row goes back to read-only.
    await user.click(screen.getByRole('button', { name: /Browse/ }))
    await user.click(await within(picker()).findByRole('button', { name: /^~\/WS/ }))
    await user.click(await within(picker()).findByRole('button', { name: /^docs/ }))
    await selectEnabled()
    await user.click(within(picker()).getByRole('button', { name: 'Select this folder' }))
    await waitFor(() => expect(screen.getByText(`${ROOT}/docs`)).toBeInTheDocument())
    expect(screen.getByRole('checkbox', { name: 'Read-only' })).toBeChecked()
  })

  it('vm_mounts_hidden_when_gpu_requested', async () => {
    const { user } = await start({ gpu: true })
    await waitFor(() => expect(mountsTrigger()).toBeInTheDocument())
    await user.click(screen.getByRole('button', { name: /^Resources/ }))
    await user.click(screen.getByRole('checkbox', { name: 'Request GPUs' }))
    await waitFor(() => expect(mountsTrigger()).toBeNull())
  })

  it('vm_mounts_cleared_when_gpu_enabled', async () => {
    const { user } = await start({ gpu: true })
    await openMounts(user)
    await addMount(user, 'proj')
    await user.click(screen.getByRole('button', { name: /^Resources/ }))
    await user.click(screen.getByRole('checkbox', { name: 'Request GPUs' }))
    await waitFor(() => expect(mountsTrigger()).toBeNull())
    await user.click(screen.getByRole('checkbox', { name: 'Request GPUs' }))
    await waitFor(() => expect(mountsTrigger()).toHaveTextContent('None'))
  })

  it('mounts_cleared_when_gateway_changes', async () => {
    const { user, calls } = await start({
      gateways: [
        { ...gateway, local: true },
        { ...gateway, name: 'gw-2', active: false, local: true },
      ],
      drivers: { [GW]: 'vm', 'gw-2': 'vm' },
    })
    // Visit gw-2 first so its info is cached: on the later switch the driver stays 'vm' and
    // mounts stay allowed throughout, so only the gateway change itself clears them.
    await waitFor(() => expect(mountsTrigger()).toBeInTheDocument())
    act(() => usePreferences.setState({ gateway: 'gw-2' }))
    await waitFor(() => expect(mountsTrigger()).toBeInTheDocument())
    act(() => usePreferences.setState({ gateway: GW }))
    await openMounts(user)
    await addMount(user, 'proj')
    expect(mountsTrigger()).toHaveTextContent('1 of 3')
    act(() => usePreferences.setState({ gateway: 'gw-2' }))
    // The section never hides on this switch.
    expect(mountsTrigger()).toBeInTheDocument()
    await waitFor(() => expect(mountsTrigger()).toHaveTextContent('None'))
    expect(targets()).toHaveLength(0)
    await user.type(screen.getByLabelText('Name'), 'agent-1')
    await user.click(screen.getByRole('button', { name: 'Create sandbox' }))
    await waitFor(() => expect(calls.CreateSandbox).toBeDefined())
    expect(JSON.stringify(calls.CreateSandbox)).not.toContain('driver_config')
  })

  it('section_hidden_while_gateway_info_placeholder', async () => {
    const gate = deferred()
    const { user } = await start({
      gateways: [
        { ...gateway, local: true },
        { ...gateway, name: 'gw-2', active: false, local: true },
      ],
    })
    server.use(
      http.get('/api/gw/:gw/info', async ({ params }) => {
        if (params.gw === 'gw-2') await gate.promise
        return HttpResponse.json(info('vm'))
      }),
    )
    await waitFor(() => expect(mountsTrigger()).toBeInTheDocument())
    act(() => usePreferences.setState({ gateway: 'gw-2' }))
    await waitFor(() => expect(mountsTrigger()).toBeNull())
    gate.resolve()
    await waitFor(() => expect(mountsTrigger()).toBeInTheDocument())
    void user
  })

  it('mounts_kept_when_gateway_info_refetch_fails', async () => {
    const { user, client } = await start()
    await openMounts(user)
    await addMount(user, 'proj')
    expect(mountsTrigger()).toHaveTextContent('1 of 3')
    server.use(
      http.get('/api/gw/:gw/info', () =>
        HttpResponse.json({ error: 'unavailable' }, { status: 503 }),
      ),
    )
    await act(() => client.refetchQueries({ queryKey: qk.gwRead(GW, 'info') }))
    await waitFor(() => expect(client.getQueryState(qk.gwRead(GW, 'info'))?.status).toBe('error'))
    // The last good info still names the driver, so the section and the mount stay.
    expect(mountsTrigger()).toHaveTextContent('1 of 3')
    expect(targets()).toHaveLength(1)
  })

  it('deleted_folder_cannot_be_selected', async () => {
    const { user } = await start()
    await openMounts(user)
    await user.click(screen.getByRole('button', { name: /Add mount/ }))
    await user.click(await within(picker()).findByRole('button', { name: /^~\/WS/ }))
    await user.click(await within(picker()).findByRole('button', { name: /^proj/ }))
    await selectEnabled()
    // The folder disappears; browsing back into it fails.
    server.use(
      http.get('/api/local/dirs', ({ request }) => {
        const path = new URL(request.url).searchParams.get('path') ?? ''
        if (path === `${ROOT}/proj`)
          return HttpResponse.json({ error: 'No such file or directory' }, { status: 400 })
        return HttpResponse.json(listing(path, ROOT_ENTRIES))
      }),
    )
    await user.click(within(picker()).getByRole('button', { name: '~/WS' }))
    await user.click(await within(picker()).findByRole('button', { name: /^proj/ }))
    expect(await within(picker()).findByText('No such file or directory')).toBeInTheDocument()
    expect(within(picker()).getByRole('button', { name: 'Select this folder' })).toBeDisabled()
  })

  it('names the gateway setting when the gateway refuses the mounts', async () => {
    const { user } = await start()
    server.use(
      http.post('/api/gw/:gw/call/CreateSandbox', () =>
        HttpResponse.json(
          {
            error: 'caller driver config is disabled; set allow_driver_config',
            code: 'FailedPrecondition',
          },
          { status: 400 },
        ),
      ),
    )
    await openMounts(user)
    await addMount(user, 'proj')
    await user.type(screen.getByLabelText('Name'), 'agent-1')
    await user.click(screen.getByRole('button', { name: 'Create sandbox' }))
    expect(
      await screen.findByText(
        /Set `allow_driver_config = true` under `\[openshell\.drivers\.vm\]`/,
      ),
    ).toBeInTheDocument()
  })
})
