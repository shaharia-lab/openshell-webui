import { describe, expect, it } from 'vitest'

import { createSandboxRequest, type CreateSandboxInput } from '../create/request'

const input = (over: Partial<CreateSandboxInput> = {}): CreateSandboxInput => ({
  name: 'agent-1',
  image: 'ubuntu:24.04',
  template: '',
  restart: '',
  command: 'claude --verbose',
  cpu: '2',
  memory: '4Gi',
  gpu: true,
  gpuCount: '',
  providers: ['github'],
  env: [{ key: 'FOO', value: 'bar' }],
  labels: [{ key: 'team', value: 'ai' }],
  services: [],
  mounts: [],
  driver: 'vm',
  mountsAllowed: true,
  ...over,
})

describe('createSandboxRequest', () => {
  it('sends the inline workload without a template', () => {
    const body = createSandboxRequest(input())
    expect(body.workload_template).toBeUndefined()
    expect(body.spec).toEqual({
      tty: true,
      template: { image: 'ubuntu:24.04', resources: { limits: { cpu: '2', memory: '4Gi' } } },
      environment: { FOO: 'bar' },
      resource_requirements: { gpu: {} },
      command: ['claude', '--verbose'],
      providers: ['github'],
    })
  })

  it('leaves the workload to the template, keeping per-sandbox fields', () => {
    const body = createSandboxRequest(
      input({ template: 'gpu-kata', restart: 'SANDBOX_RESTART_POLICY_ALWAYS' }),
      { version: 1 },
    )
    expect(body.workload_template).toBe('gpu-kata')
    expect(body.spec).toEqual({
      tty: true,
      command: ['claude', '--verbose'],
      providers: ['github'],
      restart_policy: 'SANDBOX_RESTART_POLICY_ALWAYS',
      policy: { version: 1 },
    })
    expect(body.labels).toEqual({ team: 'ai' })
  })

  const mount = { source: '/h/a', target: '/sandbox/a', readOnly: true, autoTarget: false }
  const config = {
    vm: { mounts: [{ type: 'bind', source: '/h/a', target: '/sandbox/a', read_only: true }] },
  }

  it('mounts_sent_without_template', () => {
    const body = createSandboxRequest(input({ mounts: [mount] }))
    expect(body.spec?.template?.driver_config).toEqual(config)
  })

  it('mounts_dropped_with_template', () => {
    const body = createSandboxRequest(input({ template: 't1', mounts: [mount] }))
    expect(body.spec?.template).toBeUndefined()
  })

  it('mounts_dropped_unless_allowed', () => {
    const body = createSandboxRequest(input({ mounts: [mount], mountsAllowed: false }))
    expect(body.spec?.template?.driver_config).toBeUndefined()
  })
})
