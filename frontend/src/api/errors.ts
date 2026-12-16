import texts from './sanitized-errors.json'

/** An error response from the WebUI API. */
export class ApiError extends Error {
  readonly status: number
  /** gRPC status code name when the gateway produced the error. */
  readonly code?: string
  /**
   * The gateway's `google.rpc.ErrorInfo` reason; the backend passes only
   * known OpenShell reasons (e.g. `RESOURCE_VERSION_CONFLICT`).
   */
  readonly reason?: string

  constructor(message: string, status: number, code?: string, reason?: string) {
    super(message)
    this.name = 'ApiError'
    this.status = status
    this.code = code
    this.reason = reason
  }

  get isCsrf() {
    return this.status === 403 && /CSRF token/i.test(this.message)
  }

  get isNotFound() {
    return this.status === 404
  }
}

export function errorMessage(err: unknown): string {
  if (err instanceof Error) return err.message
  return String(err)
}

/** The gateway does not implement the method (e.g. an older gateway). */
export const isUnimplemented = (err: unknown): boolean =>
  err instanceof ApiError && err.code === 'Unimplemented'

/** The gateway refused the caller's access. */
export const isPermissionDenied = (err: unknown): boolean =>
  err instanceof ApiError && err.code === 'PermissionDenied'

/**
 * The fixed texts the backend sends instead of gateway messages for
 * sanitized methods, by key (the shared fixture, not a copy). Compare an
 * error message only by equality with these; never display `err.message`
 * for a sanitized method.
 */
export const SANITIZED_ERROR = texts

export type SafeCategory =
  | 'conflict'
  | 'outcomeUncertain'
  | 'requestIdMismatch'
  | 'invalid'
  | 'precondition'
  | 'exists'
  | 'notFound'
  | 'limit'
  | 'denied'
  | 'unauthenticated'
  | 'unsupported'
  | 'invalidBody'
  | 'readOnly'

/** User-facing sentences per error category; none quotes the gateway. */
export const SAFE_TEXT: Record<SafeCategory, string> = {
  conflict: 'This changed since it was loaded. Reload it and try again.',
  outcomeUncertain: 'The gateway accepted the request but has not confirmed that it finished.',
  requestIdMismatch: 'This request ID was already used for a different request.',
  invalid: 'The gateway rejected a value.',
  precondition: 'The gateway cannot do this in the current state.',
  exists: 'It already exists.',
  notFound: 'It no longer exists. Refresh the list.',
  limit: 'A gateway limit was reached.',
  denied: "You don't have access to do this in this workspace.",
  unauthenticated: "The gateway did not accept the WebUI's credentials.",
  unsupported: 'This is not supported by this gateway.',
  invalidBody: 'The WebUI sent a malformed request. Reload the page and try again.',
  readOnly: 'The WebUI runs in read-only mode.',
}

const BY_REASON: Record<string, SafeCategory> = {
  RESOURCE_VERSION_CONFLICT: 'conflict',
  REQUEST_OUTCOME_UNCERTAIN: 'outcomeUncertain',
  REQUEST_ID_PAYLOAD_MISMATCH: 'requestIdMismatch',
}

const BY_CODE: Record<string, SafeCategory> = {
  Aborted: 'conflict',
  InvalidArgument: 'invalid',
  FailedPrecondition: 'precondition',
  AlreadyExists: 'exists',
  NotFound: 'notFound',
  ResourceExhausted: 'limit',
  PermissionDenied: 'denied',
  Unauthenticated: 'unauthenticated',
  Unimplemented: 'unsupported',
}

const own = <T>(table: Record<string, T>, key?: string): T | undefined =>
  key !== undefined && Object.hasOwn(table, key) ? table[key] : undefined

/**
 * The category of an API error: by gateway reason first, then by gRPC code;
 * errors the WebUI itself refused (no code) by equality with its fixed texts.
 */
export function safeErrorCategory(err: unknown): SafeCategory | undefined {
  if (!(err instanceof ApiError)) return undefined
  const category = own(BY_REASON, err.reason) ?? own(BY_CODE, err.code)
  if (category) return category
  if (err.code) return undefined
  if (err.message === SANITIZED_ERROR.invalidBody) return 'invalidBody'
  if (err.message === SANITIZED_ERROR.readOnly) return 'readOnly'
  return undefined
}

