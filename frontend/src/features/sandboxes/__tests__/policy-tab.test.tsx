import { screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { describe, expect, it } from 'vitest'

import { PolicyTab } from '../detail/policy-tab'
import { EditPolicyDialog } from '@/features/policy/edit-policy-dialog'
import { CEDAR_POLICY_NOTICE } from '@/lib/policy'
import { renderApp } from '@/test/render'
import { GW, server, setSession } from '@/test/server'

// CodeMirror measures text ranges, which jsdom does not implement.
Range.prototype.getClientRects ??= () =>
  Object.assign([], { item: () => null }) as unknown as DOMRectList
Range.prototype.getBoundingClientRect ??= () => new DOMRect()

const ref = { workspace: 'default', name: 'box' }
const yamlRevision = {
  revision: {
    version: 1,
    policy: {
      network_policies: {
        allow_a: {
          endpoints: [
            { host: 'a.example.test', port: 443 },
            { host: 'b.example.test', port: 443 },
          ],
          binaries: [{ path: '/usr/bin/curl' }, { path: '/usr/bin/wget' }],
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

/** Rule removal: the per-rule actions menu and the endpoint/binary remove buttons. */
const RULE_MUTATION = /^(Actions for rule|Remove )/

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
    expect(screen.queryByRole('button', { name: RULE_MUTATION })).toBeNull()
    expect(screen.getByRole('button', { name: /Retry/ })).toBeInTheDocument()
    await expectReason('Edit YAML', reason)
  })

  it('effective policy fails: Retry recovers rule edits', async () => {
    let fail = true
    serve(yamlRevision, () =>
      fail
        ? HttpResponse.json({ error: 'no', code: 'PermissionDenied' }, { status: 403 })
        : HttpResponse.json({ policy: yamlRevision.revision.policy }),
    )
    renderApp(<PolicyTab gw={GW} sandboxRef={ref} />)
    const retry = await screen.findByRole('button', { name: /Retry/ })
    fail = false
    await userEvent.setup().click(retry)
    await waitFor(() => expect(button('Edit YAML')).toBeEnabled())
    expect(button('Actions for rule allow_a')).toBeEnabled()
  })

  it('no rule removal while the policy is being checked', async () => {
    serve(yamlRevision, () => new Promise<Response>(() => {}))
    renderApp(<PolicyTab gw={GW} sandboxRef={ref} />)
    await waitFor(() => expect(screen.getAllByText('allow_a').length).toBeGreaterThan(0))
    expect(button('Edit YAML')).toBeDisabled()
    expect(screen.queryByRole('button', { name: RULE_MUTATION })).toBeNull()
  })

  describe('open edit dialogs need a confirmed YAML policy', () => {
    /** Serves a YAML policy whose effective-policy answer the test can switch; records writes. */
    function serveSwitchable() {
      const state = { effective: 'yaml' as 'yaml' | 'fail' | 'hang' }
      const writes: string[] = []
      serve(yamlRevision, () => {
        if (state.effective === 'fail')
          return HttpResponse.json({ error: 'no', code: 'PermissionDenied' }, { status: 403 })
        if (state.effective === 'hang') return new Promise<Response>(() => {})
        return HttpResponse.json({
          policy: yamlRevision.revision.policy,
          policy_source: 'POLICY_SOURCE_SANDBOX',
        })
      })
      server.use(
        http.post('/api/gw/:gw/call/:method', ({ params }) => {
          writes.push(String(params.method))
          return HttpResponse.json({ version: 2 })
        }),
        http.post('/api/convert/policy', () => HttpResponse.json(yamlRevision.revision.policy)),
      )
      return { state, writes }
    }

    const isEffective = (q: { queryKey: readonly unknown[] }) =>
      JSON.stringify(q.queryKey).includes('effective-policy')

    it('an open Edit YAML dialog closes when the policy check starts failing', async () => {
      const { state, writes } = serveSwitchable()
      const { client } = renderApp(<PolicyTab gw={GW} sandboxRef={ref} />)
      const user = userEvent.setup()
      await waitFor(() => expect(button('Edit YAML')).toBeEnabled())
      await user.click(button('Edit YAML'))
      expect(await screen.findByRole('button', { name: /Apply policy/ })).toBeInTheDocument()
      state.effective = 'fail'
      await client.refetchQueries({ predicate: isEffective })
      await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
      expect(screen.queryByRole('button', { name: /Apply policy/ })).toBeNull()
      expect(writes).toEqual([])
    })

    it('an open Add rules dialog closes while the policy is being checked again', async () => {
      const { state, writes } = serveSwitchable()
      const { client } = renderApp(<PolicyTab gw={GW} sandboxRef={ref} />)
      const user = userEvent.setup()
      await waitFor(() => expect(button('Add rules')).toBeEnabled())
      await user.click(button('Add rules'))
      expect(await screen.findByRole('dialog')).toBeInTheDocument()
      state.effective = 'hang'
      void client.resetQueries({ predicate: isEffective })
      await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
      // Back to YAML: the dialog does not pop open again by itself.
      state.effective = 'yaml'
      await client.resetQueries({ predicate: isEffective })
      await waitFor(() => expect(button('Add rules')).toBeEnabled())
      expect(screen.queryByRole('dialog')).toBeNull()
      expect(writes).toEqual([])
    })

    it('Apply re-checks the policy and refuses when it is no longer confirmed YAML', async () => {
      const { state, writes } = serveSwitchable()
      renderApp(<PolicyTab gw={GW} sandboxRef={ref} />)
      const user = userEvent.setup()
      await waitFor(() => expect(button('Edit YAML')).toBeEnabled())
      await user.click(button('Edit YAML'))
      const apply = await screen.findByRole('button', { name: /Apply policy/ })
      // The gateway now fails the check, but nothing has refetched yet.
      state.effective = 'fail'
      await user.click(apply)
      await screen.findByRole('button', { name: /Retry/ })
      expect(writes).toEqual([])
    })

    it('Apply still writes when the re-check confirms YAML', async () => {
      const { writes } = serveSwitchable()
      renderApp(<PolicyTab gw={GW} sandboxRef={ref} />)
      const user = userEvent.setup()
      await waitFor(() => expect(button('Edit YAML')).toBeEnabled())
      await user.click(button('Edit YAML'))
      await user.click(await screen.findByRole('button', { name: /Apply policy/ }))
      await waitFor(() => expect(writes).toEqual(['UpdateConfig']))
    })

    it('rule removal re-checks the policy and refuses when it is not confirmed YAML', async () => {
      const { state, writes } = serveSwitchable()
      renderApp(<PolicyTab gw={GW} sandboxRef={ref} />)
      const user = userEvent.setup()
      await user.click(await screen.findByRole('button', { name: 'Actions for rule allow_a' }))
      await user.click(await screen.findByRole('menuitem', { name: /Remove rule/ }))
      state.effective = 'fail'
      await user.click(await screen.findByRole('button', { name: 'Remove' }))
      expect(await screen.findByText(/so nothing was changed/)).toBeInTheDocument()
      expect(writes).toEqual([])
    })
  })

  it('edit-policy dialog refuses a Cedar policy', async () => {
    renderApp(
      <EditPolicyDialog
        gw={GW}
        sandboxRef={ref}
        open
        onOpenChange={() => {}}
        policy={{ cedar_policy: {} }}
        beforeSubmit={async () => {}}
      />,
    )
    expect(await screen.findByText(CEDAR_POLICY_NOTICE)).toBeInTheDocument()
    expect(screen.queryByRole('textbox', { name: 'Policy' })).toBeNull()
    expect(screen.queryByRole('button', { name: /Apply policy/ })).toBeNull()
  })
})
