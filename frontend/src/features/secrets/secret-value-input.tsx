import { FileUpIcon, XIcon } from 'lucide-react'
import { useEffect, useImperativeHandle, useRef, useState, type RefObject } from 'react'

import { MAX_VALUE_BYTES } from './summary'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'

export interface SecretValueHandle {
  /** The loaded file's content, else the typed value; clears both. */
  take: () => string
  clear: () => void
}

/**
 * A write-only secret value: an uncontrolled password field plus "Load from
 * file" for multi-line values. The value lives only in the DOM input or a
 * private ref, never in React state, and a loaded file is never rendered.
 */
export function SecretValueInput({
  id,
  handleRef,
  invalid,
  onBlockedChange,
}: {
  id: string
  handleRef: RefObject<SecretValueHandle | null>
  invalid?: boolean
  /**
   * True while a file is being read, and after a failed load until the user
   * types or loads another file; the dialog disables submit until it turns false.
   */
  onBlockedChange?: (blocked: boolean) => void
}) {
  const inputRef = useRef<HTMLInputElement>(null)
  const fileRef = useRef<HTMLInputElement>(null)
  const contentRef = useRef<string | null>(null)
  // Every new file, Clear, take(), clear() and unmount bump this, so a read
  // that finishes later is dropped.
  const genRef = useRef(0)
  const mountedRef = useRef(false)
  const readingRef = useRef(false)
  // A failed load: there is no value (the typed one was cleared on selection).
  const failedRef = useRef(false)
  const blockedRef = useRef(false)
  const onBlockedRef = useRef(onBlockedChange)
  const [loaded, setLoaded] = useState<{ name: string; bytes: number } | null>(null)
  const [reading, setReadingState] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    onBlockedRef.current = onBlockedChange
  }, [onBlockedChange])

  useEffect(() => {
    mountedRef.current = true
    const gen = genRef
    const content = contentRef
    return () => {
      mountedRef.current = false
      gen.current++
      content.current = null
    }
  }, [])

  const report = () => {
    const blocked = readingRef.current || failedRef.current
    if (blockedRef.current !== blocked) {
      blockedRef.current = blocked
      onBlockedRef.current?.(blocked)
    }
  }

  const setReading = (name: string | null) => {
    if (!mountedRef.current) return
    setReadingState(name)
    readingRef.current = name !== null
    report()
  }

  /** A failed load: show why, and block submit until the user types or loads again. */
  const fail = (message: string) => {
    failedRef.current = true
    setError(message)
    setReading(null)
  }

  const unfail = () => {
    if (!failedRef.current) return
    failedRef.current = false
    setError(null)
    report()
  }

  const clearAll = () => {
    genRef.current++
    contentRef.current = null
    if (inputRef.current) inputRef.current.value = ''
    if (!mountedRef.current) return
    setLoaded(null)
    setError(null)
    setReading(null)
  }

  /** take() and clear(): drop the value; a failed load stays blocked. */
  const drop = () => {
    const failed = failedRef.current
    clearAll()
    if (failed && mountedRef.current) {
      failedRef.current = true
      report()
    }
  }

  useImperativeHandle(handleRef, () => ({
    take: () => {
      const value = failedRef.current ? '' : (contentRef.current ?? inputRef.current?.value ?? '')
      drop()
      return value
    },
    clear: drop,
  }))

  const onFile = async (file: File | undefined) => {
    if (!file) return
    const gen = ++genRef.current
    contentRef.current = null
    // Choosing a file replaces whatever was typed, whether or not it loads.
    if (inputRef.current) inputRef.current.value = ''
    failedRef.current = false
    setLoaded(null)
    setError(null)
    if (file.size === 0 || file.size > MAX_VALUE_BYTES) {
      fail(`The file must be 1 to ${MAX_VALUE_BYTES} bytes (the gateway's limit).`)
      return
    }
    setReading(file.name)
    const current = () => gen === genRef.current && mountedRef.current
    let buf: ArrayBuffer
    try {
      buf = await file.arrayBuffer()
    } catch {
      if (current()) fail('The file could not be read.')
      return
    }
    if (!current()) return
    try {
      // Byte for byte: a BOM, whitespace and newlines are kept.
      contentRef.current = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(buf)
      setLoaded({ name: file.name, bytes: buf.byteLength })
    } catch {
      fail('The file is not valid UTF-8 text.')
      return
    }
    setReading(null)
  }

  return (
    <div className="space-y-1.5">
      <div className="flex gap-2">
        <Input
          ref={inputRef}
          id={id}
          aria-label="Secret value"
          type="password"
          autoComplete="new-password"
          data-1p-ignore
          spellCheck={false}
          defaultValue=""
          disabled={!!loaded}
          aria-invalid={invalid || !!error || undefined}
          onInput={unfail}
          placeholder={loaded ? 'Using the loaded file' : undefined}
        />
        <Button type="button" variant="outline" onClick={() => fileRef.current?.click()}>
          <FileUpIcon />
          Load from file
        </Button>
        <input
          ref={fileRef}
          type="file"
          hidden
          aria-label="Secret file"
          onChange={(e) => {
            const file = e.target.files?.[0]
            e.target.value = ''
            void onFile(file)
          }}
        />
      </div>
      {(loaded || reading) && (
        <div className="flex items-center gap-2 text-sm text-muted-foreground">
          <span>
            {loaded ? `Loaded ${loaded.name} (${loaded.bytes} bytes)` : `Reading ${reading}…`}
          </span>
          <Button type="button" variant="ghost" size="xs" onClick={clearAll}>
            <XIcon />
            Clear
          </Button>
        </div>
      )}
      {error && (
        <p className="text-sm text-destructive">
          <span>{error}</span> <span>No value: type one or load another file.</span>
        </p>
      )}
    </div>
  )
}
