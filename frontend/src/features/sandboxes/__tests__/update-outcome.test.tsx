import { act, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { toast } from 'sonner'
import { afterEach, describe, expect, it, vi } from 'vitest'

import { attemptKey, getAttempt, transmit } from '../edit/attempt-store'
import { EditSandboxDialog } from '../edit/edit-sandbox-dialog'
import { SandboxLifecycleButtons } from '../lifecycle-buttons'
import type { Sandbox } from '@/gen/openshell'
import { usePreferences } from '@/lib/preferences'
import { createQueryClient } from '@/app/query-client'
import { renderApp } from '@/test/render'
import { GW, server } from '@/test/server'

afterEach(() => {
  toast.dismiss()
  vi.useRealTimers()
})

const sb = (
  o: Partial<{
    rv: string
    id: string
    env: Record<string, string>
    image: string
    phase: string
    pending: boolean
  }> = {},
): Sandbox =>
  ({
    metadata: {
      id: o.id ?? 'id-1',
      name: 'sb',
      workspace: 'default',
      resource_version: o.rv ?? '7',
      labels: { team: 'ml' },
      annotations: { note: 'hi' },
    },
    spec: {
      template: { image: o.image ?? 'img:1' },
      command: ['sleep', 'infinity'],
      environment: o.env ?? { A: '1' },
    },
    status: {
      phase: o.phase ?? 'SANDBOX_PHASE_STOPPED',
      provisioning: { driver_operation_pending: o.pending ?? false },
    },
  }) as Sandbox

type Reply = Sandbox | { fail: number; body: object } | { network: true } | { hold: Promise<Reply> }

const fail = (status: number, code?: string, reason?: string, error = 'x') => ({
  fail: status,
  body: { error, ...(code && { code }), ...(reason && { reason }) },
})
const timeout = fail(504, 'DeadlineExceeded', undefined, 'gateway request failed')
const unimplemented = fail(501, 'Unimplemented', undefined, 'not supported by this gateway')

/** Sandbox GETs in order (the last repeats); UpdateSandbox replies in order. */
function serve(gets: Sandbox[], updates: Reply[] = []) {
  const calls: Record<string, unknown>[] = []
  let g = 0
  const reply = async (r: Reply | undefined): Promise<Response> => {
    if (r && 'hold' in r) return reply(await r.hold)
    if (r && 'network' in r) return HttpResponse.error()
    if (r && 'fail' in r) return HttpResponse.json(r.body, { status: r.fail })
    return HttpResponse.json({ sandbox: r ?? gets[gets.length - 1] })
  }
  server.use(
    http.get('/api/gw/:gw/sandboxes/:name', () =>
      HttpResponse.json({ sandbox: gets[Math.min(g++, gets.length - 1)] }),
    ),
    http.post('/api/gw/:gw/call/UpdateSandbox', async ({ request }) => {
      calls.push((await request.json()) as Record<string, unknown>)
      return reply(updates[calls.length - 1])
    }),
  )
  return calls
}

function renderDialog(sandbox = sb()) {
  return renderApp(<EditSandboxDialog gw={GW} sandbox={sandbox} open onOpenChange={() => {}} />)
}

const KEY = attemptKey(GW, 'default', 'id-1')

/** Everything the attempt store holds for the sandbox, Maps included. */
const stored = () =>
  JSON.stringify(getAttempt(KEY) ?? null, (_, v: unknown) => (v instanceof Map ? [...v] : v))

/** The lifecycle buttons of a stopped sandbox, to open and close Edit like a user. */
function renderButtons() {
  return renderApp(<SandboxLifecycleButtons gw={GW} sandbox={sb()} />)
}

const save = () => screen.getByRole('button', { name: 'Save changes' })

async function openEdit(user: ReturnType<typeof userEvent.setup>) {
  await waitFor(() => expect(screen.getByRole('button', { name: 'Edit' })).toBeEnabled())
  await user.click(screen.getByRole('button', { name: 'Edit' }))
  return screen.findByRole('dialog')
}

async function closeDialog(user: ReturnType<typeof userEvent.setup>) {
  const dialog = screen.getByRole('dialog')
  const closes = within(dialog).getAllByRole('button', { name: /^(Close|Cancel)$/ })
  await user.click(closes[closes.length - 1])
  await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
}

async function changeImage(user: ReturnType<typeof userEvent.setup>, image = 'img:2') {
  const input = await screen.findByLabelText('Image')
  await user.clear(input)
  await user.type(input, image)
  await waitFor(() => expect(save()).toBeEnabled())
  await user.click(save())
}

async function addLabel(user: ReturnType<typeof userEvent.setup>) {
  const labels = await screen.findByRole('region', { name: 'Labels' })
  await user.click(within(labels).getByRole('button', { name: /Add label/ }))
  const keys = within(labels).getAllByLabelText('Key')
  await user.type(keys[keys.length - 1], 'env')
  const values = within(labels).getAllByLabelText('Value')
  await user.type(values[values.length - 1], 'prod')
  await waitFor(() => expect(save()).toBeEnabled())
  await user.click(save())
}

const checkOutcome = () => screen.findByRole('button', { name: 'Check outcome' })

describe('update outcome', () => {
  it('timeout then REQUEST_OUTCOME_UNCERTAIN: reconciles and never admits a new request', async () => {
    const calls = serve(
      [sb()],
      [timeout, fail(400, 'FailedPrecondition', 'REQUEST_OUTCOME_UNCERTAIN')],
    )
    renderDialog()
    const user = userEvent.setup()
    await changeImage(user)
    expect(
      await screen.findByText(/cannot tell whether this update was or will be applied/),
    ).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Save changes' })).toBeNull()
    expect(screen.queryByRole('button', { name: 'Start a new edit' })).toBeNull()
    await user.click(await checkOutcome())
    await waitFor(() => expect(calls).toHaveLength(2))
    expect(calls[1]).toEqual(calls[0])
    expect(await checkOutcome()).toBeEnabled()
    expect(
      screen.getByText(/The gateway accepted this update but has not confirmed it finished/),
    ).toBeInTheDocument()
    expect(calls).toHaveLength(2)
    expect(screen.queryByText(/safe/i)).toBeNull()
  })

  it('check outcome with a replayed success confirms', async () => {
    const calls = serve([sb()], [timeout, sb({ image: 'img:2', rv: '8' })])
    renderDialog()
    const user = userEvent.setup()
    await changeImage(user)
    await user.click(await checkOutcome())
    expect(await screen.findByText('Saved. The sandbox is still stopped.')).toBeInTheDocument()
    expect(calls[1].request_id).toBe(calls[0].request_id)
    expect(screen.getByRole('button', { name: 'Start now' })).toBeInTheDocument()
  })

  it('desired configuration observed is not reported as saved', async () => {
    serve([sb(), sb({ rv: '8', image: 'img:2' })], [{ network: true }])
    renderDialog()
    const user = userEvent.setup()
    await changeImage(user)
    expect(
      await screen.findByText(/has not confirmed that this request set them/),
    ).toBeInTheDocument()
    expect(screen.queryByText(/^Saved/)).toBeNull()
    expect(await checkOutcome()).toBeEnabled()
  })

  it('a pending operation shows the recovery notice', async () => {
    serve([sb(), sb({ pending: true })], [timeout])
    renderDialog()
    const user = userEvent.setup()
    await changeImage(user)
    expect(await screen.findByText(/recovers accepted updates automatically/)).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Start now' })).toBeNull()
  })

  it('reopening the dialog shows the unresolved attempt, not a fresh form', async () => {
    const calls = serve([sb()], [timeout])
    renderButtons()
    const user = userEvent.setup()
    await openEdit(user)
    await changeImage(user)
    await checkOutcome()
    await closeDialog(user)
    await openEdit(user)
    await user.click(await checkOutcome())
    expect(screen.queryByRole('button', { name: 'Save changes' })).toBeNull()
    await waitFor(() => expect(calls).toHaveLength(2))
    expect(calls[1].request_id).toBe(calls[0].request_id)
    // Only the app's own preferences are in web storage; nothing of the attempt.
    const stored = JSON.stringify({ ...localStorage, ...sessionStorage })
    expect(Object.keys(localStorage)).toEqual(['openshell-webui'])
    expect(sessionStorage.length).toBe(0)
    expect(stored).not.toContain('img:2')
    expect(stored).not.toContain(String(calls[0].request_id))
  })

  it('check outcome is withdrawn after 23 hours', async () => {
    vi.useFakeTimers({ toFake: ['Date'] })
    const t0 = new Date('2026-12-16T10:00:00Z').getTime()
    vi.setSystemTime(t0)
    const calls = serve([sb()], [timeout])
    renderButtons()
    const user = userEvent.setup()
    await openEdit(user)
    await changeImage(user)
    await checkOutcome()
    await closeDialog(user)
    vi.setSystemTime(t0 + 23 * 3600_000)
    await openEdit(user)
    expect(await screen.findByText(/can no longer confirm the result/)).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Check outcome' })).toBeNull()
    await user.click(screen.getByRole('button', { name: 'Start a new edit' }))
    await changeImage(user, 'img:3')
    await waitFor(() => expect(calls).toHaveLength(2))
    expect(calls[1].request_id).not.toBe(calls[0].request_id)
  })

  it('REQUEST_REPLAY_UNAVAILABLE ends in the unconfirmable state', async () => {
    const calls = serve(
      [sb()],
      [timeout, fail(400, 'FailedPrecondition', 'REQUEST_REPLAY_UNAVAILABLE')],
    )
    renderDialog()
    const user = userEvent.setup()
    await changeImage(user)
    await user.click(await checkOutcome())
    expect(await screen.findByText(/can no longer confirm the result/)).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Start a new edit' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Check outcome' })).toBeNull()
    expect(calls).toHaveLength(2)
  })

  it('start_new_edit_keeps_the_attempt_when_the_fresh_read_fails', async () => {
    serve([sb()], [timeout, fail(400, 'FailedPrecondition', 'REQUEST_REPLAY_UNAVAILABLE')])
    renderDialog()
    const user = userEvent.setup()
    await changeImage(user)
    await user.click(await checkOutcome())
    await screen.findByText(/can no longer confirm the result/)
    server.use(
      http.get('/api/gw/:gw/sandboxes/:name', () =>
        HttpResponse.json({ error: 'unavailable', code: 'Unavailable' }, { status: 503 }),
      ),
    )
    await user.click(screen.getByRole('button', { name: 'Start a new edit' }))
    expect(await screen.findByText(/could not read the sandbox/)).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Start a new edit' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Save changes' })).toBeNull()
    expect(getAttempt(KEY)).toBeDefined()
  })

  it('a recreated sandbox stops reconciliation', async () => {
    serve([sb(), sb({ id: 'id-2', rv: '1' })], [timeout])
    renderButtons()
    const user = userEvent.setup()
    await openEdit(user)
    await changeImage(user)
    expect(await screen.findByText(/deleted and recreated/)).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Check outcome' })).toBeNull()
    await closeDialog(user)
    await openEdit(user)
    expect(await screen.findByRole('button', { name: 'Save changes' })).toBeInTheDocument()
  })

  it('workload UNIMPLEMENTED with no visible change marks only this sandbox', async () => {
    const calls = serve([sb()], [unimplemented])
    renderDialog()
    const user = userEvent.setup()
    const env = await screen.findByRole('region', { name: 'Environment' })
    const value = within(env).getAllByLabelText('Value')[0]
    await user.clear(value)
    await user.type(value, '2')
    await waitFor(() => expect(save()).toBeEnabled())
    await user.click(save())
    expect(
      await screen.findByText(/cannot change the image, command or environment/),
    ).toBeInTheDocument()
    expect(screen.getByLabelText('Image')).toBeDisabled()
    expect(within(env).getAllByLabelText('Value')[0]).toBeDisabled()
    expect(within(env).getAllByLabelText('Value')[0]).toHaveValue('1')
    await addLabel(user)
    await waitFor(() => expect(calls).toHaveLength(2))
    const { request_id, ...rest } = calls[1]
    expect(rest).toEqual({
      name: 'sb',
      expected_resource_version: '7',
      labels: { values: { team: 'ml', env: 'prod' } },
    })
    expect(request_id).not.toBe(calls[0].request_id)
  })

  it.each([
    ['a visible change', sb({ rv: '8' })],
    ['a pending operation', sb({ pending: true })],
  ])('workload UNIMPLEMENTED with %s stays unresolved', async (_, fresh) => {
    serve([sb(), fresh], [unimplemented])
    renderDialog()
    const user = userEvent.setup()
    await changeImage(user)
    expect(
      await screen.findByText(/does not support this change|still applying/),
    ).toBeInTheDocument()
    expect(screen.queryByText(/cannot change the image, command or environment/)).toBeNull()
    expect(screen.queryByRole('button', { name: 'Start a new edit' })).toBeNull()
    expect(await checkOutcome()).toBeInTheDocument()
  })

  it('metadata-only UNIMPLEMENTED reconciles, then disables editing for the gateway', async () => {
    serve([sb()], [unimplemented])
    renderButtons()
    const user = userEvent.setup()
    await openEdit(user)
    await addLabel(user)
    expect(
      await screen.findByText('This gateway does not support editing sandboxes.'),
    ).toBeInTheDocument()
    expect(screen.queryByText(/failed/i)).toBeNull()
    await closeDialog(user)
    await waitFor(() => expect(screen.getByRole('button', { name: 'Edit' })).toBeDisabled())
  })

  it('closing the dialog or switching scope while in flight keeps the attempt', async () => {
    let release: (r: Reply) => void = () => {}
    const held = new Promise<Reply>((r) => (release = r))
    const calls = serve([sb()], [{ hold: held }])
    renderButtons()
    const user = userEvent.setup()
    await openEdit(user)
    await changeImage(user)
    expect(await screen.findByText('Waiting for the gateway…')).toBeInTheDocument()
    await closeDialog(user)
    act(() => usePreferences.setState({ workspace: 'team' }))
    act(() => usePreferences.setState({ workspace: 'default' }))
    await waitFor(() => expect(screen.getByRole('button', { name: 'Start' })).toBeDisabled())
    await openEdit(user)
    expect(await screen.findByText('Waiting for the gateway…')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Save changes' })).toBeNull()
    release(timeout)
    await user.click(await checkOutcome())
    await waitFor(() => expect(calls).toHaveLength(2))
    expect(calls[1].request_id).toBe(calls[0].request_id)
  })

  it('reopening while in flight shows the wait, not a form', async () => {
    let release: (r: Reply) => void = () => {}
    const held = new Promise<Reply>((r) => (release = r))
    serve([sb()], [{ hold: held }])
    const { unmount } = renderDialog()
    const user = userEvent.setup()
    await changeImage(user)
    await screen.findByText('Waiting for the gateway…')
    unmount()
    renderDialog()
    expect(await screen.findByText('Waiting for the gateway…')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Save changes' })).toBeNull()
    release(timeout)
    expect(await checkOutcome()).toBeInTheDocument()
  })

  describe('the attempt store keeps no update body longer than needed', () => {
    const SECRET = 'SENTINEL-env-value-42'

    it('successful_submission_after_dialog_unmount_keeps_no_body', async () => {
      let release: (r: Reply) => void = () => {}
      const held = new Promise<Reply>((r) => (release = r))
      const secret = sb({ env: { A: SECRET } })
      const calls = serve([secret], [{ hold: held }])
      const { unmount } = renderDialog(secret)
      const user = userEvent.setup()
      await changeImage(user, 'img:new-image')
      await screen.findByText('Waiting for the gateway…')
      unmount()
      release(sb({ env: { A: SECRET }, image: 'img:new-image', rv: '8' }))
      await waitFor(() => expect(getAttempt(KEY)?.status).toBe('settled'))
      expect(stored()).not.toContain(SECRET)
      expect(stored()).not.toContain('img:new-image')
      expect(stored()).toContain(String(calls[0].request_id))
      // Reopening still shows the confirmed result.
      renderDialog(secret)
      expect(await screen.findByText('Saved. The sandbox is still stopped.')).toBeInTheDocument()
    })

    it('unresolved_attempt_body_is_dropped_after_the_window', async () => {
      vi.useFakeTimers({ shouldAdvanceTime: true, toFake: ['Date', 'setTimeout', 'clearTimeout'] })
      const secret = sb({ env: { A: SECRET } })
      serve([secret], [timeout])
      const { unmount } = renderDialog(secret)
      const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime })
      await changeImage(user, 'img:new-image')
      await checkOutcome()
      unmount()
      expect(stored()).toContain('img:new-image') // Check outcome still possible
      act(() => vi.advanceTimersByTime(23 * 3600_000))
      expect(stored()).not.toContain('img:new-image')
      expect(stored()).not.toContain(SECRET)
      renderDialog(secret)
      expect(await screen.findByText(/can no longer confirm the result/)).toBeInTheDocument()
    })
  })

  it('closing the dialog during the pre-save check sends nothing from that form', async () => {
    let releaseFirst: () => void = () => {}
    const firstRead = new Promise<void>((r) => (releaseFirst = r))
    const calls = serve([sb()], [timeout])
    let gets = 0
    server.use(
      http.get('/api/gw/:gw/sandboxes/:name', async () => {
        if (gets++ === 0) await firstRead
        return HttpResponse.json({ sandbox: sb() })
      }),
    )
    renderButtons()
    const user = userEvent.setup()
    await openEdit(user)
    await changeImage(user, 'img:first')
    await waitFor(() => expect(gets).toBe(1))
    await closeDialog(user)
    await openEdit(user)
    await changeImage(user, 'img:second')
    // Both checks share the held read (the query cache dedupes it).
    releaseFirst()
    await waitFor(() => expect(calls.length).toBeGreaterThanOrEqual(1))
    await new Promise((r) => setTimeout(r, 100))
    expect(calls).toHaveLength(1)
    expect(calls[0].image).toBe('img:second')
    expect(getAttempt(KEY)?.requestId).toBe(calls[0].request_id)
  })

  it('transmit settles only the attempt that is still stored', async () => {
    let releaseA: (r: Reply) => void = () => {}
    const heldA = new Promise<Reply>((r) => (releaseA = r))
    serve([sb()], [{ hold: heldA }, timeout])
    const qc = createQueryClient()
    const entry = (requestId: string, image: string) => ({
      gw: GW,
      workspace: 'default',
      target: { id: 'id-1', name: 'sb', resourceVersion: '7' },
      requestId,
      submittedAt: Date.now(),
      payload: {
        body: { name: 'sb', expected_resource_version: '7', image },
        original: {} as never,
      },
      status: 'in-flight' as const,
      mode: 'submit' as const,
    })
    const a = transmit(qc, KEY, entry('req-a', 'img:a'))
    await waitFor(() => expect(getAttempt(KEY)?.requestId).toBe('req-a'))
    await transmit(qc, KEY, entry('req-b', 'img:b'))
    expect(getAttempt(KEY)).toMatchObject({ requestId: 'req-b', status: 'settled' })
    releaseA(sb({ image: 'img:a', rv: '8' }))
    await a
    expect(getAttempt(KEY)).toMatchObject({ requestId: 'req-b', outcome: 'uncertain' })
  })

  it.each([
    ['a conflict', fail(409, 'Aborted', 'RESOURCE_VERSION_CONFLICT')],
    [
      'a rejection before the gateway',
      { fail: 403, body: { error: 'the WebUI runs in read-only mode' } },
    ],
  ])('%s after close and reopen keeps the submitted change in the form', async (_, answer) => {
    let release: (r: Reply) => void = () => {}
    const held = new Promise<Reply>((r) => (release = r))
    serve([sb(), sb(), sb({ rv: '8', env: { A: '1', B: '2' } })], [{ hold: held }])
    renderButtons()
    const user = userEvent.setup()
    await openEdit(user)
    await changeImage(user, 'img:mine')
    await screen.findByText('Waiting for the gateway…')
    await closeDialog(user)
    await openEdit(user)
    release(answer as Reply)
    await waitFor(() => expect(screen.getByLabelText('Image')).toBeVisible())
    expect(screen.getByLabelText('Image')).toHaveValue('img:mine')
    await waitFor(() => expect(save()).toBeEnabled())
  })

  it('a rejection before the gateway during Check outcome keeps the attempt', async () => {
    const calls = serve(
      [sb()],
      [timeout, { fail: 403, body: { error: 'the WebUI runs in read-only mode' } }],
    )
    renderDialog()
    const user = userEvent.setup()
    await changeImage(user)
    await user.click(await checkOutcome())
    expect(await screen.findByText(/The WebUI runs in read-only mode\./)).toBeInTheDocument()
    expect(await checkOutcome()).toBeEnabled()
    expect(screen.queryByRole('button', { name: 'Save changes' })).toBeNull()
    expect(getAttempt(KEY)?.requestId).toBe(calls[0].request_id)
  })

  it('a rejection before the gateway returns to editing', async () => {
    const calls = serve(
      [sb()],
      [{ fail: 403, body: { error: 'the WebUI runs in read-only mode' } }],
    )
    renderDialog()
    const user = userEvent.setup()
    await changeImage(user)
    expect(await screen.findByText('The WebUI runs in read-only mode.')).toBeInTheDocument()
    expect(screen.getByLabelText('Image')).toHaveValue('img:2')
    expect(screen.queryByRole('button', { name: 'Check outcome' })).toBeNull()
    expect(calls).toHaveLength(1)
  })

  it('a replay that returns a running sandbox offers no Start', async () => {
    serve([sb()], [sb({ phase: 'SANDBOX_PHASE_READY', image: 'img:2' })])
    renderDialog()
    const user = userEvent.setup()
    await changeImage(user)
    expect(await screen.findByText(/Ready/)).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Start now' })).toBeNull()
  })

  it('start now re-checks the sandbox', async () => {
    serve([sb(), sb({ phase: 'SANDBOX_PHASE_SUSPENDED' })], [sb({ image: 'img:2', rv: '8' })])
    renderDialog()
    const user = userEvent.setup()
    await changeImage(user)
    await user.click(await screen.findByRole('button', { name: 'Start now' }))
    const alert = await screen.findByRole('alertdialog')
    expect(within(alert).getByText(/retained memory is discarded/)).toBeInTheDocument()
  })

  it('sensitive gateway messages never reach the screen or a toast', async () => {
    serve([sb()], [fail(400, 'InvalidArgument', undefined, 'bad value SENTINEL-fake-secret-42')])
    renderDialog()
    const user = userEvent.setup()
    await changeImage(user)
    expect(await screen.findByText(/The gateway rejected a value\./)).toBeInTheDocument()
    expect(screen.queryByText(/SENTINEL/)).toBeNull()
    expect(await checkOutcome()).toBeInTheDocument()
  })
})
