import { screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { describe, expect, it } from 'vitest'

import { PolicyTab } from '../detail/policy-tab'
import { EditPolicyDialog } from '@/features/policy/edit-policy-dialog'
import { CEDAR_POLICY_NOTICE } from '@/lib/policy'
import { renderApp } from '@/test/render'
import { GW, server, setSession } from '@/test/server'

const ref = { workspace: 'default', name: 'box' }
const yamlRevision = {
  revision: {
    version: 1,
    policy: {
      network_policies: {
        allow_a: {
          endpoints: [{ host: 'a.example.test', port: 443 }],
          binaries: [{ path: '/usr/bin/curl' }],
        },
      },
    },
  },
}
const cedarRevision = { revision: { version: 2, policy: { cedar_policy: {} } } }

function serve(policy: object, effective: () => Response | Promise<Response>) {
  server.use(
    http.get('/api/gw/:gw/sandboxes/:name/policy', () => HttpResponse.json(policy)),
    http.get('/api/gw/:gw/sandboxes/:name/effective-policy', effective),
  )
}

const button = (name: string) => screen.getByRole('button', { name })

async function expectCedarLock() {
  expect(await screen.findByText(CEDAR_POLICY_NOTICE)).toBeInTheDocument()
  expect(screen.queryByText(/No network rules/)).toBeNull()
  expect(button('Edit YAML')).toBeDisabled()
  expect(button('Add rules')).toBeDisabled()
  expect(screen.queryByRole('button', { name: /Remove/ })).toBeNull()
}

async function expectReason(name: string, reason: string) {
  const user = userEvent.setup()
  await user.hover(button(name).parentElement!)
  expect(await screen.findByText(reason)).toBeInTheDocument()
}

describe('PolicyTab', () => {
  it('cedar sandbox: shows the notice, no rules table, rule mutations disabled', async () => {
    serve(cedarRevision, () => HttpResponse.json({ policy: { cedar_policy: {} } }))
    renderApp(<PolicyTab gw={GW} sandboxRef={ref} />)
    await expectCedarLock()
  })

  it('cedar detected from the effective policy only', async () => {
    serve({ revision: { version: 2, policy: {} } }, () =>
      HttpResponse.json({ policy: { cedar_policy: {} } }),
    )
    renderApp(<PolicyTab gw={GW} sandboxRef={ref} />)
    await expectCedarLock()
  })

  it('rule edits wait for the effective policy', async () => {
    let release!: () => void
    const held = new Promise<void>((r) => (release = r))
    serve(yamlRevision, async () => {
      await held
      return HttpResponse.json({ policy: yamlRevision.revision.policy })
    })
    renderApp(<PolicyTab gw={GW} sandboxRef={ref} />)
    expect(await screen.findByRole('button', { name: 'Edit YAML' })).toBeDisabled()
    expect(button('Add rules')).toBeDisabled()
    // Disabled because the policy is still being checked, not because the session is loading.
    await expectReason('Edit YAML', 'Checking the sandbox policy…')
    release()
    await waitFor(() => expect(button('Edit YAML')).toBeEnabled())
    expect(button('Add rules')).toBeEnabled()
  })

  it('cedar sandbox: runtime settings stay editable', async () => {
    serve(cedarRevision, () =>
      HttpResponse.json({
        policy: { cedar_policy: {} },
        settings: {
          log_level: { value: { string_value: 'info' }, scope: 'SETTING_SCOPE_SANDBOX' },
        },
      }),
    )
    renderApp(<PolicyTab gw={GW} sandboxRef={ref} />)
    await waitFor(() => expect(button('Edit log_level')).toBeEnabled())
  })

  it('cedar sandbox in read-only mode: settings are not editable', async () => {
    setSession({ read_only: true })
    serve(cedarRevision, () =>
      HttpResponse.json({
        policy: { cedar_policy: {} },
        settings: {
          log_level: { value: { string_value: 'info' }, scope: 'SETTING_SCOPE_SANDBOX' },
        },
      }),
    )
    renderApp(<PolicyTab gw={GW} sandboxRef={ref} />)
    await waitFor(() => expect(button('Edit log_level')).toBeDisabled())
  })

  it('yaml sandbox on an older gateway: editing stays available', async () => {
    serve(yamlRevision, () =>
      HttpResponse.json({ error: 'unimplemented', code: 'Unimplemented' }, { status: 501 }),
    )
    renderApp(<PolicyTab gw={GW} sandboxRef={ref} />)
    await waitFor(() => expect(button('Edit YAML')).toBeEnabled())
    expect(button('Add rules')).toBeEnabled()
    expect(screen.getAllByText('allow_a').length).toBeGreaterThan(0)
    expect(screen.queryByText(CEDAR_POLICY_NOTICE)).toBeNull()
  })

  it.each([
    ['HTTP 500', 500, { error: 'boom' }],
    ['PermissionDenied', 403, { error: 'no', code: 'PermissionDenied' }],
  ])('effective policy fails (%s): rule edits stay disabled', async (_, status, body) => {
    serve(yamlRevision, () => HttpResponse.json(body, { status }))
    renderApp(<PolicyTab gw={GW} sandboxRef={ref} />)
    const reason = 'Could not load the sandbox policy. Retry to edit rules.'
    await waitFor(() => expect(screen.getAllByText('allow_a').length).toBeGreaterThan(0))
    await screen.findByText(/Unavailable:/)
    expect(button('Edit YAML')).toBeDisabled()
    expect(button('Add rules')).toBeDisabled()
    await expectReason('Edit YAML', reason)
  })

  it('edit-policy dialog refuses a Cedar policy', async () => {
    renderApp(
      <EditPolicyDialog
        gw={GW}
        sandboxRef={ref}
        open
        onOpenChange={() => {}}
        policy={{ cedar_policy: {} }}
      />,
    )
    expect(await screen.findByText(CEDAR_POLICY_NOTICE)).toBeInTheDocument()
    expect(screen.queryByRole('textbox', { name: 'Policy' })).toBeNull()
    expect(screen.queryByRole('button', { name: /Apply policy/ })).toBeNull()
  })
})
