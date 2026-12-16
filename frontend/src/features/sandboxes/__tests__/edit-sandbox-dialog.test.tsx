import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { toast } from 'sonner'
import { afterEach, describe, expect, it } from 'vitest'

import { EditSandboxDialog } from '../edit/edit-sandbox-dialog'
import type { Sandbox } from '@/gen/openshell'
import { renderApp } from '@/test/render'
import { GW, server } from '@/test/server'

afterEach(() => {
  toast.dismiss()
})

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/

const sb = (
  o: Partial<{ rv: string; id: string; env: Record<string, string>; image: string }> = {},
): Sandbox =>
  ({
    metadata: {
      id: o.id ?? 'id-1',
      name: 'sb',
      workspace: 'default',
      resource_version: o.rv ?? '7',
      labels: { team: 'ml', 'openshell.ai/sandbox-id': 'abc' },
      annotations: { note: 'hi' },
    },
    spec: {
      template: { image: o.image ?? 'img:1' },
      command: ['sleep', 'infinity'],
      environment: o.env ?? { A: '1' },
    },
    status: { phase: 'SANDBOX_PHASE_STOPPED', provisioning: { driver_operation_pending: false } },
  }) as Sandbox

type Reply = Sandbox | { fail: number; body: object }

/**
 * Serves the sandbox GETs in order (the last one repeats) and answers the
 * UpdateSandbox calls in order (default: success with the current sandbox).
 */
function setup(gets: Sandbox[], updates: Reply[] = []) {
  const calls: Record<string, unknown>[] = []
  let g = 0
  server.use(
    http.get('/api/gw/:gw/sandboxes/:name', () =>
      HttpResponse.json({ sandbox: gets[Math.min(g++, gets.length - 1)] }),
    ),
    http.post('/api/gw/:gw/call/UpdateSandbox', async ({ request }) => {
      calls.push((await request.json()) as Record<string, unknown>)
      const r = updates[calls.length - 1]
      if (r && 'fail' in r) return HttpResponse.json(r.body, { status: r.fail })
      return HttpResponse.json({ sandbox: r ?? gets[gets.length - 1] })
    }),
  )
  const view = renderApp(<EditSandboxDialog gw={GW} sandbox={sb()} open onOpenChange={() => {}} />)
  return { calls, ...view }
}

const conflict = {
  fail: 409,
  body: {
    error: 'the resource changed since it was read',
    code: 'Aborted',
    reason: 'RESOURCE_VERSION_CONFLICT',
  },
}

const save = () => screen.getByRole('button', { name: 'Save changes' })

async function setImage(user: ReturnType<typeof userEvent.setup>, image: string) {
  const input = await screen.findByLabelText('Image')
  await user.clear(input)
  await user.type(input, image)
}

