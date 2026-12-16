import { useQueryClient } from '@tanstack/react-query'
import { useEffect, useRef, useState } from 'react'

import { fetchSandboxFresh } from '../use-sandbox-actions'
import {
  attemptKey,
  dropAttempt,
  expireAttempt,
  getAttempt,
  transmit,
  useAttempt,
} from './attempt-store'
import type { AttemptEntry } from './attempt-store'
import {
  baselineOf,
  canCheckOutcome,
  newAttempt,
  noVisibleChange,
  observeOutcome,
  type EditBaseline,
  type Observation,
  type UpdateBody,
} from './update-request'
import type * as pb from '@/gen/openshell'
import type { SandboxPhase } from '@/gen/openshell'
import { refOf } from '@/lib/sandbox'
import { markUnsupported, markWorkloadUnsupported } from '@/lib/unsupported'

export type OutcomeState =
  /** `error`: fixed text of a refusal by the WebUI itself (nothing reached the gateway). */
  | { kind: 'editing'; error?: string }
  | { kind: 'submitting' }
  | { kind: 'checking' }
  | { kind: 'unsupported'; workload: boolean }
  | { kind: 'confirmed'; id: string; phase: SandboxPhase; pending: boolean }
  | {
      kind: 'unresolved'
      observation: 'pending' | 'desired-observed' | 'not-observed'
      canCheck: boolean
      /** Fixed text of the last failure. */
      errorText?: string
    }
  | {
      kind: 'unconfirmable'
      why: 'replay-unavailable' | 'window-expired'
      observation: Observation
      /** What was sent, when this dialog still knows it (the store keeps no body past replay). */
      submitted?: UpdateBody
      current?: EditBaseline
      /** Fixed text when Start a new edit could not read the sandbox. */
      errorText?: string
    }
  | { kind: 'replaced' }

/** What an attempt sent, and the baseline it was built against. */
export type Submitted = { body: UpdateBody; original: EditBaseline }

interface OutcomeCallbacks {
  /**
   * A version conflict: merge the submitted values with `fresh` (undefined
   * when it could not be read). `submitted` is absent only if the store no
   * longer has it; the form then merges its own values.
   */
  onConflict: (fresh: EditBaseline | undefined, submitted?: Submitted) => void
  /** The WebUI refused the first send: show the submitted values again. */
  onRejected: (submitted?: Submitted) => void
  /** Start over from `fresh`: new baseline and form values. */
  onFresh: (fresh: EditBaseline) => void
}

const READ_FAILED = 'The WebUI could not read the sandbox. Try again.'

const touchesWorkload = (b: UpdateBody) =>
  b.image !== undefined || b.command !== undefined || b.environment !== undefined

/**
 * The update state machine of the Edit dialog. Every send goes through the
 * attempt store; an uncertain result is reconciled against a fresh read and
 * offers only Check outcome (the identical body and request ID) until it is
 * confirmed, the sandbox is replaced, the gateway can no longer replay it, or
 * 23 hours pass. Nothing is ever re-sent with a new ID on its own.
 */
