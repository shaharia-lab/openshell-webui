import { describe, expect, it } from 'vitest'

import { ApiError, isPermissionDenied, isUnimplemented } from '../errors'

describe('gateway error helpers', () => {
  it('classifies shared gateway error codes', () => {
    expect(isUnimplemented(new ApiError('x', 501, 'Unimplemented'))).toBe(true)
    expect(isUnimplemented(new ApiError('x', 403, 'PermissionDenied'))).toBe(false)
    expect(isPermissionDenied(new ApiError('x', 403, 'PermissionDenied'))).toBe(true)
    expect(isUnimplemented(new TypeError('Failed to fetch'))).toBe(false)
    expect(isPermissionDenied(undefined)).toBe(false)
  })
})
