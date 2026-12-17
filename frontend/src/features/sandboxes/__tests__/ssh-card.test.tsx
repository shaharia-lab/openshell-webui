import { screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { describe, expect, it, vi } from 'vitest'

import { SshCard } from '../detail/ssh-card'
import type { SshConfig } from '@/api/types'
import { usePreferences } from '@/lib/preferences'
import { renderApp } from '@/test/render'
import { GW, server } from '@/test/server'

const TEXT =
  'Host openshell-demo.team\n    User sandbox\n    ProxyCommand openshell ssh-proxy --name demo\n'
const COMMAND = 'openshell -g test-gw --workspace team sandbox ssh-config demo'

function serve(body: Partial<SshConfig> = {}) {
  const seen: { workspace: string | null } = { workspace: null }
  server.use(
    http.get('/api/gw/:gw/sandboxes/:name/ssh-config', ({ request }) => {
      seen.workspace = new URL(request.url).searchParams.get('workspace')
      return HttpResponse.json({ text: TEXT, cli_found: true, cli_command: COMMAND, ...body })
    }),
  )
  return seen
}

const ref = { workspace: 'team', name: 'demo' }

describe('SshCard', () => {
  it("requests the sandbox's own workspace and shows the block", async () => {
    const seen = serve()
    renderApp(<SshCard gw={GW} sandboxRef={ref} />)
    usePreferences.setState({ workspace: '*' })
    expect(await screen.findByText(/Host openshell-demo\.team/)).toBeInTheDocument()
    expect(seen.workspace).toBe('team')
    expect(screen.getByText(/ssh openshell-demo\.team/)).toBeInTheDocument()

    const writeText = vi.fn().mockResolvedValue(undefined)
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true })
    await userEvent.click(screen.getByRole('button', { name: 'Copy SSH config' }))
    await waitFor(() => expect(writeText).toHaveBeenCalledWith(TEXT))
  })

  it('shows the CLI note when cli_found is false', async () => {
    serve({ cli_found: false })
    renderApp(<SshCard gw={GW} sandboxRef={ref} />)
    expect(await screen.findByText(/not on the WebUI's PATH/)).toBeInTheDocument()
    expect(screen.getByText(COMMAND)).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Copy command' })).toBeInTheDocument()
  })

  it('hides the note when cli_found is true', async () => {
    serve()
    renderApp(<SshCard gw={GW} sandboxRef={ref} />)
    await screen.findByText(/Host openshell-demo\.team/)
    expect(screen.queryByText(/not on the WebUI's PATH/)).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Copy command' })).not.toBeInTheDocument()
  })
})
