import { describe, expect, it } from 'vitest'

import { canStart, canStop, isReady, isTransitional, phaseLabel, phaseTone } from '../sandbox'
import type { SandboxPhase } from '@/gen/openshell'

describe('sandbox phases', () => {
  it('treats Suspending as transitional and Suspended as settled', () => {
    expect(isTransitional('SANDBOX_PHASE_SUSPENDING')).toBe(true)
    expect(isTransitional('SANDBOX_PHASE_SUSPENDED')).toBe(false)
    expect(phaseTone('SANDBOX_PHASE_SUSPENDING')).toBe('warning')
    expect(phaseTone('SANDBOX_PHASE_SUSPENDED')).toBe('neutral')
    expect(phaseLabel('SANDBOX_PHASE_SUSPENDED')).toBe('Suspended')
  })
  it('offers neither Start nor Stop on a suspending or suspended sandbox', () => {
    for (const phase of ['SANDBOX_PHASE_SUSPENDING', 'SANDBOX_PHASE_SUSPENDED'] as const) {
      const s = { status: { phase } }
      expect(canStart(s)).toBe(false)
      expect(canStop(s)).toBe(false)
      expect(isReady(s)).toBe(false)
    }
  })
  it('renders an unknown phase number as its raw value, neutral and settled', () => {
    const p = 13 as unknown as SandboxPhase // prost-reflect emits unknown enum values as numbers
    expect(phaseLabel(p)).toBe('13')
    expect(phaseTone(p)).toBe('neutral')
    expect(isTransitional(p)).toBe(false)
    expect(canStart({ status: { phase: p } })).toBe(false)
  })
})
