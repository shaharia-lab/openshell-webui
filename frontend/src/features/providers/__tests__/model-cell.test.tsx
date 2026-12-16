import { act, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { http, HttpResponse } from 'msw'
import { describe, expect, it, vi } from 'vitest'

import ProvidersPage from '../providers-page'
import type { ModelInfo, ProviderModelsResult } from '@/api/types'
import { usePreferences } from '@/lib/preferences'
import { renderApp } from '@/test/render'
import { gateway, server, setSession } from '@/test/server'

const UNKNOWN_TIP = "this server doesn't report which model is active"

const provider = (
  name: string,
  type = 'llamacpp-openai',
  config: Record<string, string> = {},
  workspace = 'default',
) => ({ metadata: { id: `${workspace}/${name}`, name, workspace }, type, config })

const llama = provider('llama')
const openai = provider('openai', 'openai', { model: 'gpt-5' })

const endpoint = (models: ModelInfo[]): ProviderModelsResult => ({
  source: 'endpoint',
  server: 'llamacpp',
  models,
})

type Reply = ProviderModelsResult | (() => Response | Promise<Response>)

/** Serves `providers` and per-provider model results; returns the model requests seen. */
function setup(replies: Record<string, Reply> = {}, providers: object[] = [llama, openai]): URL[] {
  const calls: URL[] = []
  server.use(
    http.get('/api/gw/:gw/providers', () => HttpResponse.json({ providers })),
    http.get('/api/gw/:gw/providers/:name/models', ({ request, params }) => {
      calls.push(new URL(request.url))
      const reply = replies[params.name as string] ?? {
        source: 'unsupported',
        reason: 'not-inference',
      }
      return typeof reply === 'function' ? reply() : HttpResponse.json(reply)
    }),
    http.post('/api/gw/:gw/call/:method', () => HttpResponse.json({})),
  )
  return calls
}

/** The Model cell of the row named `name`. */
async function modelCell(name: string) {
  const row = await waitFor(() => {
    const found = screen
      .getAllByRole('row')
      .find((r) => within(r).queryAllByRole('cell')[0]?.textContent === name)
    if (!found) throw new Error(`no row ${name}`)
    return found
  })
  const headers = screen.getAllByRole('columnheader').map((h) => h.textContent)
  const index = headers.findIndex((h) => h?.includes('Model'))
  expect(index).toBeGreaterThan(-1)
  return within(within(row).getAllByRole('cell')[index])
}

function gate() {
  let release!: () => void
  const promise = new Promise<void>((r) => (release = r))
  return { promise, release }
}

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms))

