import { describe, expect, it } from 'vitest'

import {
  defaultTarget,
  mountLimit,
  mountRowsSchema,
  mountsAllowed,
  mountErrorHint,
  mountsDriverConfig,
  type MountRow,
} from '../create/mounts'

const row = (over: Partial<MountRow> = {}): MountRow => ({
  source: '/h/WS/a',
  target: '/sandbox/a',
  readOnly: true,
  autoTarget: false,
  ...over,
})

const ok = (rows: MountRow[]) => mountRowsSchema.safeParse(rows).success

describe('mounts model', () => {
  it('builds the vm driver config with an explicit read_only', () => {
    expect(mountsDriverConfig('vm', [row({ autoTarget: true })])).toEqual({
      vm: { mounts: [{ type: 'bind', source: '/h/WS/a', target: '/sandbox/a', read_only: true }] },
    })
    expect(mountsDriverConfig('docker', [row({ readOnly: false })])).toEqual({
      docker: {
        mounts: [{ type: 'bind', source: '/h/WS/a', target: '/sandbox/a', read_only: false }],
      },
    })
  })

  it('strips a trailing slash from targets', () => {
    expect(mountsDriverConfig('vm', [row({ target: '/sandbox/a/' })])).toEqual({
      vm: { mounts: [{ type: 'bind', source: '/h/WS/a', target: '/sandbox/a', read_only: true }] },
    })
  })

  it('returns undefined without rows', () => {
    expect(mountsDriverConfig('vm', [])).toBeUndefined()
  })

  it('derives the default target from the basename', () => {
    expect(defaultTarget('/h/WS/openshell-docs')).toBe('/sandbox/openshell-docs')
  })

  it('limits mounts per driver', () => {
    expect(mountLimit('vm')).toBe(3)
    expect(mountLimit('docker')).toBe(10)
  })

  it('rejects invalid targets and sources', () => {
    expect(ok([row({ target: '/tmp/x' })])).toBe(false)
    expect(ok([row({ target: '/sandbox' })])).toBe(false)
    expect(ok([row({ target: '/sandbox/' })])).toBe(false)
    expect(ok([row({ target: '/sandbox/a/../b' })])).toBe(false)
    expect(ok([row({ target: '/sandbox/./a' })])).toBe(false)
    expect(ok([row({ target: '/sandbox//a' })])).toBe(false)
    expect(ok([row({ target: '/sandbox/a\u0001' })])).toBe(false)
    expect(ok([row({ source: '' })])).toBe(false)
  })

  it('rejects duplicate and nested targets', () => {
    expect(ok([row(), row({ source: '/h/b' })])).toBe(false)
    expect(ok([row(), row({ source: '/h/b', target: '/sandbox/a/' })])).toBe(false)
    expect(ok([row(), row({ source: '/h/b', target: '/sandbox/a/b' })])).toBe(false)
  })

  it('accepts sibling targets', () => {
    expect(ok([row(), row({ source: '/h/b', target: '/sandbox/b' })])).toBe(true)
  })
})

describe('mountsAllowed', () => {
  const base = { local: true, hasRoots: true, template: '', driver: 'vm', gpu: false }
  it('is true when every condition holds', () => {
    expect(mountsAllowed(base)).toBe(true)
  })
  it('is false when a condition fails', () => {
    expect(mountsAllowed({ ...base, local: false })).toBe(false)
    expect(mountsAllowed({ ...base, hasRoots: false })).toBe(false)
    expect(mountsAllowed({ ...base, template: 't1' })).toBe(false)
    expect(mountsAllowed({ ...base, driver: 'kubernetes' })).toBe(false)
    expect(mountsAllowed({ ...base, driver: undefined })).toBe(false)
    expect(mountsAllowed({ ...base, gpu: true })).toBe(false)
  })
  it('docker_mounts_remain_available_with_gpu', () => {
    expect(mountsAllowed({ ...base, driver: 'docker', gpu: true })).toBe(true)
  })
})

describe('mountErrorHint', () => {
  it('names allow_driver_config', () => {
    const h = mountErrorHint('caller driver config is disabled; set allow_driver_config', 'vm')
    expect(h).toContain('allow_driver_config = true')
    expect(h).toContain('[openshell.drivers.vm]')
    // Matching is loose, so the hint says it applies only if the error is about the mounts.
    expect(h).toMatch(/^If this is about the mounts:/)
  })
  it('names enable_bind_mounts', () => {
    expect(mountErrorHint('Bind mounts are disabled', 'docker')).toContain(
      'enable_bind_mounts = true',
    )
    expect(mountErrorHint('set enable_bind_mounts', 'vm')).toContain('[openshell.drivers.vm]')
  })
  it('names resource admission and its trade-off', () => {
    const h = mountErrorHint('rejected by resource admission', 'vm')
    expect(h).toContain('[openshell.drivers.vm.resource_admission]')
    expect(h).toContain('enabled = false')
    expect(h).toContain('for all clients')
  })
  it('is null for other errors', () => {
    expect(mountErrorHint('sandbox agent-1 already exists', 'vm')).toBeNull()
  })
})
