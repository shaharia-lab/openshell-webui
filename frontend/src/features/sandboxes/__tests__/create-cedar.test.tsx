import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { toast } from 'sonner'
import { afterEach, beforeAll, describe, expect, it } from 'vitest'

import { CreateSandboxDialog } from '../create-sandbox-dialog'
import { CEDAR_POLICY_NOTICE } from '@/lib/policy'
import { renderApp } from '@/test/render'
import { server } from '@/test/server'

// CodeMirror measures text ranges; jsdom has no layout.
beforeAll(() => {
  const rects = () => ({ length: 0, item: () => null, [Symbol.iterator]: [][Symbol.iterator] })
  Range.prototype.getClientRects ??= rects as unknown as () => DOMRectList
  Range.prototype.getBoundingClientRect ??= () => new DOMRect()
})

// Toasts live in a module-level store; do not let one test's toast reach the next.
afterEach(() => {
  toast.dismiss()
})

const sandbox = (name: string) => ({ metadata: { id: name, name, workspace: 'default' } })

/** Records every CreateSandbox and UpdateConfig call. */
function serve() {
  const calls: string[] = []
  server.use(
    http.get('/api/gw/:gw/sandboxes', () =>
      HttpResponse.json({ sandboxes: [sandbox('cedar-box'), sandbox('yaml-box')] }),
    ),
    http.get('/api/gw/:gw/sandboxes/cedar-box/policy', () =>
      HttpResponse.json({ revision: { policy: { cedar_policy: {} } } }),
    ),
    http.get('/api/gw/:gw/sandboxes/yaml-box/policy', () =>
      HttpResponse.json({
        revision: {
          policy: {
            network_policies: {
              allow_a: {
                name: 'allow_a',
                endpoints: [
                  {
                    host: 'a.example.test',
                    port: 443,
                    protocol: 'rest',
                    access: 'NETWORK_ACCESS_PRESET_READ_WRITE',
                    enforcement: 'NETWORK_ENFORCEMENT_MODE_ENFORCE',
                  },
                ],
                binaries: [{ path: '/usr/bin/curl' }],
              },
            },
          },
        },
      }),
    ),
    http.post('/api/convert/policy', () => HttpResponse.json({ cedar_policy: {} })),
    http.post('/api/gw/:gw/call/:method', ({ params }) => {
      calls.push(params.method as string)
      return HttpResponse.json({})
    }),
  )
  return calls
}

async function open() {
  renderApp(<CreateSandboxDialog open onOpenChange={() => {}} />)
  const user = userEvent.setup()
  await user.click(await screen.findByRole('button', { name: /Network access/ }))
  return user
}

async function pickBase(user: ReturnType<typeof userEvent.setup>, name: string) {
  const select = screen.getByRole('combobox', { name: 'Policy base' })
  await waitFor(() => expect(select).toBeEnabled())
  await user.click(select)
  await user.click(await screen.findByRole('option', { name: `Copy policy of ${name}` }))
}

async function loadYaml(user: ReturnType<typeof userEvent.setup>, text: string) {
  await user.upload(screen.getByLabelText('Policy file'), new File([text], 'policy.yaml'))
  await screen.findByRole('button', { name: /Back to the form/ })
}

describe('Create sandbox with a Cedar policy', () => {
  it('copying from a Cedar sandbox is refused', async () => {
    serve()
    const user = await open()
    await pickBase(user, 'cedar-box')
    expect((await screen.findAllByText(CEDAR_POLICY_NOTICE)).length).toBeGreaterThan(0)
    expect(screen.getByRole('combobox', { name: 'Policy base' })).toHaveTextContent(
      'Gateway default',
    )
    expect(screen.queryByText(/Kept from/)).toBeNull()
  })

  it('converting Cedar YAML to the form keeps the editor text', async () => {
    serve()
    const user = await open()
    await loadYaml(user, 'cedar_policy: {}')
    await user.click(screen.getByRole('button', { name: /Back to the form/ }))
    expect((await screen.findAllByText(CEDAR_POLICY_NOTICE)).length).toBeGreaterThan(0)
    expect(screen.getByRole('button', { name: /Back to the form/ })).toBeInTheDocument()
    expect(screen.getAllByLabelText('Policy YAML')[0]).toHaveTextContent('cedar_policy: {}')
  })

  it('submitting Cedar YAML sends nothing', async () => {
    const calls = serve()
    const user = await open()
    await user.type(screen.getByLabelText('Name'), 'agent-1')
    await loadYaml(user, 'cedar_policy: {}')
    await user.click(screen.getByRole('button', { name: 'Create sandbox' }))
    const dialog = screen.getByRole('dialog')
    expect(await within(dialog).findByText(CEDAR_POLICY_NOTICE)).toBeInTheDocument()
    expect(calls).toEqual([])
  })

  it('YAML copy still works', async () => {
    serve()
    const user = await open()
    await pickBase(user, 'yaml-box')
    expect((await screen.findAllByText('Kept from yaml-box')).length).toBeGreaterThan(0)
    expect(screen.getByLabelText('Binary path')).toHaveValue('/usr/bin/curl')
    expect(screen.getByLabelText('Host and port')).toHaveValue('a.example.test:443')
    expect(screen.queryByText(CEDAR_POLICY_NOTICE)).toBeNull()
  })
})
