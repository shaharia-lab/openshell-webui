import { act, renderHook } from '@testing-library/react'
import { describe, expect, it } from 'vitest'

import {
  markUnsupported,
  markWorkloadUnsupported,
  resetUnsupported,
  UNSUPPORTED_REASON,
  useUnsupported,
  useWorkloadUnsupported,
} from '../unsupported'

describe('unsupported lifecycle features', () => {
  it('remembers unsupported features per gateway and workload support per sandbox', () => {
    const { result } = renderHook(() => ({
      aUpdate: useUnsupported('a', 'update'),
      bUpdate: useUnsupported('b', 'update'),
      aSuspend: useUnsupported('a', 'suspend'),
      x: useWorkloadUnsupported('a', { workspace: 'default', name: 'x' }),
      y: useWorkloadUnsupported('a', { workspace: 'default', name: 'y' }),
      xOther: useWorkloadUnsupported('b', { workspace: 'default', name: 'x' }),
    }))
    expect(result.current.aUpdate).toBe(false)
    act(() => markUnsupported('a', 'update'))
    expect(result.current.aUpdate).toBe(true)
    expect(result.current.bUpdate).toBe(false)
    act(() => markWorkloadUnsupported('a', { workspace: 'default', name: 'x' }))
    expect(result.current).toEqual({
      aUpdate: true,
      bUpdate: false,
      aSuspend: false,
      x: true,
      y: false,
      xOther: false,
    })
    act(() => resetUnsupported())
    expect(result.current.aUpdate).toBe(false)
    expect(result.current.x).toBe(false)
  })

  it('is never persisted', () => {
    markUnsupported('a', 'suspend')
    expect(localStorage.length).toBe(0)
    expect(sessionStorage.length).toBe(0)
    expect(UNSUPPORTED_REASON.update).toBe('This gateway does not support editing sandboxes.')
  })
})
