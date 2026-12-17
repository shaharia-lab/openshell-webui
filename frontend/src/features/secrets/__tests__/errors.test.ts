import { describe, expect, it } from 'vitest'

import { createSecretErrorText, secretErrorMessage, secretErrorText } from '../errors'
import { ApiError, SAFE_TEXT, SANITIZED_ERROR } from '@/api/errors'

const VALUE = 'not-a-real-secret-9c1e'
const fp = (msg: string) => new ApiError(msg, 400, 'FailedPrecondition')

describe('secretErrorText', () => {
  it('maps every secret row to its sentence and leaves the rest to PR 1', () => {
    expect(secretErrorText(fp(SANITIZED_ERROR.secretStale))).toBe(
      'This secret changed since you opened it. Close and reopen to edit the latest version.',
    )
    expect(secretErrorText(new ApiError(SANITIZED_ERROR.conflict, 409, 'Aborted'))).toBe(
      'This secret changed since you opened it. Close and reopen to edit the latest version.',
    )
    expect(secretErrorText(fp(SANITIZED_ERROR.secretInUse))).toBe(
      'This secret is used by a provider refresh configuration. Remove or replace those references before deleting it.',
    )
    expect(secretErrorText(fp(SANITIZED_ERROR.noStorage))).toBe(
      'This gateway has no credential storage configured, so it cannot store secrets.',
    )
    expect(secretErrorText(new ApiError(SANITIZED_ERROR.invalid, 400, 'InvalidArgument'))).toBe(
      'The gateway rejected the input. Check the name, description (max 1024 bytes), labels, value (max 8192 bytes) and endpoints.',
    )
    expect(secretErrorText(new ApiError(SANITIZED_ERROR.exists, 409, 'AlreadyExists'))).toBe(
      'A secret with this name already exists in this workspace.',
    )
    expect(secretErrorText(new ApiError(SANITIZED_ERROR.limit, 429, 'ResourceExhausted'))).toBe(
      'This workspace has reached its secret limit.',
    )
    expect(secretErrorText(new ApiError(SANITIZED_ERROR.namedOnly, 400))).toBe(
      'Pick one workspace first.',
    )
    // Not secret-specific: undefined (never ''), so PR 1's texts apply.
    for (const err of [
      new ApiError(SANITIZED_ERROR.unsupported, 501, 'Unimplemented'),
      new ApiError(SANITIZED_ERROR.denied, 403, 'PermissionDenied'),
      fp(SANITIZED_ERROR.precondition),
      new TypeError('Failed to fetch'),
      'boom',
    ]) {
      expect(secretErrorText(err)).toBeUndefined()
    }
    expect(secretErrorMessage(new ApiError('', 501, 'Unimplemented'))).toBe(SAFE_TEXT.unsupported)
    expect(secretErrorMessage(new ApiError('', 403, 'PermissionDenied'))).toBe(SAFE_TEXT.denied)
    expect(secretErrorMessage(new ApiError('', 404, 'NotFound'))).toBe(SAFE_TEXT.notFound)
    expect(secretErrorMessage(new ApiError(SANITIZED_ERROR.invalidBody, 400))).toBe(
      SAFE_TEXT.invalidBody,
    )
    expect(secretErrorMessage(new ApiError(SANITIZED_ERROR.readOnly, 403))).toBe(SAFE_TEXT.readOnly)
    expect(secretErrorMessage(new ApiError('x', 502))).toBe('The request failed (HTTP 502).')
    expect(secretErrorMessage(new TypeError('x'))).toBe('The request failed.')
  })

  it('every secret fixed text from the backend has a sentence', () => {
    for (const key of ['secretStale', 'secretInUse', 'noStorage', 'namedOnly'] as const) {
      const err = new ApiError(
        SANITIZED_ERROR[key],
        400,
        key === 'namedOnly' ? undefined : 'FailedPrecondition',
      )
      expect(secretErrorText(err), key).toBeDefined()
    }
  })

  it('never echoes the raw message', () => {
    const text = secretErrorMessage(new ApiError(`bad value ${VALUE}`, 400, 'InvalidArgument'))
    expect(text).toContain('The gateway rejected the input.')
    expect(text).not.toContain(VALUE)
  })
})

describe('createSecretErrorText', () => {
  it('never reports a stale version for a create', () => {
    expect(createSecretErrorText(new ApiError(SANITIZED_ERROR.conflict, 409, 'Aborted'))).toBe(
      'Creating the secret was interrupted. Try again.',
    )
    expect(
      createSecretErrorText(
        new ApiError('x', 400, 'FailedPrecondition', 'RESOURCE_VERSION_CONFLICT'),
      ),
    ).toBeUndefined()
    expect(createSecretErrorText(new ApiError(SANITIZED_ERROR.exists, 409, 'AlreadyExists'))).toBe(
      'A secret with this name already exists in this workspace.',
    )
  })
})
