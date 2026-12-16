import type { Tone } from '@/components/common/status-badge'
import type { Sandbox, SandboxPhase } from '@/gen/openshell'
import { enumLabel } from './format'

const PHASE_TONE: Partial<Record<SandboxPhase, Tone>> = {
  SANDBOX_PHASE_READY: 'success',
  SANDBOX_PHASE_PROVISIONING: 'info',
  SANDBOX_PHASE_STARTING: 'info',
  SANDBOX_PHASE_STOPPING: 'warning',
  SANDBOX_PHASE_DELETING: 'warning',
  SANDBOX_PHASE_SUSPENDING: 'warning',
  SANDBOX_PHASE_SUSPENDED: 'neutral',
  SANDBOX_PHASE_STOPPED: 'neutral',
  SANDBOX_PHASE_COMPLETED: 'neutral',
  SANDBOX_PHASE_ERROR: 'danger',
  SANDBOX_PHASE_UNKNOWN: 'danger',
}

const TRANSITIONAL = new Set<SandboxPhase>([
  'SANDBOX_PHASE_PROVISIONING',
  'SANDBOX_PHASE_STARTING',
  'SANDBOX_PHASE_STOPPING',
  'SANDBOX_PHASE_DELETING',
  'SANDBOX_PHASE_SUSPENDING',
])

export const sandboxPhase = (s?: Sandbox): SandboxPhase =>
  s?.status?.phase ?? 'SANDBOX_PHASE_UNKNOWN'

export const phaseLabel = (p: SandboxPhase) => enumLabel(p, 'SANDBOX_PHASE_') || 'Unknown'
export const phaseTone = (p: SandboxPhase): Tone => PHASE_TONE[p] ?? 'neutral'
export const isTransitional = (p: SandboxPhase) => TRANSITIONAL.has(p)

export const isReady = (s?: Sandbox) => sandboxPhase(s) === 'SANDBOX_PHASE_READY'
export const isSuspended = (s?: Sandbox) => sandboxPhase(s) === 'SANDBOX_PHASE_SUSPENDED'

/**
 * A compute-driver operation (e.g. an accepted update) has not settled. The
 * gateway completes or recovers it on its own. `driver_operation_id` stays
 * after settlement, so only this flag counts.
 */
export const hasPendingOperation = (s?: Sandbox) =>
  s?.status?.provisioning?.driver_operation_pending === true

/** The text shown while a driver operation is pending. */
export const PENDING_OPERATION_REASON =
  'An earlier operation on this sandbox is still pending. The gateway completes or recovers it automatically.'

/**
 * Stopped sandboxes (and ones whose process ended) can be started again.
 * Suspended is deliberately absent: Start would discard its retained memory.
 */
export const canStart = (s?: Sandbox) =>
  !hasPendingOperation(s) &&
  ['SANDBOX_PHASE_STOPPED', 'SANDBOX_PHASE_COMPLETED', 'SANDBOX_PHASE_ERROR'].includes(
    sandboxPhase(s),
  )

export const canStop = (s?: Sandbox) =>
  !hasPendingOperation(s) &&
  ['SANDBOX_PHASE_READY', 'SANDBOX_PHASE_STARTING', 'SANDBOX_PHASE_PROVISIONING'].includes(
    sandboxPhase(s),
  )

/** Suspend keeps a Ready sandbox's memory. */
export const canSuspend = (s?: Sandbox) => isReady(s)
export const canResume = (s?: Sandbox) => isSuspended(s)

/** Only a Stopped sandbox with nothing pending can be edited. */
export const canEdit = (s?: Sandbox) =>
  sandboxPhase(s) === 'SANDBOX_PHASE_STOPPED' && !hasPendingOperation(s)

export const sandboxName = (s?: Sandbox) => s?.metadata?.name ?? ''
export const sandboxWorkspace = (s?: Sandbox) => s?.metadata?.workspace || 'default'

/** Identifies a sandbox: names are unique within a workspace. */
export interface SandboxRef {
  workspace: string
  name: string
}

export const refOf = (s: Sandbox): SandboxRef => ({
  workspace: sandboxWorkspace(s),
  name: sandboxName(s),
})

/** Route of a sandbox's detail page. */
export const sandboxHref = (s: Sandbox | SandboxRef, tab?: string) => {
  const { workspace: ws, name } = 'name' in s ? s : refOf(s)
  return `/sandboxes/${encodeURIComponent(ws)}/${encodeURIComponent(name)}${tab ? `/${tab}` : ''}`
}