export function useUpdateOutcome(gw: string, sandbox: pb.Sandbox, callbacks: OutcomeCallbacks) {
  const qc = useQueryClient()
  const ref = refOf(sandbox)
  const key = attemptKey(gw, ref.workspace, sandbox.metadata?.id ?? '')
  const entry = useAttempt(key)
  const [local, setLocal] = useState<OutcomeState>(() =>
    entry ? { kind: 'submitting' } : { kind: 'editing' },
  )
  const cb = useRef(callbacks)
  useEffect(() => {
    cb.current = callbacks
  })
  const seq = useRef(0)
  /** False once the dialog unmounted: a Save still checking then sends nothing. */
  const alive = useRef(true)
  useEffect(() => {
    alive.current = true
    return () => {
      alive.current = false
    }
  }, [])
  /** The body this dialog sent last, kept only while it is mounted. */
  const submitted = useRef<{ requestId: string; body: UpdateBody } | null>(null)

  useEffect(() => {
    if (entry?.status !== 'settled') return
    const mine = ++seq.current
    const show = (s: OutcomeState) => {
      if (seq.current === mine) setLocal(s)
    }
    void reconcile(entry, show)
    // `reconcile` reads only stable values and refs.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [entry])

  const readFresh = async (): Promise<EditBaseline | undefined | null> => {
    try {
      const s = await fetchSandboxFresh(qc, gw, ref)
      return s ? baselineOf(s) : null
    } catch {
      return undefined // unreadable: nothing can be observed
    }
  }

  async function reconcile(e: AttemptEntry, show: (s: OutcomeState) => void) {
    if (e.confirmed) {
      dropAttempt(key)
      show({ kind: 'confirmed', ...e.confirmed })
      return
    }
    if (e.outcome === 'conflict') {
      // Upstream recovery from a conflict is a new conditional write.
      dropAttempt(key)
      const fresh = await readFresh()
      cb.current.onConflict(fresh ?? undefined, e.payload)
      show({ kind: 'editing' })
      return
    }
    // Only a first send that the WebUI refused proves nothing was admitted; a
    // refused Check outcome leaves the first send as uncertain as before.
    if (e.outcome === 'rejected-before-gateway' && e.mode === 'submit') {
      dropAttempt(key)
      cb.current.onRejected(e.payload)
      show({ kind: 'editing', error: e.errorText })
      return
    }
    const body =
      e.payload?.body ??
      (submitted.current?.requestId === e.requestId ? submitted.current.body : undefined)
    const fresh = await readFresh()
    if (fresh === null) {
      // Deleted: the update cannot apply to anything any more.
      dropAttempt(key)
      show({ kind: 'replaced' })
      return
    }
    const observation: Observation = !fresh
      ? 'not-observed'
      : body
        ? observeOutcome(body, fresh, e.target)
        : fresh.id !== e.target.id
          ? 'replaced'
          : fresh.pending
            ? 'pending'
            : 'not-observed'
    if (observation === 'replaced') {
      dropAttempt(key)
      show({ kind: 'replaced' })
      return
    }
    // The gateway records the update intent before it calls the driver, so
    // UNIMPLEMENTED means "unsupported" only when nothing changed at all.
    if (e.outcome === 'unsupported' && body && fresh && noVisibleChange(body, e.target, fresh)) {
      dropAttempt(key)
      const workload = touchesWorkload(body)
      if (workload) markWorkloadUnsupported(gw, ref)
      else markUnsupported(gw, 'update')
      cb.current.onFresh(fresh)
      show({ kind: 'unsupported', workload })
      return
    }
    const why =
      e.outcome === 'replay-unavailable'
        ? 'replay-unavailable'
        : !e.payload || !canCheckOutcome(e)
          ? 'window-expired'
          : null
    if (why) {
      expireAttempt(key)
      show({ kind: 'unconfirmable', why, observation, submitted: body, current: fresh })
      return
    }
    show({
      kind: 'unresolved',
      observation: observation as 'pending' | 'desired-observed' | 'not-observed',
      canCheck: true,
      errorText: e.errorText,
    })
  }

  const state: OutcomeState =
    entry?.status === 'in-flight'
      ? entry.mode === 'check'
        ? { kind: 'checking' }
        : { kind: 'submitting' }
      : local

  return {
    state,
    /**
     * Sends a new attempt (new request ID) for `body`, built against
     * `baseline`; nothing when the dialog closed or an attempt exists.
     */
    submit: async (body: UpdateBody, baseline: EditBaseline): Promise<void> => {
      // A closed dialog, or an attempt already recorded for this sandbox
      // (from another form instance), means this Save must not send.
      if (!alive.current || getAttempt(key)) return
      setLocal({ kind: 'submitting' })
      const { requestId, submittedAt } = newAttempt(body)
      submitted.current = { requestId, body }
      await transmit(qc, key, {
        gw,
        workspace: ref.workspace,
        target: { id: baseline.id, name: baseline.name, resourceVersion: baseline.resourceVersion },
        requestId,
        submittedAt,
        payload: { body, original: baseline },
        status: 'in-flight',
        mode: 'submit',
      })
    },
    /** Re-sends the identical body and request ID, while the gateway can still replay it. */
    checkOutcome: async (): Promise<void> => {
      const e = getAttempt(key)
      if (!e || e.status !== 'settled') return
      if (!e.payload || !canCheckOutcome(e)) {
        seq.current++
        void reconcile(e, setLocal)
        return
      }
      setLocal({ kind: 'checking' })
      await transmit(qc, key, { ...e, payload: e.payload, mode: 'check' })
    },
    /** After the result became unconfirmable: drop the attempt and edit from a fresh read. */
    startNewEdit: async (): Promise<void> => {
      const fresh = await readFresh()
      if (fresh === undefined) {
        // Unreadable: keep the attempt and let the user try again.
        seq.current++
        setLocal((s) => (s.kind === 'unconfirmable' ? { ...s, errorText: READ_FAILED } : s))
        return
      }
      dropAttempt(key)
      if (fresh) cb.current.onFresh(fresh)
      seq.current++
      setLocal(fresh === null ? { kind: 'replaced' } : { kind: 'editing' })
    },
  }
}
