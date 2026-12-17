import { useCallback, useEffect, useRef, useState } from 'react'

import { api } from './client'
import { errorMessage } from './errors'

/** How often a sign-in is polled. */
export const POLL_MS = 1000
/** How long a sign-in may wait for the user in the other tab (backend: 120 s). */
export const PENDING_DEADLINE_MS = 130_000
/** How long the WebUI waits once the backend is completing the sign-in. */
export const COMPLETING_DEADLINE_MS = 90_000

export type OAuthFlowUiStatus =
  'idle' | 'starting' | 'pending' | 'completing' | 'succeeded' | 'failed' | 'expired' | 'cancelled'

interface FlowView {
  status: OAuthFlowUiStatus
  error?: string
  fallbackUrl?: string
}

const INVALID_URL = 'the sign-in address is not valid'
const TOO_LONG = 'the sign-in is taking too long; check the result before trying again'
const BUSY: readonly OAuthFlowUiStatus[] = ['starting', 'pending', 'completing']

function isHttpUrl(raw: string): boolean {
  try {
    const u = new URL(raw)
    return u.protocol === 'http:' || u.protocol === 'https:'
  } catch {
    return false
  }
}

/**
 * Drives a browser sign-in that a backend route starts.
 *
 * `start(run)` opens a blank tab synchronously (so popup blockers allow it),
 * calls `run()` (the feature's start request), moves the tab to the returned
 * authorization URL and polls the flow until it ends. React to
 * `status === 'succeeded'` in an effect.
 *
 * Every start, `reset()` and unmount begins a new generation; results of an
 * older one are ignored and never touch the tab, except that a late `run()`
 * result closes the blank tab it opened. Neither `reset()` nor unmount
 * cancels the backend flow: a sign-in finished in the other tab still completes.
 */
export function useOAuthFlow(): {
  start: (run: () => Promise<{ flow_id: string; authorize_url: string }>) => void
  status: OAuthFlowUiStatus
  error?: string
  fallbackUrl?: string
  reset: () => void
} {
  const [view, setViewState] = useState<FlowView>({ status: 'idle' })
  const statusRef = useRef<OAuthFlowUiStatus>('idle')
  const gen = useRef(0)
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)

  const setView = useCallback((v: FlowView) => {
    statusRef.current = v.status
    setViewState(v)
  }, [])

  const stopTimer = () => {
    if (timer.current !== undefined) clearTimeout(timer.current)
    timer.current = undefined
  }

  useEffect(
    () => () => {
      gen.current += 1
      stopTimer()
    },
    [],
  )

  const poll = useCallback(
    (my: number, flowId: string, fallbackUrl: string | undefined) => {
      const pendingSince = Date.now()
      let completingSince: number | undefined

      const schedule = () => {
        timer.current = setTimeout(tick, POLL_MS)
      }
      /** Applies the deadline of the current phase; true when it ended the flow. */
      const overDeadline = (): boolean => {
        const now = Date.now()
        if (completingSince !== undefined) {
          if (now - completingSince < COMPLETING_DEADLINE_MS) return false
          setView({ status: 'failed', error: TOO_LONG })
          return true
        }
        if (now - pendingSince < PENDING_DEADLINE_MS) return false
        setView({ status: 'expired' })
        return true
      }
      const tick = () => {
        if (gen.current !== my) return
        api.oauthFlow(flowId).then(
          (flow) => {
            if (gen.current !== my) return
            switch (flow.status) {
              case 'pending':
                if (!overDeadline()) schedule()
                return
              case 'completing':
                if (completingSince === undefined) {
                  completingSince = Date.now()
                  setView({ status: 'completing' })
                }
                if (!overDeadline()) schedule()
                return
              case 'failed':
                setView({ status: 'failed', error: flow.error })
                return
              default:
                setView({ status: flow.status })
            }
          },
          () => {
            // A network hiccup: try again until the phase's deadline.
            if (gen.current !== my) return
            if (!overDeadline()) schedule()
          },
        )
      }
      setView({ status: 'pending', fallbackUrl })
      schedule()
    },
    [setView],
  )

  const start = useCallback(
    (run: () => Promise<{ flow_id: string; authorize_url: string }>) => {
      if (BUSY.includes(statusRef.current)) return
      gen.current += 1
      const my = gen.current
      stopTimer()
      const tab = window.open('', '_blank')
      if (tab) tab.opener = null
      setView({ status: 'starting' })
      run().then(
        ({ flow_id, authorize_url }) => {
          if (gen.current !== my) {
            tab?.close()
            return
          }
          if (!isHttpUrl(authorize_url)) {
            tab?.close()
            setView({ status: 'failed', error: INVALID_URL })
            return
          }
          if (tab) tab.location.href = authorize_url
          poll(my, flow_id, tab ? undefined : authorize_url)
        },
        (e: unknown) => {
          tab?.close()
          if (gen.current !== my) return
          setView({ status: 'failed', error: errorMessage(e) })
        },
      )
    },
    [poll, setView],
  )

  const reset = useCallback(() => {
    gen.current += 1
    stopTimer()
    setView({ status: 'idle' })
  }, [setView])

  return { start, reset, ...view }
}
