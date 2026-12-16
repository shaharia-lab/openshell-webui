import { describe, expect, it } from 'vitest'

import type { Sandbox } from '@/gen/openshell'
import { isValidImageRef } from '@/lib/image-ref'
import {
  baselineOf,
  buildUpdateRequest,
  canCheckOutcome,
  CHECK_OUTCOME_WINDOW_MS,
  editSchema,
  fingerprint,
  isSystemMetadataKey,
  mergeOnConflict,
  newAttempt,
  noVisibleChange,
  observeOutcome,
  replacementNote,
  resolveConflict,
  saveBlocker,
  valuesOf,
} from '../edit/update-request'

const sb = (
  o: Partial<{
    rv: string
    id: string
    env: Record<string, string>
    image: string
    phase: string
    pending: boolean
  }> = {},
): Sandbox =>
  ({
    metadata: {
      id: o.id ?? 'id-1',
      name: 'sb',
      workspace: 'default',
      resource_version: o.rv ?? '7',
      labels: { team: 'ml', 'openshell.ai/sandbox-id': 'abc' },
      annotations: { note: 'hi' },
    },
    spec: {
      template: { image: o.image ?? 'img:1' },
      command: ['sleep', 'infinity'],
      environment: o.env ?? { A: '1' },
    },
    status: {
      phase: o.phase ?? 'SANDBOX_PHASE_STOPPED',
      provisioning: { driver_operation_pending: o.pending ?? false },
    },
  }) as Sandbox

describe('edit baseline and request', () => {
  it('buildUpdateRequest returns null when nothing changed', () => {
    const b = baselineOf(sb())
    expect(buildUpdateRequest(b, valuesOf(b))).toBeNull()
    const v = valuesOf(b)
    expect(
      buildUpdateRequest(b, { ...v, environment: [...v.environment, { key: '', value: '' }] }),
    ).toBeNull()
    expect(buildUpdateRequest(b, { ...v, image: ' img:1 ' })).toBeNull()
  })

  it('sends only changed fields with the resource version as a string', () => {
    const b = baselineOf(sb())
    const r = buildUpdateRequest(b, { ...valuesOf(b), argv: [] })
    expect(r).toEqual({
      body: { name: 'sb', expected_resource_version: '7', command: { argv: [] } },
      changed: ['command'],
    })
    expect(typeof r!.body.expected_resource_version).toBe('string')
    expect(replacementNote('command', r!.body)).toBe("Restores the image's default command.")
  })

  it('an explicitly cleared map is sent as an empty replacement', () => {
    const b = baselineOf(sb())
    const r = buildUpdateRequest(b, { ...valuesOf(b), environment: [] })!
    expect(r.body.environment).toEqual({ values: {} })
    expect(r.changed).toEqual(['environment'])
    expect(replacementNote('environment', r.body)).toBe(
      'Clears all overrides. Template defaults still apply.',
    )
  })

  it('system keys are split out and never sent', () => {
    const b = baselineOf(sb())
    expect([...b.labels]).toEqual([['team', 'ml']])
    expect([...b.systemLabels]).toEqual([['openshell.ai/sandbox-id', 'abc']])
    const r = buildUpdateRequest(b, {
      ...valuesOf(b),
      labels: [
        { key: 'team', value: 'ml' },
        { key: 'env', value: 'prod' },
      ],
    })!
    expect(r.body.labels).toEqual({ values: { team: 'ml', env: 'prod' } })
    expect(replacementNote('labels', r.body)).toBe(
      'Replaces all your labels; gateway-owned keys are kept.',
    )
    expect(isSystemMetadataKey(' internal.openshell.ai/x ')).toBe(true)
    expect(isSystemMetadataKey('openshell.ai/sandbox-name')).toBe(true)
    expect(isSystemMetadataKey('openshell.ai/custom')).toBe(false)
  })

  it('a system key with whitespace is rejected', () => {
    const b = baselineOf(sb())
    const res = editSchema(b).safeParse({
      ...valuesOf(b),
      annotations: [{ key: ' internal.openshell.ai/x ', value: '1' }],
    })
    expect(res.success).toBe(false)
    expect(res.error!.issues[0].message).toBe('internal.openshell.ai/x is managed by the gateway')
  })

  it('duplicate keys are rejected', () => {
    const b = baselineOf(sb())
    const res = editSchema(b).safeParse({
      ...valuesOf(b),
      environment: [
        { key: 'A', value: '1' },
        { key: ' A', value: '2' },
      ],
    })
    expect(res.success).toBe(false)
    expect(res.error!.issues[0].message).toBe('A is used twice.')
  })

  it('validates the image only when it changed', () => {
    const b = baselineOf(sb({ image: 'Legacy Image' }))
    expect(editSchema(b).safeParse(valuesOf(b)).success).toBe(true)
    const bad = editSchema(b).safeParse({ ...valuesOf(b), image: 'Bad Image' })
    expect(bad.error!.issues[0].message).toBe(
      'Not a valid image reference, e.g. ghcr.io/org/image:tag',
    )
    expect(editSchema(b).safeParse({ ...valuesOf(b), image: '  ' }).success).toBe(false)
  })

  it('a __proto__ key survives the round trip', () => {
    const b = baselineOf(sb({ env: JSON.parse('{"__proto__":"x"}') }))
    expect(b.environment.get('__proto__')).toBe('x')
    const r = buildUpdateRequest(b, {
      ...valuesOf(b),
      environment: [{ key: '__proto__', value: 'y' }],
    })!
    expect(Object.hasOwn(r.body.environment!.values!, '__proto__')).toBe(true)
    expect(JSON.parse(JSON.stringify(r.body)).environment.values.__proto__).toBe('y')
  })

  it.each([[['']], [['it\'s "q"']], [['C:\\path\\x']], [['line1\nline2\r']]])(
    'argument %j is sent verbatim',
    (argv) => {
      const b = baselineOf(sb())
      const r = buildUpdateRequest(b, { ...valuesOf(b), argv: argv.map((value) => ({ value })) })!
      expect(r.body.command!.argv).toEqual(argv)
    },
  )
})