/**
 * A message for an error that never includes `err.message`: the feature's
 * own text from `specific` first, then the category's sentence, then the
 * HTTP status and code.
 */
export function safeErrorMessage(
  err: unknown,
  specific?: (err: ApiError) => string | undefined,
): string {
  if (err instanceof ApiError) {
    const text = specific?.(err)
    if (text) return text
  }
  const category = safeErrorCategory(err)
  if (category) return SAFE_TEXT[category]
  if (err instanceof ApiError) {
    return `The request failed (HTTP ${err.status}${err.code ? `, ${err.code}` : ''}).`
  }
  return 'The request failed.'
}

/**
 * How the WebUI treats a failed `UpdateSandbox` call. Only `conflict`,
 * `unsupported` (after reconciling), and `rejected-before-gateway` let the
 * user edit again; everything else may have been admitted by the gateway
 * (a status code does not prove the attempt had no effect).
 */
export type UpdateOutcome =
  | 'conflict'
  | 'unsupported'
  | 'payload-mismatch'
  | 'replay-unavailable'
  | 'uncertain'
  | 'rejected-before-gateway'

/** Classifies an `UpdateSandbox` error: by reason first, code only without one. */
export function classifyUpdateError(err: unknown): UpdateOutcome {
  if (!(err instanceof ApiError)) return 'uncertain'
  switch (err.reason) {
    case 'RESOURCE_VERSION_CONFLICT':
      return 'conflict'
    case 'REQUEST_ID_PAYLOAD_MISMATCH':
      return 'payload-mismatch'
    case 'REQUEST_REPLAY_UNAVAILABLE':
      return 'replay-unavailable'
    case undefined:
      break
    default:
      return 'uncertain'
  }
  if (err.code === 'Aborted') return 'conflict'
  if (isUnimplemented(err)) return 'unsupported'
  // No gateway code: the WebUI refused it itself (read-only, CSRF, bad body or ID).
  if (!err.code && err.status < 500) return 'rejected-before-gateway'
  return 'uncertain'
}

const UPDATE_UNCONFIRMED = 'The WebUI could not confirm the result of the update.'

const updateText = (err: ApiError): string | undefined => {
  switch (err.reason) {
    case 'RESOURCE_VERSION_CONFLICT':
      return 'This sandbox changed since you opened it.'
    case 'REQUEST_OUTCOME_UNCERTAIN':
      return 'The gateway accepted this update but has not confirmed it finished.'
    case 'REQUEST_ID_PAYLOAD_MISMATCH':
      return 'This request ID was already used for a different update.'
    case 'REQUEST_REPLAY_UNAVAILABLE':
      return 'The gateway can no longer confirm the result of this update.'
  }
  if (err.reason) return undefined
  switch (err.code) {
    case 'Aborted':
      return 'This sandbox changed since you opened it.'
    case 'FailedPrecondition':
      return 'The gateway cannot apply this update to the sandbox in its current state.'
    case 'PermissionDenied':
      return 'You do not have permission to edit this sandbox.'
    case 'Unimplemented':
      return 'This gateway or its compute driver does not support this change.'
    case 'DeadlineExceeded':
      return UPDATE_UNCONFIRMED
  }
  return err.status >= 500 ? UPDATE_UNCONFIRMED : undefined
}

/** A fixed message for an `UpdateSandbox` error; never the gateway's message. */
export function updateErrorText(err: unknown): string {
  if (!(err instanceof ApiError)) return UPDATE_UNCONFIRMED
  return safeErrorMessage(err, updateText)
}

/** A fixed, method-aware message for a Suspend or Resume error. */
export function lifecycleErrorText(
  method: 'SuspendSandbox' | 'ResumeSandbox',
  err: unknown,
): string {
  return safeErrorMessage(err, (e) => {
    if (e.code !== 'FailedPrecondition') return undefined
    return method === 'SuspendSandbox'
      ? 'The gateway refused to suspend this sandbox. Its compute driver may not be able to keep sandbox state.'
      : 'The gateway could not resume this sandbox in its current state.'
  })
}
