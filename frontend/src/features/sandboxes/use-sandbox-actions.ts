import { useMutationState, useQueryClient, type QueryClient } from '@tanstack/react-query'
import { toast } from 'sonner'
import { create } from 'zustand'

import { useInFlightAttempts } from './edit/attempt-store'
import { api } from '@/api/client'
import { ApiError, errorMessage, isUnimplemented, lifecycleErrorText } from '@/api/errors'
import { useRpc, type RpcVars } from '@/api/mutations'
import { qk, sandboxPath } from '@/api/queries'
import { useConfirm } from '@/components/common/confirm-context'
import type * as pb from '@/gen/openshell'
import {
  canResume,
  canStart,
  canSuspend,
  hasPendingOperation,
  isSuspended,
  phaseLabel,
  sandboxPhase,
  type SandboxRef,
} from '@/lib/sandbox'
import { markUnsupported } from '@/lib/unsupported'

/** A sandbox reference, with the id the caller saw when it has one. */
export type CheckedRef = SandboxRef & { id?: string }

/**
 * Re-reads a sandbox from the gateway with a request of its own, ignoring the
 * cache and never joining a read already in flight (background polling may
 * have started one before the user confirmed). The cached sandbox query is
 * updated too. `undefined` when it no longer exists.
 */
export async function fetchSandboxFresh(
  qc: QueryClient,
  gw: string,
  ref: SandboxRef,
): Promise<pb.Sandbox | undefined> {
  const path = sandboxPath(ref.name)
  const params = { workspace: ref.workspace }
  const queryFn = () => api.get<pb.SandboxResponse>(gw, path, params)
  let res: pb.SandboxResponse
  try {
    res = await queryFn()
  } catch (err) {
    if (err instanceof ApiError && err.isNotFound) return undefined
    throw err
  }
  // Same options as useSandbox, set as fetchQuery would before writing: the
  // write then keeps an own `__proto__` map key intact.
  const options = qc.defaultQueryOptions({
    queryKey: qk.gwRead(gw, path, params),
    queryFn,
    structuralSharing: false,
  })
  qc.getQueryCache().build(qc, options).setOptions(options)
  qc.setQueryData(options.queryKey, res)
  return res.sandbox
}

export const MEMORY_LOSS_WARNING =
  'Its retained memory is discarded: running processes and anything held only in memory are lost. Files are kept.'

export const SUSPEND_DESCRIPTION =
  'Freezes the sandbox and keeps its memory. Open terminal sessions disconnect.'
export const BUSY_REASON = 'Another action on this sandbox is in progress.'

/** Phases Start applies to without discarding anything (Suspended is absent: it would). */
export const STARTABLE_PHASES: readonly string[] = [
  'SANDBOX_PHASE_STOPPED',
  'SANDBOX_PHASE_COMPLETED',
  'SANDBOX_PHASE_ERROR',
]

const LIFECYCLE_METHODS = ['StartSandbox', 'StopSandbox', 'SuspendSandbox', 'ResumeSandbox']

const refKey = (gw: string, ref: SandboxRef) => `${gw}\0${ref.workspace}\0${ref.name}`

/** Lifecycle actions between their click and their gateway call (the fresh check). */
const useChecking = create<{ keys: ReadonlySet<string> }>()(() => ({ keys: new Set() }))
const setChecking = (key: string, on: boolean) =>
  useChecking.setState((s) => {
    const keys = new Set(s.keys)
    if (on) keys.add(key)
    else keys.delete(key)
    return { keys }
  })

/** Why a write was not sent, or null when the fresh sandbox matches. */
function staleReason(
  ref: CheckedRef,
  fresh: pb.Sandbox | undefined,
  verb: 'sent' | 'started',
): string | null {
  if (!fresh) return `${ref.name} no longer exists.`
  if (ref.id && fresh.metadata?.id !== ref.id)
    return `${ref.name} was deleted and recreated; nothing was ${verb}.`
  if (hasPendingOperation(fresh))
    return `An operation on ${ref.name} is still pending; nothing was ${verb}.`
  return null
}

const phaseChanged = (ref: SandboxRef, fresh: pb.Sandbox, verb: 'sent' | 'started') =>
  `${ref.name} is now ${phaseLabel(sandboxPhase(fresh))}; nothing was ${verb}.`

/**
 * Start, stop, suspend, resume and delete for a sandbox. Suspend, Resume and
 * Start re-read the sandbox first and send nothing when it was recreated, its
 * phase changed or an operation is pending (this narrows the race; the
 * gateway has no identity precondition on these calls).
 */