describe('three-way merge', () => {
  it('merge: user changed image, another client changed environment -> only image is sent', () => {
    const original = baselineOf(sb())
    const mine = { ...valuesOf(original), image: 'img:2' }
    const latest = baselineOf(sb({ rv: '9', env: { A: '1', B: '2' } }))
    const { values, conflicts } = mergeOnConflict(original, mine, latest)
    expect(conflicts).toEqual([])
    expect(buildUpdateRequest(latest, values)).toEqual({
      body: { name: 'sb', expected_resource_version: '9', image: 'img:2' },
      changed: ['image'],
    })
  })

  it('merge: same field changed differently is a conflict until resolved', () => {
    const original = baselineOf(sb())
    const mine = { ...valuesOf(original), image: 'img:2' }
    const latest = baselineOf(sb({ rv: '9', image: 'img:3' }))
    const { values, conflicts } = mergeOnConflict(original, mine, latest)
    expect(conflicts).toEqual([{ field: 'image', mine: 'img:2', theirs: 'img:3' }])
    expect(values.image).toBe('img:2')
    const theirs = resolveConflict(values, conflicts[0], 'theirs')
    expect(buildUpdateRequest(latest, theirs)).toBeNull()
    const kept = resolveConflict(values, conflicts[0], 'mine')
    expect(buildUpdateRequest(latest, kept)!.body.image).toBe('img:2')
  })

  it('merge: map keys merge independently', () => {
    const original = baselineOf(sb({ env: { A: '1' } }))
    const mine = {
      ...valuesOf(original),
      environment: [
        { key: 'A', value: '1' },
        { key: 'B', value: '1' },
      ],
    }
    const latest = baselineOf(sb({ rv: '9', env: { A: '2' } }))
    const merged = mergeOnConflict(original, mine, latest)
    expect(merged.conflicts).toEqual([])
    expect(buildUpdateRequest(latest, merged.values)!.body.environment).toEqual({
      values: { A: '2', B: '1' },
    })

    const deleting = { ...valuesOf(original), environment: [] }
    const latest3 = baselineOf(sb({ rv: '9', env: { A: '3' } }))
    const c = mergeOnConflict(original, deleting, latest3)
    expect(c.conflicts).toEqual([{ field: 'environment', key: 'A', mine: undefined, theirs: '3' }])
    expect(c.values.environment).toEqual([])
    const resolved = resolveConflict(c.values, c.conflicts[0], 'theirs')
    expect(resolved.environment).toEqual([{ key: 'A', value: '3' }])
    expect(buildUpdateRequest(latest3, resolved)).toBeNull()
  })

  it('merge: argv is one scalar', () => {
    const original = baselineOf(sb())
    const mine = { ...valuesOf(original), argv: [{ value: 'bash' }] }
    const latest = baselineOf(sb({ rv: '9' }))
    const { values, conflicts } = mergeOnConflict(original, mine, latest)
    expect(conflicts).toEqual([])
    expect(values.argv).toEqual([{ value: 'bash' }])
  })
})

