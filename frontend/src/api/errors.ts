/** An error response from the WebUI API. */
export class ApiError extends Error {
  readonly status: number
  /** gRPC status code name when the gateway produced the error. */
  readonly code?: string

  constructor(message: string, status: number, code?: string) {
    super(message)
    this.name = 'ApiError'
    this.status = status
    this.code = code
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
