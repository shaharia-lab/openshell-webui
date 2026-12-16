import type { QueryClient } from '@tanstack/react-query'
import { create } from 'zustand'

import {
  CHECK_OUTCOME_WINDOW_MS,
  canCheckOutcome,
  type EditBaseline,
  type UpdateBody,
} from './update-request'
import { classifyUpdateError, updateErrorText, type UpdateOutcome } from '@/api/errors'
import { submitValueSafe } from '@/api/value-safe'
import type { SandboxPhase } from '@/gen/openshell'
import { hasPendingOperation, sandboxPhase } from '@/lib/sandbox'

/**
 * UpdateSandbox attempts that were sent and are not settled for good, in
 * memory only: no persistence, never web storage, query or mutation state.
 * This is the only intentional in-browser copy of an update body (it may hold
 * environment values), and it holds that body only while it is needed: while
 * the request is in flight, while Check outcome can still replay it (at most
 * 23 h after submission), or until a conflict or refusal is handed back to
 * the form. A confirmed success keeps only non-sensitive fields, whether or
 * not an Edit dialog is open. The store owns transmission, so closing the
 * Edit dialog or switching gateway or workspace keeps the result. A page
 * reload drops every entry.
 */
export interface AttemptEntry {
  gw: string
  workspace: string
  /** The sandbox the attempt was built against (non-sensitive identity). */
  target: { id: string; name: string; resourceVersion: string }
  requestId: string
  submittedAt: number
  /** The body and the baseline it was built against; absent once no longer needed. */
  payload?: { body: UpdateBody; original: EditBaseline }
  status: 'in-flight' | 'settled'
  /** `check` while Check outcome re-sends the same request. */
  mode: 'submit' | 'check'
  /** Failure classification of the last answer. */
  outcome?: UpdateOutcome
  /** Fixed text for the last failure; never the gateway's message. */
  errorText?: string
  /** What a successful answer (first call or replay) showed, without values. */
  confirmed?: { id: string; phase: SandboxPhase; pending: boolean }
}

export const attemptKey = (gw: string, workspace: string, sandboxId: string) =>
  `${gw}\0${workspace}\0${sandboxId}`

const useStore = create<{ entries: ReadonlyMap<string, AttemptEntry> }>()(() => ({
  entries: new Map(),
}))

/** Window-expiry timers, one per key with a payload. */
const timers = new Map<string, ReturnType<typeof setTimeout>>()

const clearTimer = (key: string) => {
  clearTimeout(timers.get(key))
  timers.delete(key)
}

/** Drops the payload of `key` once Check outcome is no longer possible. */
function scheduleExpiry(key: string, entry: AttemptEntry) {
  clearTimer(key)
  if (!entry.payload) return
  const delay = Math.max(0, entry.submittedAt + CHECK_OUTCOME_WINDOW_MS - Date.now())
  timers.set(
    key,
    setTimeout(() => {
      timers.delete(key)
      expireAttempt(key)
    }, delay),
  )
}

const put = (key: string, entry: AttemptEntry) => {
  scheduleExpiry(key, entry)
  useStore.setState((s) => ({ entries: new Map(s.entries).set(key, entry) }))
}

export const useAttempt = (key: string): AttemptEntry | undefined =>
  useStore((s) => s.entries.get(key))

export const getAttempt = (key: string): AttemptEntry | undefined =>
  useStore.getState().entries.get(key)

/** In-flight attempts of a gateway as `<workspace>\0<name>` lines (a stable string). */
export const useInFlightAttempts = (gw: string): string =>
  useStore((s) =>
    [...s.entries.values()]
      .filter((e) => e.gw === gw && e.status === 'in-flight')
      .map((e) => `${e.workspace}\0${e.target.name}`)
      .sort()
      .join('\n'),
  )

export function dropAttempt(key: string) {
  clearTimer(key)
  useStore.setState((s) => {
    const entries = new Map(s.entries)
    entries.delete(key)
    return { entries }
  })
}

/** Drops the payload of a settled entry whose Check outcome window has passed. */
export function expireAttempt(key: string, now = Date.now()) {
  const e = getAttempt(key)
  if (!e?.payload || e.status !== 'settled' || canCheckOutcome(e, now)) return
  put(key, { ...e, payload: undefined })
}

export function resetAttempts() {
  for (const key of [...timers.keys()]) clearTimer(key)
  useStore.setState({ entries: new Map() })
}

/** Outcomes after which the body is no longer needed (no replay, no form to restore). */
const DROPS_PAYLOAD: ReadonlySet<UpdateOutcome> = new Set(['replay-unavailable'])

/**
 * Sends the entry's attempt (identical body and request ID every time). The
 * entry is registered as in flight before the request leaves, then settled
 * with the result; a success keeps no body.
 */
export async function transmit(
  qc: QueryClient,
  key: string,
  entry: AttemptEntry & { payload: { body: UpdateBody } },
): Promise<void> {
  const base: AttemptEntry = {
    ...entry,
    status: 'in-flight',
    outcome: undefined,
    errorText: undefined,
    confirmed: undefined,
  }
  put(key, base)
  // Settles only the attempt this call sent: a later attempt for the key wins.
  const settle = (e: AttemptEntry) => {
    if (getAttempt(key)?.requestId === entry.requestId) put(key, e)
  }
  const { body } = entry.payload
  try {
    const response = await submitValueSafe(qc, entry.gw, entry.workspace, 'UpdateSandbox', {
      ...body,
      request_id: entry.requestId,
    })
    const s = response.sandbox
    settle({
      ...base,
      payload: undefined,
      status: 'settled',
      confirmed: {
        id: s?.metadata?.id ?? entry.target.id,
        phase: sandboxPhase(s),
        pending: hasPendingOperation(s),
      },
    })
  } catch (err) {
    const outcome = classifyUpdateError(err)
    settle({
      ...base,
      payload: DROPS_PAYLOAD.has(outcome) ? undefined : base.payload,
      status: 'settled',
      outcome,
      errorText: updateErrorText(err),
    })
    expireAttempt(key)
  }
}
