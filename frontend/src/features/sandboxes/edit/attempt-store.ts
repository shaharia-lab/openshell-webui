import type { QueryClient } from '@tanstack/react-query'
import { create } from 'zustand'

import type { Attempt, EditBaseline } from './update-request'
import { classifyUpdateError, updateErrorText, type UpdateOutcome } from '@/api/errors'
import { submitValueSafe } from '@/api/value-safe'
import type * as pb from '@/gen/openshell'

/**
 * UpdateSandbox attempts that were sent and are not settled for good, in
 * memory only: no persistence, never web storage, query or mutation state.
 * This is the only intentional in-browser copy of an update body (it may hold
 * environment values). The store owns transmission, so closing the Edit
 * dialog or switching gateway or workspace keeps the result. A page reload
 * drops every entry.
 */
export interface AttemptEntry {
  gw: string
  workspace: string
  attempt: Attempt
  /** The baseline the body was built against (same id and resource version). */
  original: EditBaseline
  status: 'in-flight' | 'settled'
  /** `check` while Check outcome re-sends the same request. */
  mode: 'submit' | 'check'
  /** Failure classification of the last answer. */
  outcome?: UpdateOutcome
  /** Fixed text for the last failure; never the gateway's message. */
  errorText?: string
  /** The last answer when it succeeded (first call or replay). */
  response?: pb.SandboxResponse
}

export const attemptKey = (gw: string, workspace: string, sandboxId: string) =>
  `${gw}\0${workspace}\0${sandboxId}`

const useStore = create<{ entries: ReadonlyMap<string, AttemptEntry> }>()(() => ({
  entries: new Map(),
}))

const put = (key: string, entry: AttemptEntry) =>
  useStore.setState((s) => ({ entries: new Map(s.entries).set(key, entry) }))

export const useAttempt = (key: string): AttemptEntry | undefined =>
  useStore((s) => s.entries.get(key))

export const getAttempt = (key: string): AttemptEntry | undefined =>
  useStore.getState().entries.get(key)

/** In-flight attempts of a gateway as `<workspace>\0<name>` lines (a stable string). */
export const useInFlightAttempts = (gw: string): string =>
  useStore((s) =>
    [...s.entries.values()]
      .filter((e) => e.gw === gw && e.status === 'in-flight')
      .map((e) => `${e.workspace}\0${e.original.name}`)
      .sort()
      .join('\n'),
  )

export function dropAttempt(key: string) {
  useStore.setState((s) => {
    const entries = new Map(s.entries)
    entries.delete(key)
    return { entries }
  })
}

export function resetAttempts() {
  useStore.setState({ entries: new Map() })
}

/**
 * Sends the entry's attempt (identical body and request ID every time). The
 * entry is registered as in flight before the request leaves, then settled
 * with the response or the classified error.
 */
export async function transmit(
  qc: QueryClient,
  gw: string,
  key: string,
  entry: AttemptEntry,
): Promise<void> {
  const base: AttemptEntry = {
    ...entry,
    status: 'in-flight',
    outcome: undefined,
    errorText: undefined,
    response: undefined,
  }
  put(key, base)
  const { body, requestId } = entry.attempt
  try {
    const response = await submitValueSafe(qc, gw, entry.workspace, 'UpdateSandbox', {
      ...body,
      request_id: requestId,
    })
    put(key, { ...base, status: 'settled', response })
  } catch (err) {
    put(key, {
      ...base,
      status: 'settled',
      outcome: classifyUpdateError(err),
      errorText: updateErrorText(err),
    })
  }
}
