import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { toast } from 'sonner'
import { afterEach, describe, expect, it } from 'vitest'

import { SandboxLifecycleButtons } from '../lifecycle-buttons'
import type { Sandbox } from '@/gen/openshell'
import { renderApp } from '@/test/render'
import { GW, server, setSession } from '@/test/server'

afterEach(() => {
  toast.dismiss()
})

const lifecycleSandbox = (
  phase: string,
  o: Partial<{ id: string; pending: boolean; name: string }> = {},
): Sandbox =>
  ({
    metadata: {
      id: o.id ?? 'id-1',
      name: o.name ?? 'web',
      workspace: 'default',
      resource_version: '7',
    },
    spec: { template: { image: 'img:1' }, command: ['sleep', 'infinity'], environment: {} },
    status: { phase, provisioning: { driver_operation_pending: o.pending ?? false } },
  }) as Sandbox

/** Serves `fresh` for the sandbox GET and records calls; returns the call log. */
function setup(rendered: Sandbox, fresh: Sandbox = rendered) {
  const calls: Record<string, unknown[]> = {}
  server.use(
    http.get('/api/gw/:gw/sandboxes/:name', () => HttpResponse.json({ sandbox: fresh })),
    http.post('/api/gw/:gw/call/:method', async ({ request, params }) => {
      ;(calls[params.method as string] ??= []).push(await request.json())
      return HttpResponse.json({ sandbox: fresh })
    }),
  )
  const view = renderApp(<SandboxLifecycleButtons gw={GW} sandbox={rendered} />)
  return { calls, ...view }
}

const button = (name: RegExp | string) => screen.getByRole('button', { name })
const enabled = (name: RegExp | string) =>
  waitFor(() => expect(screen.getByRole('button', { name })).toBeEnabled())

