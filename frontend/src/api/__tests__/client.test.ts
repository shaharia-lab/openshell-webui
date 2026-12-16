import { http, HttpResponse } from 'msw'
import { beforeEach, describe, expect, it } from 'vitest'

import { api, getSession } from '../client'
import { ApiError, SANITIZED_ERROR, isSecretInUse, isStaleVersion } from '../errors'
import { server, setSession } from '@/test/server'

describe('api client', () => {
  beforeEach(async () => {
    await getSession(true)
  })

  it('posts protojson with the CSRF token and workspace', async () => {
    let seen: { token: string | null; ws: string | null; body: unknown } | undefined
    server.use(
      http.post('/api/gw/:gw/call/StopSandbox', async ({ request }) => {
        seen = {
          token: request.headers.get('X-CSRF-Token'),
          ws: new URL(request.url).searchParams.get('workspace'),
          body: await request.json(),
        }
        return HttpResponse.json({ sandbox: { metadata: { name: 'box' } } })
      }),
    )
    const res = await api.call('gw', 'StopSandbox', { name: 'box' }, 'team-a')
    expect(res.sandbox?.metadata?.name).toBe('box')
    expect(seen).toEqual({ token: 'token-1', ws: 'team-a', body: { name: 'box' } })
  })

  it('refetches the session and retries once after a CSRF failure', async () => {
    setSession({ csrf_token: 'token-2' })
    const tokens: (string | null)[] = []
    server.use(
      http.post('/api/gw/:gw/call/StartSandbox', ({ request }) => {
        const t = request.headers.get('X-CSRF-Token')
        tokens.push(t)
        return t === 'token-2'
          ? HttpResponse.json({})
          : HttpResponse.json({ error: 'missing or invalid CSRF token' }, { status: 403 })
      }),
    )
    await api.call('gw', 'StartSandbox', { name: 'box' }, 'default')
    expect(tokens).toEqual(['token-1', 'token-2'])
  })

  it('turns gateway errors into ApiError with the gRPC code', async () => {
    server.use(
      http.get('/api/gw/:gw/health', () =>
        HttpResponse.json({ error: 'gateway unavailable', code: 'Unavailable' }, { status: 503 }),
      ),
    )
    const err = await api.get('gw', 'health').catch((e: unknown) => e)
    expect(err).toBeInstanceOf(ApiError)
    expect(err).toMatchObject({ message: 'gateway unavailable', status: 503, code: 'Unavailable' })
  })

  it('reports a non-JSON response clearly', async () => {
    server.use(http.get('/api/gateways', () => new HttpResponse('<html>', { status: 502 })))
    await expect(api.gateways()).rejects.toThrow(/Unexpected response \(502/)
  })

  it('the client keeps the reason', async () => {
    server.use(
      http.get('/api/gw/:gw/conflicted', () =>
        HttpResponse.json(
          { error: 'm', code: 'Aborted', reason: 'RESOURCE_VERSION_CONFLICT' },
          { status: 409 },
        ),
      ),
      http.get('/api/gw/:gw/missing', () => HttpResponse.json({ error: 'x' }, { status: 404 })),
    )
    const err = await api.get('gw', 'conflicted').catch((e: unknown) => e)
    expect(err).toBeInstanceOf(ApiError)
    expect((err as ApiError).reason).toBe('RESOURCE_VERSION_CONFLICT')
    expect((err as ApiError).code).toBe('Aborted')
    const err2 = await api.get('gw', 'missing').catch((e: unknown) => e)
    expect(err2).toBeInstanceOf(ApiError)
    expect((err2 as ApiError).reason).toBeUndefined()
  })

  it('classifies stale versions and in-use deletes', () => {
    expect(
      isStaleVersion(new ApiError(SANITIZED_ERROR.secretStale, 400, 'FailedPrecondition')),
    ).toBe(true)
    expect(
      isStaleVersion(new ApiError('x', 400, 'FailedPrecondition', 'RESOURCE_VERSION_CONFLICT')),
    ).toBe(true)
    expect(isStaleVersion(new ApiError('conflict', 409, 'Aborted'))).toBe(true)
    // raw gateway text is never classified in the browser
    expect(
      isStaleVersion(
        new ApiError('secret resource version is 5, not 4', 400, 'FailedPrecondition'),
      ),
    ).toBe(false)
    expect(
      isStaleVersion(new ApiError(SANITIZED_ERROR.secretInUse, 400, 'FailedPrecondition')),
    ).toBe(false)
    expect(isStaleVersion(new TypeError('Failed to fetch'))).toBe(false)
    expect(
      isSecretInUse(new ApiError(SANITIZED_ERROR.secretInUse, 400, 'FailedPrecondition')),
    ).toBe(true)
    expect(
      isSecretInUse(new ApiError(SANITIZED_ERROR.secretStale, 400, 'FailedPrecondition')),
    ).toBe(false)
    expect(isSecretInUse(new ApiError(SANITIZED_ERROR.secretInUse, 400))).toBe(false)
  })
})
