import { screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { describe, expect, it } from 'vitest'

import { ProposalsTab } from '../detail/proposals-tab'
import type { ApproveAllDraftChunksRequest, PolicyChunk } from '@/gen/openshell'
import { CEDAR_POLICY_NOTICE } from '@/lib/policy'
import { renderApp } from '@/test/render'
import { GW, server, yamlEffectivePolicy } from '@/test/server'

const chunk = (id: string, extra: Partial<PolicyChunk> = {}): PolicyChunk => ({
  id,
  status: 'pending',
  rule_name: `allow_${id}`,
  review_token: `token-${id}`,
  binary: '/usr/bin/curl',
  proposed_rule: { endpoints: [{ host: `${id}.example.com`, port: 443 }] },
  ...extra,
})

describe('ProposalsTab', () => {
  it('approves all pending proposals except security-flagged ones', async () => {
    let approveAll: ApproveAllDraftChunksRequest | undefined
    server.use(
      http.post('/api/gw/:gw/call/GetDraftPolicy', () =>
        HttpResponse.json({
          chunks: [
            chunk('a'),
            chunk('b', { security_notes: 'wildcard host' }),
            chunk('c'),
            chunk('d', { status: 'approved' }),
          ],
        }),
      ),
      http.post('/api/gw/:gw/call/ApproveAllDraftChunks', async ({ request }) => {
        approveAll = (await request.json()) as ApproveAllDraftChunksRequest
        return HttpResponse.json({ chunks_approved: 2, policy_version: 4 })
      }),
    )
    renderApp(<ProposalsTab gw={GW} sandboxRef={{ workspace: 'default', name: 'box' }} />)
    const user = userEvent.setup()

    expect(await screen.findByText('allow_a')).toBeInTheDocument()
    expect(screen.getByText('wildcard host')).toBeInTheDocument()
    // Approved proposals are filtered out of the default "pending" view.
    expect(screen.queryByText('allow_d')).not.toBeInTheDocument()

    await waitFor(() => expect(screen.getByRole('button', { name: /Approve all/ })).toBeEnabled())
    await user.click(screen.getByRole('button', { name: /Approve all/ }))
    expect(
      await screen.findByText(/1 proposal with security notes stays pending/),
    ).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: 'Approve all' }))

    await waitFor(() => expect(approveAll).toBeDefined())
    expect(approveAll).toEqual({
      sandbox: 'box',
      include_security_flagged: false,
      approvals: [
        { chunk_id: 'a', review_token: 'token-a' },
        { chunk_id: 'c', review_token: 'token-c' },
      ],
    })
  })
})

describe('ProposalsTab approval and the sandbox policy', () => {
  const ref = { workspace: 'default', name: 'box' }
  const yaml = { revision: { policy: { network_policies: {} } } }
  const RETRY_TEXT = 'Could not load the sandbox policy. Retry to approve proposals.'
  type Responder = () => Response | Promise<Response>

  function serve(
    policy: Responder,
    effective: Responder = () => HttpResponse.json(yamlEffectivePolicy()),
  ) {
    server.use(
      http.post('/api/gw/:gw/call/GetDraftPolicy', () =>
        HttpResponse.json({ chunks: [chunk('a'), chunk('b', { status: 'approved' })] }),
      ),
      http.get('/api/gw/:gw/sandboxes/:name/policy', policy),
      http.get('/api/gw/:gw/sandboxes/:name/effective-policy', effective),
    )
  }

  /** Renders the tab and shows every proposal, so Undo is visible too. */
  async function render() {
    renderApp(<ProposalsTab gw={GW} sandboxRef={ref} />)
    const user = userEvent.setup()
    await screen.findByText('allow_a')
    await user.click(screen.getByRole('button', { name: /^all/ }))
    await screen.findByText('allow_b')
    return user
  }

  const approvalButtons = () => [
    screen.getByRole('button', { name: /Approve all/ }),
    screen.getByRole('button', { name: 'Approve' }),
    screen.getByRole('button', { name: 'Undo' }),
  ]

  async function expectReason(user: ReturnType<typeof userEvent.setup>, reason: string) {
    await user.hover(screen.getByRole('button', { name: 'Undo' }).parentElement!)
    expect(await screen.findByText(reason)).toBeInTheDocument()
    await user.unhover(screen.getByRole('button', { name: 'Undo' }).parentElement!)
  }

  it('approval waits for the policy', async () => {
    let release!: () => void
    const held = new Promise<void>((r) => (release = r))
    serve(async () => {
      await held
      return HttpResponse.json(yaml)
    })
    const user = await render()
    for (const b of approvalButtons()) expect(b).toBeDisabled()
    await expectReason(user, 'Checking the sandbox policy…')
    release()
    await waitFor(() => {
      for (const b of approvalButtons()) expect(b).toBeEnabled()
    })
  })

  it('a failed policy request keeps approval disabled and offers retry', async () => {
    let fail = true
    serve(() =>
      fail ? HttpResponse.json({ error: 'boom' }, { status: 500 }) : HttpResponse.json(yaml),
    )
    const user = await render()
    expect(await screen.findByText(RETRY_TEXT)).toBeInTheDocument()
    for (const b of approvalButtons()) expect(b).toBeDisabled()
    fail = false
    await user.click(screen.getByRole('button', { name: /Retry/ }))
    await waitFor(() => {
      for (const b of approvalButtons()) expect(b).toBeEnabled()
    })
    expect(screen.queryByText(RETRY_TEXT)).toBeNull()
  })

  it('Cedar detected from the effective policy only', async () => {
    serve(
      () => HttpResponse.json({ revision: { policy: {} } }),
      () => HttpResponse.json({ policy: { cedar_policy: {} } }),
    )
    const user = await render()
    await waitFor(() => expect(screen.getByRole('button', { name: 'Reject' })).toBeEnabled())
    for (const b of approvalButtons()) expect(b).toBeDisabled()
    await expectReason(user, CEDAR_POLICY_NOTICE)
  })

  it('Cedar revision policy', async () => {
    serve(() => HttpResponse.json({ revision: { policy: { cedar_policy: {} } } }))
    const user = await render()
    await waitFor(() => expect(screen.getByRole('button', { name: 'Reject' })).toBeEnabled())
    expect(screen.getByRole('button', { name: 'Undo' })).toBeDisabled()
    await expectReason(user, CEDAR_POLICY_NOTICE)
  })

  it('older gateway', async () => {
    serve(
      () => HttpResponse.json(yaml),
      () => HttpResponse.json({ error: 'unimplemented', code: 'Unimplemented' }, { status: 501 }),
    )
    await render()
    await waitFor(() => {
      for (const b of approvalButtons()) expect(b).toBeEnabled()
    })
  })

  it.each([
    ['HTTP 500', 500, { error: 'boom' }],
    ['PermissionDenied', 403, { error: 'no', code: 'PermissionDenied' }],
  ])('effective policy fails (%s)', async (_, status, body) => {
    serve(
      () => HttpResponse.json(yaml),
      () => HttpResponse.json(body, { status }),
    )
    await render()
    expect(await screen.findByText(RETRY_TEXT)).toBeInTheDocument()
    for (const b of approvalButtons()) expect(b).toBeDisabled()
  })
})