export function useSandboxActions(gw: string) {
  const qc = useQueryClient()
  const confirm = useConfirm()
  const start = useRpc(gw, 'StartSandbox', { success: (_, v) => `Starting ${v.body.name}.` })
  const stop = useRpc(gw, 'StopSandbox', {
    toastErrors: false,
    success: (_, v) => `Stopping ${v.body.name}.`,
  })
  const suspendRpc = useRpc(gw, 'SuspendSandbox', {
    toastErrors: false,
    success: (_, v) => `Suspending ${v.body.name}.`,
  })
  const resumeRpc = useRpc(gw, 'ResumeSandbox', {
    toastErrors: false,
    success: (_, v) => `Resuming ${v.body.name}.`,
  })
  const del = useRpc(gw, 'DeleteSandbox', {
    toastErrors: false,
    success: (_, v) => `Deleting ${v.body.name}.`,
  })

  const inFlight = useMutationState({
    filters: {
      status: 'pending',
      predicate: (m) =>
        m.options.mutationKey?.[0] === 'rpc' &&
        m.options.mutationKey?.[1] === gw &&
        LIFECYCLE_METHODS.includes(String(m.options.mutationKey?.[2])),
    },
    select: (m) => m.state.variables as RpcVars<'StartSandbox'> | undefined,
  })
  const checking = useChecking((s) => s.keys)
  const updating = useInFlightAttempts(gw)

  /** Runs the fresh check; resolves the fresh sandbox, or undefined after telling why not. */
  const check = async (ref: CheckedRef, verb: 'sent' | 'started') => {
    const key = refKey(gw, ref)
    setChecking(key, true)
    try {
      const fresh = await fetchSandboxFresh(qc, gw, ref)
      const why = staleReason(ref, fresh, verb)
      if (why) {
        void qc.invalidateQueries({ queryKey: qk.gw(gw) })
        toast.warning(why)
        return undefined
      }
      return fresh
    } catch (err) {
      toast.error(`Could not check ${ref.name}`, { description: errorMessage(err) })
      return undefined
    } finally {
      setChecking(key, false)
    }
  }

  const doStart = (ref: SandboxRef) =>
    start.mutateAsync({ ws: ref.workspace, body: { name: ref.name } })

  return {
    /**
     * Any lifecycle write for this sandbox is being checked or is in flight,
     * including an UpdateSandbox attempt unless `includeUpdate` is false (Edit
     * stays available to show the attempt's progress).
     */
    busy: (ref: SandboxRef, includeUpdate = true) =>
      checking.has(refKey(gw, ref)) ||
      inFlight.some((v) => v?.ws === ref.workspace && v?.body?.name === ref.name) ||
      (includeUpdate && updating.split('\n').includes(`${ref.workspace}\0${ref.name}`)),
    startChecked: async (ref: CheckedRef): Promise<void> => {
      const fresh = await check(ref, 'started')
      if (!fresh) return
      if (isSuspended(fresh)) {
        confirm({
          title: `Start ${ref.name} from a clean boot?`,
          description: `${MEMORY_LOSS_WARNING} Use Resume to keep it.`,
          confirmLabel: 'Start and discard memory',
          destructive: true,
          // The confirmation can stay open for a while: check again right
          // before sending, against the sandbox the user confirmed for.
          onConfirm: async () => {
            const again = await check({ ...ref, id: ref.id ?? fresh.metadata?.id }, 'started')
            if (!again) return
            if (!isSuspended(again)) {
              void qc.invalidateQueries({ queryKey: qk.gw(gw) })
              toast.warning(phaseChanged(ref, again, 'started'))
              return
            }
            await doStart(ref)
          },
        })
        return
      }
      if (!canStart(fresh)) {
        void qc.invalidateQueries({ queryKey: qk.gw(gw) })
        toast.warning(phaseChanged(ref, fresh, 'started'))
        return
      }
      await doStart(ref).catch(() => {}) // useRpc toasts the error
    },
    suspend: async (ref: CheckedRef): Promise<void> => {
      const fresh = await check(ref, 'sent')
      if (!fresh) return
      if (!canSuspend(fresh)) {
        void qc.invalidateQueries({ queryKey: qk.gw(gw) })
        toast.warning(phaseChanged(ref, fresh, 'sent'))
        return
      }
      try {
        await suspendRpc.mutateAsync({ ws: ref.workspace, body: { name: ref.name } })
      } catch (err) {
        if (isUnimplemented(err)) markUnsupported(gw, 'suspend')
        else toast.error(lifecycleErrorText('SuspendSandbox', err))
      }
    },
    /**
     * Resumes a suspended sandbox. A refusal by the gateway is thrown as an
     * Error with fixed text, for the dialog to show; a stale sandbox or an
     * unsupported gateway resolves (after a toast, or silently).
     */
    resume: async (ref: CheckedRef, restartIfRestoreFails: boolean): Promise<void> => {
      const fresh = await check(ref, 'sent')
      if (!fresh) return
      if (!canResume(fresh)) {
        void qc.invalidateQueries({ queryKey: qk.gw(gw) })
        toast.warning(phaseChanged(ref, fresh, 'sent'))
        return
      }
      try {
        await resumeRpc.mutateAsync({
          ws: ref.workspace,
          body: { name: ref.name, restart_if_restore_fails: restartIfRestoreFails },
        })
      } catch (err) {
        if (isUnimplemented(err)) {
          markUnsupported(gw, 'resume')
          return
        }
        throw new Error(lifecycleErrorText('ResumeSandbox', err), { cause: err })
      }
    },
    stop: ({ workspace, name }: SandboxRef) =>
      confirm({
        title: `Stop ${name}?`,
        description:
          'The main process stops. The sandbox and its files are kept, and you can start it again.',
        confirmLabel: 'Stop sandbox',
        onConfirm: () => stop.mutateAsync({ ws: workspace, body: { name } }),
      }),
    remove: ({ workspace, name }: SandboxRef, onDeleted?: () => void) =>
      confirm({
        title: `Delete sandbox ${name}?`,
        description:
          'This removes the sandbox, its files and its exposed services. You cannot undo this.',
        confirmLabel: 'Delete sandbox',
        destructive: true,
        typeToConfirm: name,
        onConfirm: async () => {
          await del.mutateAsync({ ws: workspace, body: { name } })
          onDeleted?.()
        },
      }),
  }
}
