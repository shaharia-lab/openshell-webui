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
  onReadingChange,
}: {
  id: string
  handleRef: RefObject<SecretValueHandle | null>
  invalid?: boolean
  /** True while a file is being read; the dialog disables submit until it turns false. */
  onReadingChange?: (reading: boolean) => void
}) {
  const inputRef = useRef<HTMLInputElement>(null)
  const fileRef = useRef<HTMLInputElement>(null)
  const contentRef = useRef<string | null>(null)
  // Every new file, Clear, take(), clear() and unmount bump this, so a read
  // that finishes later is dropped.
  const genRef = useRef(0)
  const mountedRef = useRef(false)
  const readingRef = useRef(false)
  const onReadingRef = useRef(onReadingChange)
  const [loaded, setLoaded] = useState<{ name: string; bytes: number } | null>(null)
  const [reading, setReadingState] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    onReadingRef.current = onReadingChange
  }, [onReadingChange])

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

  const setReading = (name: string | null) => {
    if (!mountedRef.current) return
    setReadingState(name)
    if (readingRef.current !== (name !== null)) {
      readingRef.current = name !== null
      onReadingRef.current?.(name !== null)
    }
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

  useImperativeHandle(handleRef, () => ({
    take: () => {
      const value = contentRef.current ?? inputRef.current?.value ?? ''
      clearAll()
      return value
    },
    clear: clearAll,
  }))

  const onFile = async (file: File | undefined) => {
    if (!file) return
    const gen = ++genRef.current
    contentRef.current = null
    setLoaded(null)
    setError(null)
    if (file.size === 0 || file.size > MAX_VALUE_BYTES) {
      setReading(null)
      setError(`The file must be 1 to ${MAX_VALUE_BYTES} bytes (the gateway's limit).`)
      return
    }
    setReading(file.name)
    const current = () => gen === genRef.current && mountedRef.current
    let buf: ArrayBuffer
    try {
      buf = await file.arrayBuffer()
    } catch {
      if (current()) {
        setReading(null)
        setError('The file could not be read.')
      }
      return
    }
    if (!current()) return
    try {
      // Byte for byte: a BOM, whitespace and newlines are kept.
      contentRef.current = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(buf)
      setLoaded({ name: file.name, bytes: buf.byteLength })
    } catch {
      setError('The file is not valid UTF-8 text.')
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
          aria-invalid={invalid || undefined}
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
      {error && <p className="text-sm text-destructive">{error}</p>}
    </div>
  )
}
