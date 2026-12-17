import { describe, expect, it } from 'vitest'

import { credentialRowsSchema, envRowsSchema, nameSchema, rowsToMap } from '../validation'

describe('validation', () => {
  it('checks names', () => {
    expect(nameSchema.safeParse('my-box_1.2').success).toBe(true)
    expect(nameSchema.safeParse('-bad').success).toBe(false)
  })
  it('checks env rows for format and duplicates', () => {
    const r = envRowsSchema.safeParse([
      { key: 'OK', value: '1' },
      { key: '1BAD', value: '' },
      { key: 'OK', value: '2' },
      { key: '', value: 'orphan' },
    ])
    expect(r.success).toBe(false)
    const msgs = r.error!.issues.map((i) => `${i.path.join('.')}: ${i.message}`)
    expect(msgs).toEqual([
      expect.stringMatching(/^1\.key: 1BAD must start/),
      expect.stringMatching(/^2\.key: OK is used twice/),
      expect.stringMatching(/^3\.key: Enter a key/),
    ])
  })
  it('maps rows to an object', () => {
    expect(
      rowsToMap([
        { key: ' A ', value: 'x' },
        { key: '', value: '' },
      ]),
    ).toEqual({ A: 'x' })
  })
})

describe('rowsToMap', () => {
  it('rowsToMap keeps special keys as own properties', () => {
    const m = rowsToMap([
      { key: '__proto__', value: 'a' },
      { key: 'constructor', value: 'b' },
    ])
    expect(Object.keys(m)).toEqual(['__proto__', 'constructor'])
    expect(Object.getPrototypeOf(m)).toBe(Object.prototype) // not replaced
    expect(JSON.stringify(m)).toBe('{"__proto__":"a","constructor":"b"}')
    expect(Object.keys({ ...m })).toEqual(['__proto__', 'constructor'])
  })
  it('rowsToMap trims keys, skips blanks, and keeps the last duplicate', () => {
    expect(
      rowsToMap([
        { key: ' A ', value: ' x ' },
        { key: '', value: 'y' },
        { key: 'A', value: 'z' },
      ]),
    ).toEqual({ A: 'z' })
  })
})

describe('credentialRowsSchema', () => {
  const subjects = new Set(['user-token'])
  it('accepts a declared subject key', () => {
    expect(
      credentialRowsSchema(subjects).safeParse([{ key: 'user-token', value: 'v' }]).success,
    ).toBe(true)
  })
  it('accepts a declared subject key with surrounding spaces', () => {
    expect(
      credentialRowsSchema(subjects).safeParse([{ key: ' user-token ', value: '' }]).success,
    ).toBe(true)
  })
  it('still accepts env-var names next to declared subjects', () => {
    expect(
      credentialRowsSchema(subjects).safeParse([{ key: 'NEW_TOKEN', value: 'v' }]).success,
    ).toBe(true)
  })
  it('refuses a key that is neither an env var nor a declared subject', () => {
    const r = credentialRowsSchema(subjects).safeParse([{ key: 'other-token', value: 'v' }])
    expect(r.success).toBe(false)
    expect(r.error!.issues).toEqual([
      expect.objectContaining({
        path: [0, 'key'],
        message: expect.stringMatching(
          /^other-token is not an environment variable name or a subject credential of the profile \(user-token\)/,
        ),
      }),
    ])
  })
  it('falls back to env-var names without subjects', () => {
    const r = credentialRowsSchema(new Set()).safeParse([{ key: 'user-token', value: 'v' }])
    expect(r.success).toBe(false)
    expect(r.error!.issues[0].message).toMatch(/must start with a letter/)
    expect(credentialRowsSchema(new Set())).toBe(envRowsSchema)
  })
})