describe('save blockers and outcome observation', () => {
  it('saveBlocker covers recreated, missing version, not stopped and pending', () => {
    const o = baselineOf(sb())
    expect(saveBlocker(o, baselineOf(sb({ id: 'id-2' })))).toBe(
      'This sandbox was deleted and recreated. Close this dialog and open Edit again.',
    )
    expect(saveBlocker(o, baselineOf(sb({ rv: '0' })))).toBe(
      'The sandbox has no resource version; reload and try again.',
    )
    expect(saveBlocker(o, baselineOf(sb({ rv: '' })))).toBe(
      'The sandbox has no resource version; reload and try again.',
    )
    expect(saveBlocker(o, baselineOf(sb({ phase: 'SANDBOX_PHASE_READY' })))).toBe(
      'The sandbox must be stopped to edit it.',
    )
    expect(saveBlocker(o, baselineOf(sb({ pending: true })))).toBe(
      'An earlier operation on this sandbox is still pending.',
    )
    expect(saveBlocker(o, baselineOf(sb({ rv: '9' })))).toBeNull()
  })

  it('observeOutcome never confirms, it only observes', () => {
    const original = baselineOf(sb())
    const body = { name: 'sb', expected_resource_version: '7', image: 'img:2' }
    expect(observeOutcome(body, baselineOf(sb({ id: 'id-2', image: 'img:2' })), original)).toBe(
      'replaced',
    )
    expect(observeOutcome(body, baselineOf(sb({ pending: true, image: 'img:2' })), original)).toBe(
      'pending',
    )
    expect(observeOutcome(body, baselineOf(sb({ rv: '8', image: 'img:2' })), original)).toBe(
      'desired-observed',
    )
    expect(observeOutcome(body, baselineOf(sb()), original)).toBe('not-observed')
    expect(observeOutcome(body, baselineOf(sb({ rv: '8' })), original)).toBe('not-observed')
    const envBody = { name: 'sb', expected_resource_version: '7', environment: { values: {} } }
    expect(observeOutcome(envBody, baselineOf(sb({ env: {} })), original)).toBe('desired-observed')
  })

  it('noVisibleChange', () => {
    const original = baselineOf(sb())
    const body = { name: 'sb', expected_resource_version: '7', image: 'img:2' }
    expect(noVisibleChange(body, original, baselineOf(sb()))).toBe(true)
    expect(noVisibleChange(body, original, baselineOf(sb({ rv: '8' })))).toBe(false)
    expect(noVisibleChange(body, original, baselineOf(sb({ pending: true })))).toBe(false)
    expect(noVisibleChange(body, original, baselineOf(sb({ image: 'img:2' })))).toBe(false)
    expect(noVisibleChange(body, original, baselineOf(sb({ id: 'id-2' })))).toBe(false)
  })

  it('check outcome is offered only within 23 hours of submission', () => {
    const body = { name: 'sb', expected_resource_version: '7', image: 'img:2' }
    const a = newAttempt(body, 0, () => 'id-x')
    expect(a.requestId).toBe('id-x')
    expect(CHECK_OUTCOME_WINDOW_MS).toBe(23 * 3600_000)
    expect(canCheckOutcome(a, 23 * 3600_000 - 1)).toBe(true)
    expect(canCheckOutcome(a, 23 * 3600_000)).toBe(false)
    expect(newAttempt(body).requestId).toMatch(/^[0-9a-f-]{36}$/)
  })

  it('fingerprint is independent of key order and keeps __proto__', () => {
    const a = { name: 'sb', image: 'x', environment: { values: JSON.parse('{"__proto__":"1"}') } }
    const b = { environment: { values: JSON.parse('{"__proto__":"1"}') }, image: 'x', name: 'sb' }
    expect(fingerprint(a)).toBe(fingerprint(b))
    expect(fingerprint(a)).toContain('__proto__')
  })
})

describe('image references', () => {
  it.each([
    'ubuntu',
    'ubuntu:24.04',
    'ghcr.io/org/img:tag',
    'localhost:5000/a/b',
    'registry.example.com:443/ns/img@sha256:' + 'a'.repeat(64),
    'img:tag@sha256:' + 'b'.repeat(64),
    'a__b/c-d.e',
    '[::1]:5000/app:1',
    '[2001:db8::1]/ns/app@sha256:' + 'c'.repeat(64),
  ])('accepts the image reference %s', (ref) => expect(isValidImageRef(ref)).toBe(true))

  it.each([
    'Ubuntu',
    'img:',
    'img:-bad',
    'img@sha256:xyz',
    ' img',
    'a//b',
    'img:' + 't'.repeat(129),
    'http://x/y',
    'img name',
    'img:tag\n',
    '[::1/app',
  ])('rejects the image reference %j', (ref) => expect(isValidImageRef(ref)).toBe(false))
})
