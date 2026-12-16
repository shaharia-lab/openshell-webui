import { describe, expect, it } from 'vitest'

import type { Sandbox, SandboxPhase } from '@/gen/openshell'
import {
  canEdit,
  canResume,
  canStart,
  canStop,
  canSuspend,
  hasPendingOperation,
  isSuspended,
} from '../sandbox'

const sb = (phase: SandboxPhase, pending: boolean): Sandbox => ({
  status: { phase, provisioning: { driver_operation_pending: pending } },
})

describe('sandbox lifecycle predicates', () => {
  it.each([
    ['SANDBOX_PHASE_READY', false, { suspend: true, resume: false, edit: false, start: false }],
    ['SANDBOX_PHASE_SUSPENDED', false, { suspend: false, resume: true, edit: false, start: false }],
    ['SANDBOX_PHASE_STOPPED', false, { suspend: false, resume: false, edit: true, start: true }],
    ['SANDBOX_PHASE_STOPPED', true, { suspend: false, resume: false, edit: false, start: false }],
  ] as const)('%s (pending %s) offers the right actions', (phase, pending, want) => {
    const s = sb(phase, pending)
    expect({
      suspend: canSuspend(s),
      resume: canResume(s),
      edit: canEdit(s),
      start: canStart(s),
    }).toEqual(want)
  })

  it('a pending operation blocks stop and is detected only by driver_operation_pending', () => {
    expect(canStop(sb('SANDBOX_PHASE_READY', false))).toBe(true)
    expect(canStop(sb('SANDBOX_PHASE_READY', true))).toBe(false)
    expect(hasPendingOperation(sb('SANDBOX_PHASE_READY', true))).toBe(true)
    expect(
      hasPendingOperation({
        status: { phase: 'SANDBOX_PHASE_STOPPED', provisioning: { driver_operation_id: 'op-1' } },
      }),
    ).toBe(false)
    expect(hasPendingOperation(undefined)).toBe(false)
    expect(isSuspended(sb('SANDBOX_PHASE_SUSPENDED', false))).toBe(true)
    expect(isSuspended(sb('SANDBOX_PHASE_SUSPENDING', false))).toBe(false)
  })
})
