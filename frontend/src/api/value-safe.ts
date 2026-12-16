import { useQueryClient, type QueryClient } from '@tanstack/react-query'
import { useCallback, useRef, useState } from 'react'

import { api } from './client'
import { safeErrorMessage } from './errors'
import { qk } from './queries'
import type { RpcMethod, RpcRequest, RpcResponse } from './rpc'

/**
 * Calls a write whose request carries a value that must not stay in browser
 * state (a secret value, argv, environment). Unlike `useRpc` / `useMutation`,
 * the body is stored nowhere: no mutation cache, no module state, no logging.
 * Gateway and audit queries are invalidated after success or failure; errors
 * propagate unchanged.
 */
export async function submitValueSafe<M extends RpcMethod>(
  qc: QueryClient,
  gw: string,
  ws: string,
  method: M,
  body: RpcRequest<M>,
): Promise<RpcResponse<M>> {
  try {
    return await api.call(gw, method, body, ws)
  } finally {
    void qc.invalidateQueries({ queryKey: qk.gw(gw) })
    void qc.invalidateQueries({ queryKey: ['audit'] })
  }
}

/**
 * Runs value-safe submissions from a component. `run(op, clear)` calls
 * `op(qc)` once at a time (a second call while one is pending returns false
 * and does nothing), calls `clear()` after every attempt so the caller can
 * empty its inputs, and resolves true on success. `error` is always fixed
 * text (`specific`, else `safeErrorMessage`), never the error's message; the
 * error object itself is not kept.
 */
export function useValueSafeSubmit(specific?: (err: unknown) => string | undefined): {
  run: (op: (qc: QueryClient) => Promise<void>, clear: () => void) => Promise<boolean>
  pending: boolean
  error: string | null
  reset: () => void
} {
  const qc = useQueryClient()
  const inFlight = useRef(false)
  const [pending, setPending] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const run = useCallback(
    async (op: (qc: QueryClient) => Promise<void>, clear: () => void) => {
      if (inFlight.current) return false
      inFlight.current = true
      setPending(true)
      try {
        await op(qc)
        setError(null)
        return true
      } catch (err) {
        setError(specific?.(err) ?? safeErrorMessage(err))
        return false
      } finally {
        clear()
        inFlight.current = false
        setPending(false)
      }
    },
    [qc, specific],
  )
  const reset = useCallback(() => setError(null), [])

  return { run, pending, error, reset }
}
