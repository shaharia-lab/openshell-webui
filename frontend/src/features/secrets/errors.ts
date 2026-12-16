import {
  ApiError,
  SANITIZED_ERROR,
  isSecretInUse,
  isStaleVersion,
  safeErrorMessage,
} from '@/api/errors'

/**
 * The secret-specific mapper for PR 1's value-safe helper: a fixed sentence,
 * or undefined (never '') so the caller falls back to `SAFE_TEXT`. Receives
 * any thrown value; only `ApiError`s are classified, and never by quoting
 * their message.
 */
export function secretErrorText(err: unknown): string | undefined {
  if (!(err instanceof ApiError)) return undefined
  if (isStaleVersion(err))
    return 'This secret changed since you opened it. Close and reopen to edit the latest version.'
  if (isSecretInUse(err))
    return 'This secret is used by a provider refresh configuration. Remove or replace those references before deleting it.'
  if (err.message === SANITIZED_ERROR.noStorage)
    return 'This gateway has no credential storage configured, so it cannot store secrets.'
  switch (err.code) {
    case 'InvalidArgument':
      return 'The gateway rejected the input. Check the name, description (max 1024 bytes), labels, value (max 8192 bytes) and endpoints.'
    case 'AlreadyExists':
      return 'A secret with this name already exists in this workspace.'
    case 'ResourceExhausted':
      return 'This workspace has reached its secret limit.'
  }
  if (err.message === SANITIZED_ERROR.namedOnly) return 'Pick one workspace first.'
  return undefined
}

/**
 * CreateSecret has no version, so nothing about it can be stale: its
 * `Aborted` means creation was interrupted by workspace cleanup (upstream
 * asks to retry). Everything else as `secretErrorText`.
 */
export function createSecretErrorText(err: unknown): string | undefined {
  if (err instanceof ApiError && err.code === 'Aborted')
    return 'Creating the secret was interrupted. Try again.'
  if (isStaleVersion(err)) return undefined
  return secretErrorText(err)
}

/** For places outside `useValueSafeSubmit` (delete confirm, query errors). */
export function secretErrorMessage(err: unknown): string {
  return safeErrorMessage(err, secretErrorText)
}