describe('SandboxLifecycleButtons', () => {
  it('offers Suspend and Stop on a ready sandbox and suspends', async () => {
    const { calls } = setup(lifecycleSandbox('SANDBOX_PHASE_READY'))
    const user = userEvent.setup()
    await enabled('Suspend')
    expect(button('Stop')).toBeEnabled()
    expect(button('Suspend')).toHaveAttribute('title', expect.stringMatching(/terminal sessions/))
    await user.click(button('Suspend'))
    expect(await screen.findByText('Suspending web.')).toBeInTheDocument()
    expect(calls.SuspendSandbox).toEqual([{ name: 'web' }])
  })

  it('resume sends restart_if_restore_fails false by default', async () => {
    const { calls } = setup(lifecycleSandbox('SANDBOX_PHASE_SUSPENDED'))
    const user = userEvent.setup()
    await enabled('Resume')
    expect(button('Start')).toBeEnabled()
    await user.click(button('Resume'))
    const dialog = await screen.findByRole('dialog')
    expect(
      within(dialog).getByRole('checkbox', { name: 'Restart if restore fails' }),
    ).not.toBeChecked()
    expect(within(dialog).queryByText(/retained memory is discarded/)).toBeNull()
    await user.click(within(dialog).getByRole('button', { name: 'Resume sandbox' }))
    await waitFor(() =>
      expect(calls.ResumeSandbox).toEqual([{ name: 'web', restart_if_restore_fails: false }]),
    )
  })

  it('resume with the checkbox shows the memory-loss warning and sends true', async () => {
    const { calls } = setup(lifecycleSandbox('SANDBOX_PHASE_SUSPENDED'))
    const user = userEvent.setup()
    await enabled('Resume')
    await user.click(button('Resume'))
    const dialog = await screen.findByRole('dialog')
    await user.click(within(dialog).getByRole('checkbox', { name: 'Restart if restore fails' }))
    expect(within(dialog).getByText(/retained memory is discarded/)).toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: 'Resume sandbox' }))
    await waitFor(() =>
      expect(calls.ResumeSandbox).toEqual([{ name: 'web', restart_if_restore_fails: true }]),
    )
  })

  it('start re-checks a stale phase and asks before discarding memory', async () => {
    const { calls } = setup(
      lifecycleSandbox('SANDBOX_PHASE_STOPPED'),
      lifecycleSandbox('SANDBOX_PHASE_SUSPENDED'),
    )
    const user = userEvent.setup()
    await enabled('Start')
    await user.click(button('Start'))
    const alert = await screen.findByRole('alertdialog')
    expect(within(alert).getByText(/retained memory is discarded/)).toBeInTheDocument()
    expect(within(alert).getByText(/Resume/)).toBeInTheDocument()
    await user.click(within(alert).getByRole('button', { name: 'Cancel' }))
    await waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull())
    expect(calls.StartSandbox).toBeUndefined()

    await user.click(button('Start'))
    await user.click(await screen.findByRole('button', { name: 'Start and discard memory' }))
    await waitFor(() => expect(calls.StartSandbox).toEqual([{ name: 'web' }]))
  })

  describe('the clean-boot confirmation re-checks before StartSandbox', () => {
    /** The first GET shows a suspended sandbox; every later one shows `later`. */
    async function confirmCleanBoot(later: Sandbox) {
      const suspended = lifecycleSandbox('SANDBOX_PHASE_SUSPENDED')
      const { calls } = setup(lifecycleSandbox('SANDBOX_PHASE_STOPPED'), suspended)
      let gets = 0
      server.use(
        http.get('/api/gw/:gw/sandboxes/:name', () =>
          HttpResponse.json({ sandbox: gets++ === 0 ? suspended : later }),
        ),
      )
      const user = userEvent.setup()
      await enabled('Start')
      await user.click(button('Start'))
      await user.click(await screen.findByRole('button', { name: 'Start and discard memory' }))
      await waitFor(() => expect(screen.queryByRole('alertdialog')).toBeNull())
      expect(gets).toBe(2)
      return calls
    }

    it('start_confirmation_rechecks_sandbox_identity', async () => {
      const calls = await confirmCleanBoot(
        lifecycleSandbox('SANDBOX_PHASE_SUSPENDED', { id: 'id-2' }),
      )
      expect(await screen.findByText(/deleted and recreated/)).toBeInTheDocument()
      expect(calls.StartSandbox).toBeUndefined()
    })

    it('start_confirmation_rejects_changed_phase', async () => {
      const calls = await confirmCleanBoot(lifecycleSandbox('SANDBOX_PHASE_READY'))
      expect(await screen.findByText(/web is now Ready; nothing was started/)).toBeInTheDocument()
      expect(calls.StartSandbox).toBeUndefined()
    })

    it('start_confirmation_rejects_pending_operation', async () => {
      const calls = await confirmCleanBoot(
        lifecycleSandbox('SANDBOX_PHASE_SUSPENDED', { pending: true }),
      )
      expect(await screen.findByText(/still pending; nothing was started/)).toBeInTheDocument()
      expect(calls.StartSandbox).toBeUndefined()
    })
  })

  it('suspend re-checks the phase first', async () => {
    const { calls } = setup(
      lifecycleSandbox('SANDBOX_PHASE_READY'),
      lifecycleSandbox('SANDBOX_PHASE_STOPPED'),
    )
    const user = userEvent.setup()
    await enabled('Suspend')
    await user.click(button('Suspend'))
    expect(await screen.findByText(/web is now Stopped; nothing was sent/)).toBeInTheDocument()
    expect(calls.SuspendSandbox).toBeUndefined()
  })

  it('resume refuses a recreated sandbox', async () => {
    const { calls } = setup(
      lifecycleSandbox('SANDBOX_PHASE_SUSPENDED'),
      lifecycleSandbox('SANDBOX_PHASE_SUSPENDED', { id: 'id-2' }),
    )
    const user = userEvent.setup()
    await enabled('Resume')
    await user.click(button('Resume'))
    const dialog = await screen.findByRole('dialog')
    await user.click(within(dialog).getByRole('button', { name: 'Resume sandbox' }))
    expect(await screen.findByText(/deleted and recreated/)).toBeInTheDocument()
    expect(calls.ResumeSandbox).toBeUndefined()
  })

  it('start refuses a recreated sandbox', async () => {
    const { calls } = setup(
      lifecycleSandbox('SANDBOX_PHASE_STOPPED'),
      lifecycleSandbox('SANDBOX_PHASE_STOPPED', { id: 'id-2' }),
    )
    const user = userEvent.setup()
    await enabled('Start')
    await user.click(button('Start'))
    expect(await screen.findByText(/deleted and recreated/)).toBeInTheDocument()
    expect(calls.StartSandbox).toBeUndefined()
  })

  it('a pending operation disables start, stop and edit', async () => {
    setup(lifecycleSandbox('SANDBOX_PHASE_STOPPED', { pending: true }))
    expect(await screen.findByText(/still pending/)).toBeInTheDocument()
    await waitFor(() => expect(button('Start')).toBeDisabled())
    expect(button('Edit')).toBeDisabled()
  })

  it('lifecycle buttons are disabled while an action is in flight', async () => {
    let release: () => void = () => {}
    const gate = new Promise<void>((r) => (release = r))
    const ready = lifecycleSandbox('SANDBOX_PHASE_READY')
    setup(ready)
    server.use(
      http.post('/api/gw/:gw/call/SuspendSandbox', async () => {
        await gate
        return HttpResponse.json({ sandbox: ready })
      }),
    )
    const user = userEvent.setup()
    await enabled('Suspend')
    await user.click(button('Suspend'))
    await waitFor(() => expect(button('Stop')).toBeDisabled())
    expect(button('Suspend')).toBeDisabled()
    release()
    await enabled('Stop')
  })

  it('an unimplemented suspend disables the action without an error toast', async () => {
    setup(lifecycleSandbox('SANDBOX_PHASE_READY'))
    server.use(
      http.post('/api/gw/:gw/call/SuspendSandbox', () =>
        HttpResponse.json(
          { error: 'not supported by this gateway', code: 'Unimplemented' },
          { status: 501 },
        ),
      ),
    )
    const user = userEvent.setup()
    await enabled('Suspend')
    await user.click(button('Suspend'))
    await waitFor(() => expect(button('Suspend')).toBeDisabled())
    expect(screen.queryByText(/not supported/)).toBeNull()
    expect(screen.queryByText(/failed/i)).toBeNull()
    expect(button('Stop')).toBeEnabled()
  })

  it('a driver refusal shows fixed text and keeps the action', async () => {
    setup(lifecycleSandbox('SANDBOX_PHASE_READY'))
    server.use(
      http.post('/api/gw/:gw/call/SuspendSandbox', () =>
        HttpResponse.json(
          { error: 'gateway refused the request in its current state', code: 'FailedPrecondition' },
          { status: 400 },
        ),
      ),
    )
    const user = userEvent.setup()
    await enabled('Suspend')
    await user.click(button('Suspend'))
    expect(await screen.findByText(/keep sandbox state/)).toBeInTheDocument()
    await enabled('Suspend')
  })

  it('offers Edit only on a stopped sandbox without a pending operation', async () => {
    const { unmount } = setup(lifecycleSandbox('SANDBOX_PHASE_STOPPED'))
    await enabled('Edit')
    unmount()
    const ready = setup(lifecycleSandbox('SANDBOX_PHASE_READY'))
    await enabled('Suspend')
    expect(screen.queryByRole('button', { name: 'Edit' })).toBeNull()
    ready.unmount()
    setup(lifecycleSandbox('SANDBOX_PHASE_STOPPED', { pending: true }))
    expect(await screen.findByText(/still pending/)).toBeInTheDocument()
    await waitFor(() => expect(button('Edit')).toBeDisabled())
  })

  it('edit is disabled in read-only mode', async () => {
    setSession({ read_only: true })
    setup(lifecycleSandbox('SANDBOX_PHASE_STOPPED'))
    await screen.findByRole('button', { name: 'Edit' })
    await waitFor(() => expect(button('Edit')).toBeDisabled())
  })

  it('lifecycle buttons are disabled in read-only mode', async () => {
    setSession({ read_only: true })
    setup(lifecycleSandbox('SANDBOX_PHASE_READY'))
    await screen.findByRole('button', { name: 'Suspend' })
    // Read-only takes effect once the session loads.
    await waitFor(() => expect(button('Suspend')).toBeDisabled())
    expect(button('Stop')).toBeDisabled()
  })
})
