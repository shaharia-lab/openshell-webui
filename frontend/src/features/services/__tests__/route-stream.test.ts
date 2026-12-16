import { describe, expect, it } from 'vitest'

import { ApiError } from '@/api/errors'
import type { DiscoveredServiceRoute } from '@/gen/openshell'

import {
  EMPTY_VIEW,
  applySnapshot,
  backoffDelay,
  classifyFetchError,
  classifyRouteError,
  parseRoutesEvent,
  parseSnapshot,
  routesWatchUrl,
  type RouteView,
} from '../route-stream'

const a: DiscoveredServiceRoute = { sandbox: 'sa', name: 'a' }
const b: DiscoveredServiceRoute = { sandbox: 'sb', name: 'b' }
const c: DiscoveredServiceRoute = { sandbox: 'sc', name: 'c' }

describe('applySnapshot', () => {
  it('replaces the whole list', () => {
    const prev: RouteView = { routes: [a, b], revision: 'r1' }
    expect(applySnapshot(prev, { routes: [c], revision: 'r2' })).toEqual({
      routes: [c],
      revision: 'r2',
    })
  })

  it('a snapshot without routes removes every route', () => {
    expect(applySnapshot({ routes: [a], revision: 'r1' }, { revision: 'r3' })).toEqual({
      routes: [],
      revision: 'r3',
    })
  })

  it('an equal revision returns the previous view unchanged', () => {
    const prev: RouteView = { routes: [a], revision: 'r1' }
    expect(applySnapshot(prev, { routes: [c], revision: 'r1' })).toBe(prev)
  })

  it('never compares revision order', () => {
    const prev: RouteView = { routes: [a], revision: 'r9' }
    expect(applySnapshot(prev, { routes: [c], revision: 'r1' }).routes).toEqual([c])
  })

  it('an empty revision always replaces', () => {
    const prev: RouteView = { routes: [a], revision: '' }
    expect(applySnapshot(prev, { routes: [c], revision: '' }).routes).toEqual([c])
    expect(applySnapshot(EMPTY_VIEW, {})).toEqual({ routes: [], revision: '' })
  })
})

describe('parseSnapshot', () => {
  it('applies the same checks to a parsed GET body', () => {
    expect(parseSnapshot({ snapshot: { revision: 'r1', routes: [{}] } })).toEqual({
      revision: 'r1',
      routes: [{}],
    })
    for (const bad of [{}, { snapshot: null }, { snapshot: { routes: {} } }, null, 'x']) {
      expect(parseSnapshot(bad)).toBeUndefined()
    }
  })
})

describe('parseRoutesEvent', () => {
  it('accepts a snapshot and an empty snapshot object', () => {
    expect(parseRoutesEvent('{"snapshot":{"revision":"r1","routes":[{}]}}')).toEqual({
      revision: 'r1',
      routes: [{}],
    })
    expect(parseRoutesEvent('{"snapshot":{}}')).toEqual({})
  })

  it('rejects malformed data', () => {
    for (const bad of [
      'not json',
      '{}',
      '{"snapshot":null}',
      '{"snapshot":{"routes":{}}}',
      '{"snapshot":{"routes":[1]}}',
      '{"snapshot":{"revision":5}}',
    ]) {
      expect(parseRoutesEvent(bad), bad).toBeUndefined()
    }
  })
})

describe('classifyRouteError', () => {
  it('follows the error table', () => {
    expect(classifyRouteError('Unimplemented')).toBe('unsupported')
    expect(classifyRouteError('PermissionDenied')).toBe('denied')
    expect(classifyRouteError('Unauthenticated')).toBe('unauthenticated')
    expect(classifyRouteError('InvalidArgument')).toBe('invalid')
    expect(classifyRouteError('FailedPrecondition')).toBe('disabled')
    for (const code of [
      'Unavailable',
      'DeadlineExceeded',
      undefined,
      'ResourceExhausted',
      'Internal',
    ]) {
      expect(classifyRouteError(code), String(code)).toBe('transient')
    }
    expect(classifyRouteError('Aborted', 'RESOURCE_VERSION_CONFLICT')).toBe('transient')
    expect(classifyRouteError('__proto__')).toBe('transient')
  })
})

describe('classifyFetchError', () => {
  it('uses the code, then the HTTP status', () => {
    expect(classifyFetchError(new ApiError('x', 501, 'Unimplemented'))).toBe('unsupported')
    expect(classifyFetchError(new ApiError('x', 400))).toBe('invalid')
    expect(classifyFetchError(new ApiError('x', 502))).toBe('transient')
    expect(classifyFetchError(new TypeError('Failed to fetch'))).toBe('transient')
  })
})

describe('backoffDelay', () => {
  it('doubles from 1s, caps at 30s, with ±20% jitter', () => {
    const half = () => 0.5
    expect([0, 1, 2, 4, 5, 10].map((n) => backoffDelay(n, half))).toEqual([
      1000, 2000, 4000, 16000, 30000, 30000,
    ])
    expect(backoffDelay(0, () => 0)).toBe(800)
    expect(backoffDelay(10, () => 0)).toBe(24000)
    expect(backoffDelay(0, () => 0.999999)).toBe(1200)
    expect(backoffDelay(10, () => 0.999999)).toBe(36000)
  })
})

describe('routesWatchUrl', () => {
  it('encodes the gateway and keeps * as is', () => {
    expect(routesWatchUrl('gw a', '*')).toBe('/api/gw/gw%20a/service-routes/watch?workspace=*')
  })
})