describe('ModelCell', () => {
  it('shows only configured values when discovery is off', async () => {
    const calls = setup()
    renderApp(<ProvidersPage />, { route: '/providers' })
    expect(await (await modelCell('openai')).findByText('gpt-5 (configured)')).toBeInTheDocument()
    expect((await modelCell('llama')).getByText('—')).toBeInTheDocument()
    await sleep(50)
    expect(calls).toHaveLength(0)
  })

  it('shows a loaded model with its context', async () => {
    setSession({ model_discovery: true })
    setup({
      llama: endpoint([
        { id: 'ggml-org/gemma-4-E4B-it-GGUF:Q4_0', status: 'loaded', context: 32768 },
      ]),
    })
    renderApp(<ProvidersPage />, { route: '/providers' })
    const cell = await modelCell('llama')
    const name = await cell.findByText('gemma-4-E4B-it-GGUF:Q4_0')
    expect(name).toHaveAttribute('title', 'ggml-org/gemma-4-E4B-it-GGUF:Q4_0')
    expect(cell.getByText('32k ctx')).toBeInTheDocument()
    expect(cell.getByRole('img', { name: 'loaded' })).toBeInTheDocument()
  })

  it('marks loading, unloaded and unknown models', async () => {
    setSession({ model_discovery: true })
    setup(
      {
        a: endpoint([{ id: 'm-loading', status: 'loading' }]),
        b: endpoint([{ id: 'm-unloaded', status: 'unloaded' }]),
        c: endpoint([{ id: 'm-unknown', status: 'unknown' }]),
      },
      [provider('a'), provider('b'), provider('c')],
    )
    renderApp(<ProvidersPage />, { route: '/providers' })
    const a = await modelCell('a')
    await a.findByText('m-loading')
    expect(a.getByRole('status', { name: 'loading' })).toBeInTheDocument()
    const b = await modelCell('b')
    await b.findByText('m-unloaded')
    expect(b.getByRole('img', { name: 'unloaded' })).toBeInTheDocument()
    const c = await modelCell('c')
    const unknown = await c.findByText('m-unknown')
    expect(c.queryByRole('img')).toBeNull()
    expect(c.queryByRole('status')).toBeNull()
    expect(unknown.getAttribute('title')).toContain(UNKNOWN_TIP)
  })

  it('collapses several models into +N and lists them all', async () => {
    setSession({ model_discovery: true })
    setup({
      llama: endpoint([
        { id: 'org/one', status: 'loaded' },
        { id: 'org/two', status: 'loaded' },
      ]),
    })
    renderApp(<ProvidersPage />, { route: '/providers' })
    const cell = await modelCell('llama')
    await cell.findByText('one')
    const user = userEvent.setup()
    await user.click(cell.getByRole('button', { name: /\+1/ }))
    const menu = await screen.findByRole('menu')
    expect(within(menu).getByText('one')).toBeInTheDocument()
    expect(within(menu).getByText('two')).toBeInTheDocument()
    expect(within(menu).getAllByRole('img', { name: 'loaded' })).toHaveLength(2)
  })

  it('renders duplicate model names', async () => {
    const errors = vi.spyOn(console, 'error').mockImplementation(() => {})
    setSession({ model_discovery: true })
    setup({
      llama: endpoint([
        { id: 'org/x', status: 'unknown' },
        { id: 'other/x', status: 'unknown' },
      ]),
    })
    renderApp(<ProvidersPage />, { route: '/providers' })
    const cell = await modelCell('llama')
    await cell.findByText('x')
    const user = userEvent.setup()
    await user.click(cell.getByRole('button', { name: /\+1/ }))
    const menu = await screen.findByRole('menu')
    expect(within(menu).getAllByText('x')).toHaveLength(2)
    expect(errors).not.toHaveBeenCalled()
    errors.mockRestore()
  })

  it('says when no models are served or the endpoint is unreachable', async () => {
    setSession({ model_discovery: true })
    setup(
      {
        empty: endpoint([]),
        slow: { source: 'unreachable', reason: 'timeout' },
        full: { source: 'unreachable', reason: 'busy' },
      },
      [provider('empty'), provider('slow'), provider('full')],
    )
    renderApp(<ProvidersPage />, { route: '/providers' })
    expect(await (await modelCell('empty')).findByText('no models served')).toBeInTheDocument()
    const slow = await (await modelCell('slow')).findByText('endpoint unreachable')
    expect(slow).toHaveAttribute('title', 'timeout')
    expect(await (await modelCell('full')).findByText('endpoint unreachable')).toBeInTheDocument()
  })

  it('falls back to the configured model when unsupported', async () => {
    setSession({ model_discovery: true })
    const calls = setup()
    renderApp(<ProvidersPage />, { route: '/providers' })
    await waitFor(() => expect(calls.some((u) => u.pathname.endsWith('/openai/models'))).toBe(true))
    const cell = await modelCell('openai')
    expect(await cell.findByText('gpt-5 (configured)')).toBeInTheDocument()
    expect(cell.queryByRole('img')).toBeNull()
  })

  it('falls back quietly when the lookup fails', async () => {
    setSession({ model_discovery: true })
    const calls = setup({
      llama: () =>
        HttpResponse.json({ error: 'provider not found', code: 'NotFound' }, { status: 404 }),
    })
    renderApp(<ProvidersPage />, { route: '/providers' })
    const cell = await modelCell('llama')
    expect(await cell.findByText('—')).toBeInTheDocument()
    await sleep(100)
    expect(screen.queryByText(/provider not found/)).toBeNull()
    expect(calls.filter((u) => u.pathname.endsWith('/llama/models'))).toHaveLength(1)
  })

  it('offers a retry after a failed lookup, keeping the configured model', async () => {
    setSession({ model_discovery: true })
    let fail = true
    const calls = setup(
      {
        cfg: () =>
          fail
            ? HttpResponse.json({ error: 'timed out', code: 'Timeout' }, { status: 504 })
            : HttpResponse.json(endpoint([{ id: 'org/qwen', status: 'loaded' }])),
      },
      [provider('cfg', 'llamacpp-openai', { model: 'qwen' })],
    )
    renderApp(<ProvidersPage />, { route: '/providers' })
    const cell = await modelCell('cfg')
    expect(await cell.findByText('qwen (configured)')).toBeInTheDocument()
    const retry = await cell.findByRole('button', { name: 'Refresh models of cfg' })
    fail = false
    await userEvent.setup().click(retry)
    expect(await cell.findByText('qwen')).toBeInTheDocument()
    expect(cell.queryByText('qwen (configured)')).toBeNull()
    expect(calls.filter((u) => u.pathname.endsWith('/cfg/models'))).toHaveLength(2)
  })

  it('offers no refresh for unsupported rows or rows that cannot be looked up', async () => {
    setSession({ model_discovery: true })
    const noWs = {
      metadata: { id: 'x', name: 'nows', workspace: '' },
      type: 'openai',
      config: { model: 'gpt-4' },
    }
    setup({}, [openai, noWs])
    renderApp(<ProvidersPage />, { route: '/providers' })
    const cell = await modelCell('openai')
    await cell.findByText('gpt-5 (configured)')
    await sleep(50)
    expect(cell.queryByRole('button')).toBeNull()
    act(() => usePreferences.setState({ workspace: '*' }))
    const nows = await modelCell('nows')
    await nows.findByText('gpt-4 (configured)')
    expect(nows.queryByRole('button')).toBeNull()
  })

  it('refresh re-queries the endpoint', async () => {
    setSession({ model_discovery: true })
    const calls = setup({ llama: endpoint([{ id: 'm', status: 'loaded' }]) })
    renderApp(<ProvidersPage />, { route: '/providers' })
    const cell = await modelCell('llama')
    await cell.findByText('m')
    const button = cell.getByRole('button', { name: 'Refresh models of llama' })
    expect(button).toHaveAttribute('title', 'Refresh models (may show results up to 5 s old)')
    await userEvent.setup().click(button)
    await waitFor(() =>
      expect(calls.filter((u) => u.pathname.endsWith('/llama/models'))).toHaveLength(2),
    )
  })

  it('queries each row with its own workspace in all-workspaces mode', async () => {
    setSession({ model_discovery: true })
    const calls = setup({}, [provider('pa', 'x', {}, 'a'), provider('pb', 'x', {}, 'b')])
    renderApp(<ProvidersPage />, { route: '/providers' })
    act(() => usePreferences.setState({ workspace: '*' }))
    await waitFor(() => {
      const seen = new Set(calls.map((u) => u.searchParams.get('workspace')))
      expect(seen).toEqual(new Set(['a', 'b']))
    })
    expect(calls.some((u) => u.searchParams.get('workspace') === '*')).toBe(false)
  })

  it('falls back to the configured model when a row cannot be looked up', async () => {
    setSession({ model_discovery: true })
    const noWs = {
      metadata: { id: 'x', name: 'nows', workspace: '' },
      type: 'openai',
      config: { model: 'gpt-5' },
    }
    const calls = setup({}, [noWs])
    renderApp(<ProvidersPage />, { route: '/providers' })
    act(() => usePreferences.setState({ workspace: '*' }))
    expect(await (await modelCell('nows')).findByText('gpt-5 (configured)')).toBeInTheDocument()
    expect(calls).toHaveLength(0)
  })

  it('does not show old rows or look them up after a workspace switch', async () => {
    setSession({ model_discovery: true })
    const calls = setup({ 'old-a': endpoint([{ id: 'old-model', status: 'loaded' }]) })
    const pending = gate()
    server.use(
      http.get('/api/gw/:gw/providers', async ({ request }) => {
        if (new URL(request.url).searchParams.get('workspace') === 'b') {
          await pending.promise
          return HttpResponse.json({ providers: [provider('new-b', 'x', {}, 'b')] })
        }
        return HttpResponse.json({ providers: [provider('old-a')] })
      }),
    )
    renderApp(<ProvidersPage />, { route: '/providers' })
    expect(await (await modelCell('old-a')).findByText('old-model')).toBeInTheDocument()
    const before = calls.length
    act(() => usePreferences.setState({ workspace: 'b' }))
    await waitFor(() => expect(screen.queryByText('old-a')).toBeNull())
    await sleep(100)
    expect(screen.queryByText('old-a')).toBeNull()
    expect(calls).toHaveLength(before)
    pending.release()
    expect(await screen.findByText('new-b')).toBeInTheDocument()
    expect(
      calls.some((u) => u.pathname.endsWith('/old-a/models') && calls.indexOf(u) >= before),
    ).toBe(false)
  })

  it('does not show old rows or look them up after a gateway switch', async () => {
    setSession({ model_discovery: true })
    const calls = setup({ 'old-a': endpoint([{ id: 'old-model', status: 'loaded' }]) }, [
      provider('old-a'),
    ])
    const pending = gate()
    server.use(
      http.get('/api/gateways', () =>
        HttpResponse.json([gateway, { ...gateway, name: 'gw-2', active: false }]),
      ),
      http.get('/api/gw/gw-2/providers', async () => {
        await pending.promise
        return HttpResponse.json({ providers: [] })
      }),
    )
    renderApp(<ProvidersPage />, { route: '/providers' })
    expect(await (await modelCell('old-a')).findByText('old-model')).toBeInTheDocument()
    act(() => usePreferences.setState({ gateway: 'gw-2' }))
    await waitFor(() => expect(screen.queryByText('old-a')).toBeNull())
    await sleep(100)
    expect(screen.queryByText('old-a')).toBeNull()
    expect(calls.some((u) => u.pathname === '/api/gw/gw-2/providers/old-a/models')).toBe(false)
    pending.release()
  })
})
