import { act, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { createRef } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'

import { SecretValueInput, type SecretValueHandle } from '../secret-value-input'

const VALUE = 'not-a-real-secret-9c1e'

function setup(onBlockedChange?: (blocked: boolean) => void) {
  const handle = createRef<SecretValueHandle>()
  const utils = render(
    <SecretValueInput id="v" handleRef={handle} onBlockedChange={onBlockedChange} />,
  )
  return { handle, ...utils, user: userEvent.setup() }
}

const fileInput = () => screen.getByLabelText('Secret file')
const typed = () => screen.getByLabelText('Secret value') as HTMLInputElement

/** A file whose read finishes when `resolve` is called. */
function slowFile(text: string, name: string) {
  const file = new File([text], name)
  let resolve!: () => void
  const done = new Promise<void>((r) => (resolve = r))
  Object.defineProperty(file, 'arrayBuffer', {
    value: async () => {
      await done
      return new TextEncoder().encode(text).buffer
    },
  })
  return { file, resolve: () => act(async () => resolve()) }
}

const bytesFile = (bytes: number[], name = 'f.bin') => new File([new Uint8Array(bytes)], name)

afterEach(() => vi.restoreAllMocks())

describe('SecretValueInput', () => {
  it('loads a multi-line file without rendering it', async () => {
    const { handle, user } = setup()
    const text = '-----BEGIN KEY-----\nabc\n-----END KEY-----\n'
    await user.upload(fileInput(), new File([text], 'key.pem'))
    expect(await screen.findByText('Loaded key.pem (42 bytes)')).toBeInTheDocument()
    expect(document.body.innerHTML).not.toContain('BEGIN KEY')
    expect(typed()).toBeDisabled()
    expect(handle.current!.take()).toBe(text)
    expect(handle.current!.take()).toBe('')
  })

  it('refuses files over 8192 bytes without reading them', async () => {
    const { handle, user } = setup()
    const file = new File(['a'.repeat(8193)], 'big.txt')
    const read = vi.fn()
    Object.defineProperty(file, 'arrayBuffer', { value: read })
    await user.upload(fileInput(), file)
    expect(
      screen.getByText("The file must be 1 to 8192 bytes (the gateway's limit)."),
    ).toBeInTheDocument()
    expect(read).not.toHaveBeenCalled()
    expect(handle.current!.take()).toBe('')
  })

  it('refuses an empty file', async () => {
    const { user } = setup()
    await user.upload(fileInput(), new File([], 'empty.txt'))
    expect(
      screen.getByText("The file must be 1 to 8192 bytes (the gateway's limit)."),
    ).toBeInTheDocument()
  })

  it('take() clears the typed value', async () => {
    const { handle, user } = setup()
    await user.type(typed(), VALUE)
    expect(typed()).toHaveAttribute('type', 'password')
    expect(typed()).toHaveAttribute('autocomplete', 'new-password')
    let value = ''
    act(() => {
      value = handle.current!.take()
    })
    expect(value).toBe(VALUE)
    expect(typed().value).toBe('')
  })

  it('preserves a trailing newline and whitespace exactly', async () => {
    const { handle, user } = setup()
    await user.upload(fileInput(), new File([' a b \n\n'], 'ws.txt'))
    await screen.findByText('Loaded ws.txt (7 bytes)')
    expect(handle.current!.take()).toBe(' a b \n\n')
  })

  it('keeps a UTF-8 BOM', async () => {
    const { handle, user } = setup()
    await user.upload(fileInput(), bytesFile([0xef, 0xbb, 0xbf, 0x61]))
    await screen.findByText('Loaded f.bin (4 bytes)')
    expect(handle.current!.take()).toBe('﻿a')
  })

  it('rejects invalid UTF-8', async () => {
    const { handle, user } = setup()
    await user.upload(fileInput(), bytesFile([0xff, 0xfe, 0x61]))
    expect(await screen.findByText('The file is not valid UTF-8 text.')).toBeInTheDocument()
    expect(handle.current!.take()).toBe('')
  })

  it('reports reading while a file loads', async () => {
    const reading = vi.fn()
    const { user } = setup(reading)
    const slow = slowFile('abc', 'a.pem')
    await user.upload(fileInput(), slow.file)
    expect(reading).toHaveBeenLastCalledWith(true)
    await slow.resolve()
    expect(reading).toHaveBeenLastCalledWith(false)
    expect(screen.getByText('Loaded a.pem (3 bytes)')).toBeInTheDocument()
  })

  it('ignores a read that finishes after Clear', async () => {
    const reading = vi.fn()
    const { handle, user } = setup(reading)
    const slow = slowFile('abc', 'a.pem')
    await user.upload(fileInput(), slow.file)
    await user.click(screen.getByRole('button', { name: 'Clear' }))
    expect(reading).toHaveBeenLastCalledWith(false)
    await slow.resolve()
    expect(screen.queryByText(/Loaded/)).toBeNull()
    expect(handle.current!.take()).toBe('')
  })

  it('ignores an earlier read when a second file is chosen', async () => {
    const { handle, user } = setup()
    const a = slowFile('content-a', 'a.pem')
    await user.upload(fileInput(), a.file)
    await user.upload(fileInput(), new File(['content-b'], 'b.pem'))
    await screen.findByText('Loaded b.pem (9 bytes)')
    await a.resolve()
    expect(screen.getByText('Loaded b.pem (9 bytes)')).toBeInTheDocument()
    expect(handle.current!.take()).toBe('content-b')
  })

  it('selecting a file clears the typed value at once', async () => {
    const { handle, user } = setup()
    await user.type(typed(), VALUE)
    const slow = slowFile('abc', 'a.pem')
    await user.upload(fileInput(), slow.file)
    expect(typed().value).toBe('')
    await slow.resolve()
    expect(handle.current!.take()).toBe('abc')
  })

  for (const [what, file] of [
    ['invalid UTF-8', () => bytesFile([0xff, 0xfe, 0x61])],
    ['too large', () => new File(['a'.repeat(8193)], 'big.txt')],
    ['empty', () => new File([], 'empty.txt')],
  ] as const) {
    it(`a failed load (${what}) never falls back to the typed value`, async () => {
      const blocked = vi.fn()
      const { handle, user } = setup(blocked)
      await user.type(typed(), VALUE)
      await user.upload(fileInput(), file())
      await waitFor(() => expect(blocked).toHaveBeenLastCalledWith(true))
      expect(screen.getByText('No value: type one or load another file.')).toBeInTheDocument()
      expect(typed().value).toBe('')
      expect(handle.current!.take()).toBe('')
      // Still blocked after take(): only typing or a new load unblocks.
      expect(blocked).toHaveBeenLastCalledWith(true)
      await user.type(typed(), 'x')
      expect(blocked).toHaveBeenLastCalledWith(false)
      expect(handle.current!.take()).toBe('x')
    })
  }

  it('a new file after a failed load unblocks', async () => {
    const blocked = vi.fn()
    const { handle, user } = setup(blocked)
    await user.upload(fileInput(), bytesFile([0xff]))
    await waitFor(() => expect(blocked).toHaveBeenLastCalledWith(true))
    await user.upload(fileInput(), new File(['ok'], 'ok.txt'))
    await screen.findByText('Loaded ok.txt (2 bytes)')
    expect(blocked).toHaveBeenLastCalledWith(false)
    expect(handle.current!.take()).toBe('ok')
  })

  it('ignores a read that finishes after unmount', async () => {
    const reading = vi.fn()
    const errors = vi.spyOn(console, 'error')
    const { user, unmount } = setup(reading)
    const slow = slowFile('abc', 'a.pem')
    await user.upload(fileInput(), slow.file)
    const callsAtUnmount = reading.mock.calls.length
    unmount()
    await slow.resolve()
    expect(reading.mock.calls.length).toBe(callsAtUnmount)
    expect(errors).not.toHaveBeenCalled()
  })
})