describe('EditSandboxDialog', () => {
  it('save is disabled until a field changes, and sends only the changed field', async () => {
    const { calls } = setup([sb()])
    const user = userEvent.setup()
    await screen.findByLabelText('Image')
    expect(save()).toBeDisabled()
    await setImage(user, 'img:2')
    expect(screen.getByText(/Replaces the current value/)).toBeInTheDocument()
    await waitFor(() => expect(save()).toBeEnabled())
    await user.click(save())
    await waitFor(() => expect(calls).toHaveLength(1))
    expect(Object.keys(calls[0]).sort()).toEqual([
      'expected_resource_version',
      'image',
      'name',
      'request_id',
    ])
    expect(calls[0]).toMatchObject({ name: 'sb', expected_resource_version: '7', image: 'img:2' })
    expect(calls[0].request_id).toMatch(UUID)
  })

  it('shows gateway-owned labels read-only and never sends them', async () => {
    const { calls } = setup([sb()])
    const user = userEvent.setup()
    const labels = await screen.findByRole('region', { name: 'Labels' })
    expect(within(labels).getByText('openshell.ai/sandbox-id')).toBeInTheDocument()
    expect(within(labels).getByText(/Managed by the gateway; kept on save/)).toBeInTheDocument()
    await user.click(within(labels).getByRole('button', { name: /Add label/ }))
    const keys = within(labels).getAllByLabelText('Key')
    await user.type(keys[keys.length - 1], 'env')
    const values = within(labels).getAllByLabelText('Value')
    await user.type(values[values.length - 1], 'prod')
    await waitFor(() => expect(save()).toBeEnabled())
    await user.click(save())
    await waitFor(() => expect(calls).toHaveLength(1))
    expect(calls[0].labels).toEqual({ values: { team: 'ml', env: 'prod' } })
  })

  it('edits arguments one per field, keeping newlines', async () => {
    const { calls } = setup([sb()])
    const user = userEvent.setup()
    const first = await screen.findByLabelText('Argument 1')
    await user.clear(first)
    await user.type(first, 'a{Enter}b')
    await waitFor(() => expect(save()).toBeEnabled())
    await user.click(save())
    await waitFor(() => expect(calls).toHaveLength(1))
    expect(calls[0].command).toEqual({ argv: ['a\nb', 'infinity'] })
  })

  it('concurrent environment change: only the image is sent after the conflict', async () => {
    const latest = sb({ rv: '9', env: { A: '1', B: '2' } })
    const { calls } = setup([sb(), latest], [conflict])
    const user = userEvent.setup()
    await setImage(user, 'img:2')
    await waitFor(() => expect(save()).toBeEnabled())
    await user.click(save())
    expect(await screen.findByText(/changed since you opened it/)).toBeInTheDocument()
    expect(screen.queryByText(/Changed by someone else/)).toBeNull()
    await waitFor(() => expect(save()).toBeEnabled())
    await user.click(save())
    await waitFor(() => expect(calls).toHaveLength(2))
    const { request_id, ...rest } = calls[1]
    expect(rest).toEqual({ name: 'sb', expected_resource_version: '9', image: 'img:2' })
    expect(request_id).toMatch(UUID)
    expect(request_id).not.toBe(calls[0].request_id)
  })

  it('same-field conflict requires a choice', async () => {
    const { calls } = setup([sb(), sb({ rv: '9', image: 'img:3' })], [conflict])
    const user = userEvent.setup()
    await setImage(user, 'img:2')
    await waitFor(() => expect(save()).toBeEnabled())
    await user.click(save())
    expect(
      await screen.findByText(/Changed by someone else: img:3. Yours: img:2./),
    ).toBeInTheDocument()
    expect(save()).toBeDisabled()
    await user.click(screen.getByRole('button', { name: 'Keep mine' }))
    await waitFor(() => expect(save()).toBeEnabled())
    await user.click(save())
    await waitFor(() => expect(calls).toHaveLength(2))
    expect(calls[1]).toMatchObject({ image: 'img:2', expected_resource_version: '9' })
  })

  it('a recreated sandbox blocks save', async () => {
    const { calls } = setup([sb(), sb({ id: 'id-2', rv: '1' })], [conflict])
    const user = userEvent.setup()
    await setImage(user, 'img:2')
    await waitFor(() => expect(save()).toBeEnabled())
    await user.click(save())
    expect(await screen.findByText(/deleted and recreated/)).toBeInTheDocument()
    expect(save()).toBeDisabled()
    expect(calls).toHaveLength(1)
  })

  it('a sandbox recreated before the first save is not updated', async () => {
    const { calls } = setup([sb({ id: 'id-2' })])
    const user = userEvent.setup()
    await setImage(user, 'img:2')
    await waitFor(() => expect(save()).toBeEnabled())
    await user.click(save())
    expect(await screen.findByText(/deleted and recreated/)).toBeInTheDocument()
    expect(calls).toHaveLength(0)
  })

  it('a version that moved before the first save goes to the merge path', async () => {
    const { calls } = setup([sb({ rv: '8', env: { A: '1', B: '2' } })])
    const user = userEvent.setup()
    await setImage(user, 'img:2')
    await waitFor(() => expect(save()).toBeEnabled())
    await user.click(save())
    expect(await screen.findByText(/changed since you opened it/)).toBeInTheDocument()
    expect(calls).toHaveLength(0)
    await waitFor(() => expect(save()).toBeEnabled())
    await user.click(save())
    await waitFor(() => expect(calls).toHaveLength(1))
    const { request_id, ...rest } = calls[0]
    expect(rest).toEqual({ name: 'sb', expected_resource_version: '8', image: 'img:2' })
    expect(request_id).toMatch(UUID)
  })

  it('the update body never enters the TanStack caches', async () => {
    const { calls, client } = setup([sb()])
    const user = userEvent.setup()
    const env = await screen.findByRole('region', { name: 'Environment' })
    const value = within(env).getAllByLabelText('Value')[0]
    await user.clear(value)
    await user.type(value, 'fake-value-123')
    await waitFor(() => expect(save()).toBeEnabled())
    await user.click(save())
    await waitFor(() => expect(calls).toHaveLength(1))
    expect(calls[0].environment).toEqual({ values: { A: 'fake-value-123' } })
    const mutations = JSON.stringify(
      client
        .getMutationCache()
        .getAll()
        .map((m) => m.state),
    )
    const queries = JSON.stringify(
      client
        .getQueryCache()
        .getAll()
        .map((q) => q.state.data),
    )
    expect(mutations).not.toContain('fake-value-123')
    expect(queries).not.toContain('fake-value-123')
  })
})
