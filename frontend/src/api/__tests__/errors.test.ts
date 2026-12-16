import { describe, expect, it } from 'vitest'

import {
  ApiError,
  isPermissionDenied,
  isUnimplemented,
  SAFE_TEXT,
  safeErrorMessage,
  SANITIZED_ERROR,
} from '../errors'
import fixture from '../sanitized-errors.json'

describe('gateway error helpers', () => {
  it('classifies shared gateway error codes', () => {
    expect(isUnimplemented(new ApiError('x', 501, 'Unimplemented'))).toBe(true)
    expect(isUnimplemented(new ApiError('x', 403, 'PermissionDenied'))).toBe(false)
    expect(isPermissionDenied(new ApiError('x', 403, 'PermissionDenied'))).toBe(true)
    expect(isUnimplemented(new TypeError('Failed to fetch'))).toBe(false)
    expect(isPermissionDenied(undefined)).toBe(false)
  })
})

describe('safe error messages', () => {
  it('uses the backend fixed texts from the shared fixture', () => {
    expect(SANITIZED_ERROR).toEqual(fixture)
    // every generic backend key except 'other' has a user-facing sentence
    expect(Object.keys(SAFE_TEXT).sort()).toEqual(
      [
        'conflict',
        'outcomeUncertain',
        'requestIdMismatch',
        'invalid',
        'precondition',
        'exists',
        'notFound',
        'limit',
        'denied',
        'unauthenticated',
        'unsupported',
        'invalidBody',
        'readOnly',
      ].sort(),
    )
  })

  it('safe messages use the reason first, then the code, never the message', () => {
    const e = (s: number, code?: string, reason?: string) =>
      new ApiError('SENTINEL-fake-secret-42', s, code, reason)
    expect(safeErrorMessage(e(400, 'FailedPrecondition', 'REQUEST_OUTCOME_UNCERTAIN'))).toBe(
      SAFE_TEXT.outcomeUncertain,
    )
    expect(safeErrorMessage(e(409, 'Aborted'))).toBe(SAFE_TEXT.conflict)
    expect(safeErrorMessage(e(400, 'InvalidArgument', 'SOMETHING_NEW'))).toBe(SAFE_TEXT.invalid)
    expect(safeErrorMessage(e(403, 'PermissionDenied'))).toBe(SAFE_TEXT.denied)
    expect(safeErrorMessage(e(503, 'Unavailable'))).toBe(
      'The request failed (HTTP 503, Unavailable).',
    )
    expect(safeErrorMessage(new ApiError(SANITIZED_ERROR.readOnly, 403))).toBe(SAFE_TEXT.readOnly)
    expect(safeErrorMessage(new ApiError(SANITIZED_ERROR.invalidBody, 400))).toBe(
      SAFE_TEXT.invalidBody,
    )
    expect(safeErrorMessage(new TypeError('SENTINEL-fake-secret-42'))).toBe('The request failed.')
    for (const err of [e(400, 'InvalidArgument'), e(502), new Error('SENTINEL-fake-secret-42')])
      expect(safeErrorMessage(err)).not.toContain('SENTINEL')
  })

  it('a feature-specific text comes first', () => {
    const specific = (err: ApiError) =>
      err.code === 'FailedPrecondition' ? 'Feature text.' : undefined
    expect(safeErrorMessage(new ApiError('m', 400, 'FailedPrecondition'), specific)).toBe(
      'Feature text.',
    )
    expect(safeErrorMessage(new ApiError('m', 400, 'InvalidArgument'), specific)).toBe(
      SAFE_TEXT.invalid,
    )
  })
})
