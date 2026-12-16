/**
 * A scriptable `EventSource` for jsdom (which has none). Tests drive each
 * instance with `open`, `message`, `named` and `fail`. Drivers dispatch even
 * after `close()`, which is how tests simulate late callbacks.
 */
type Listener = (ev: Event) => void

export class FakeEventSource {
  static instances: FakeEventSource[] = []

  static reset() {
    FakeEventSource.instances = []
  }

  readonly url: string
  closed = false
  onopen: Listener | null = null
  onmessage: ((ev: MessageEvent) => void) | null = null
  onerror: Listener | null = null
  private listeners = new Map<string, Set<Listener>>()

  constructor(url: string | URL) {
    this.url = String(url)
    FakeEventSource.instances.push(this)
  }

  addEventListener(type: string, fn: Listener) {
    if (!this.listeners.has(type)) this.listeners.set(type, new Set())
    this.listeners.get(type)!.add(fn)
  }

  removeEventListener(type: string, fn: Listener) {
    this.listeners.get(type)?.delete(fn)
  }

  close() {
    this.closed = true
  }

  private dispatch(type: string, ev: Event) {
    this.listeners.get(type)?.forEach((fn) => fn(ev))
  }

  /** The connection opened. */
  open() {
    const ev = new Event('open')
    this.onopen?.(ev)
    this.dispatch('open', ev)
  }

  /** An unnamed event; a string is sent as is, anything else as JSON. */
  message(data: unknown) {
    const ev = new MessageEvent('message', { data: encode(data) })
    this.onmessage?.(ev)
    this.dispatch('message', ev)
  }

  /** A named event (e.g. `end`, or a server-sent `error` with data). */
  named(type: string, data: unknown) {
    const ev = new MessageEvent(type, { data: encode(data) })
    if (type === 'error') this.onerror?.(ev)
    this.dispatch(type, ev)
  }

  /** A transport error: an `error` event without data. */
  fail() {
    const ev = new Event('error')
    this.onerror?.(ev)
    this.dispatch('error', ev)
  }
}

const encode = (data: unknown) => (typeof data === 'string' ? data : JSON.stringify(data))
