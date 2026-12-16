import { describe, expect, it } from 'vitest'

import {
  ApiError,
  classifyUpdateError,
  isPermissionDenied,
  isUnimplemented,
  lifecycleErrorText,
  SAFE_TEXT,
  safeErrorMessage,
  SANITIZED_ERROR,
  updateErrorText,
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

describe('sandbox update and lifecycle errors', () => {
  const e = (s: number, code?: string, reason?: string) => new ApiError('m', s, code, reason)

  it('classifies update errors by reason first, then code, conservatively', () => {
    expect(classifyUpdateError(e(409, 'Aborted', 'RESOURCE_VERSION_CONFLICT'))).toBe('conflict')
    expect(classifyUpdateError(e(409, 'Aborted'))).toBe('conflict')
    expect(classifyUpdateError(e(400, 'FailedPrecondition', 'REQUEST_OUTCOME_UNCERTAIN'))).toBe(
      'uncertain',
    )
    expect(classifyUpdateError(e(400, 'FailedPrecondition', 'REQUEST_ID_PAYLOAD_MISMATCH'))).toBe(
      'payload-mismatch',
    )
    expect(classifyUpdateError(e(400, 'FailedPrecondition', 'REQUEST_REPLAY_UNAVAILABLE'))).toBe(
      'replay-unavailable',
    )
    expect(classifyUpdateError(e(400, 'FailedPrecondition'))).toBe('uncertain')
    expect(classifyUpdateError(e(501, 'Unimplemented'))).toBe('unsupported')
    expect(classifyUpdateError(e(400, 'InvalidArgument'))).toBe('uncertain')
    expect(classifyUpdateError(e(504, 'DeadlineExceeded'))).toBe('uncertain')
    expect(classifyUpdateError(new TypeError('Failed to fetch'))).toBe('uncertain')
    expect(classifyUpdateError(e(403))).toBe('rejected-before-gateway')
    expect(classifyUpdateError(e(400))).toBe('rejected-before-gateway')
    expect(classifyUpdateError(e(502))).toBe('uncertain')
  })

  it('update error text never contains the gateway message', () => {
    expect(
      updateErrorText(new ApiError('SENTINEL-fake-secret-42', 400, 'InvalidArgument')),
    ).not.toContain('SENTINEL')
    expect(updateErrorText(new ApiError('SENTINEL', 400, 'InvalidArgument'))).toBe(
      SAFE_TEXT.invalid,
    )
    expect(updateErrorText(e(409, 'Aborted', 'RESOURCE_VERSION_CONFLICT'))).toBe(
      'This sandbox changed since you opened it.',
    )
    expect(updateErrorText(e(409, 'Aborted'))).toBe('This sandbox changed since you opened it.')
    expect(updateErrorText(e(400, 'FailedPrecondition', 'REQUEST_OUTCOME_UNCERTAIN'))).toBe(
      'The gateway accepted this update but has not confirmed it finished.',
    )
    expect(updateErrorText(e(400, 'FailedPrecondition', 'REQUEST_ID_PAYLOAD_MISMATCH'))).toBe(
      'This request ID was already used for a different update.',
    )
    expect(updateErrorText(e(400, 'FailedPrecondition', 'REQUEST_REPLAY_UNAVAILABLE'))).toBe(
      'The gateway can no longer confirm the result of this update.',
    )
    expect(updateErrorText(e(400, 'FailedPrecondition'))).toBe(
      'The gateway cannot apply this update to the sandbox in its current state.',
    )
    expect(updateErrorText(e(403, 'PermissionDenied'))).toBe(
      'You do not have permission to edit this sandbox.',
    )
    expect(updateErrorText(e(501, 'Unimplemented'))).toBe(
      'This gateway or its compute driver does not support this change.',
    )
    const unconfirmed = 'The WebUI could not confirm the result of the update.'
    expect(updateErrorText(e(504, 'DeadlineExceeded'))).toBe(unconfirmed)
    expect(updateErrorText(e(502))).toBe(unconfirmed)
    expect(updateErrorText(new TypeError('Failed to fetch'))).toBe(unconfirmed)
    expect(updateErrorText(new ApiError(SANITIZED_ERROR.readOnly, 403))).toBe(SAFE_TEXT.readOnly)
  })

  it('lifecycle error text is method-aware and fixed', () => {
    expect(
      lifecycleErrorText(
        'SuspendSandbox',
        new ApiError('gateway refused the request in its current state', 400, 'FailedPrecondition'),
      ),
    ).toMatch(/keep sandbox state/)
    expect(lifecycleErrorText('ResumeSandbox', new ApiError('x', 400, 'FailedPrecondition'))).toBe(
      'The gateway could not resume this sandbox in its current state.',
    )
    expect(
      lifecycleErrorText('ResumeSandbox', new ApiError('SENTINEL', 400, 'InvalidArgument')),
    ).toBe(SAFE_TEXT.invalid)
  })
})
