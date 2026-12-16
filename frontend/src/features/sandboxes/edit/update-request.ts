// Pure logic of the Edit dialog: the baseline read from the gateway, form
// values, the minimal UpdateSandbox body, three-way merging after a conflict,
// and observing (never confirming) an uncertain outcome. Maps are compared
// and built as `Map`s, never by assigning user keys into plain objects, so
// `__proto__` and `constructor` keys round-trip.

import { z } from 'zod'

import type * as pb from '@/gen/openshell'
import type { SandboxPhase } from '@/gen/openshell'
import { isValidImageRef } from '@/lib/image-ref'
import { hasPendingOperation, sandboxPhase } from '@/lib/sandbox'
import { ENV_KEY_RE, type KeyValue, LABEL_KEY_RE } from '@/lib/validation'

const SYSTEM_KEYS = new Set([
  'openshell.nvidia.com/retention',
  'openshell.ai/managed-by',
  'openshell.ai/sandbox-id',
  'openshell.ai/sandbox-name',
  'openshell.ai/sandbox-namespace',
  'openshell.ai/sandbox-workspace',
  'openshell.ai/gateway-id',
  'openshell.ai/caller-driver-config-used',
  'openshell.ai/resource-admission-identities',
])

/** Gateway-owned label/annotation keys (upstream `is_system_metadata_key`), after trimming. */
export function isSystemMetadataKey(key: string): boolean {
  const k = key.trim()
  return k.startsWith('internal.openshell.ai/') || SYSTEM_KEYS.has(k)
}

export type StrMap = ReadonlyMap<string, string>

export const toMap = (obj?: Record<string, string>): StrMap => new Map(Object.entries(obj ?? {}))

/** Rows to a map: keys trimmed, blank-key rows dropped, the last duplicate wins. */
export const rowsToSafeMap = (rows: KeyValue[]): StrMap =>
  new Map(rows.filter((r) => r.key.trim()).map((r) => [r.key.trim(), r.value] as const))

export const toRecord = (m: StrMap): Record<string, string> => Object.fromEntries(m)

const toRows = (m: StrMap): KeyValue[] => [...m].map(([key, value]) => ({ key, value }))

const mapsEqual = (a: StrMap, b: StrMap) =>
  a.size === b.size && [...a].every(([k, v]) => b.has(k) && b.get(k) === v)

const arraysEqual = (a: readonly string[], b: readonly string[]) =>
  a.length === b.length && a.every((v, i) => v === b[i])

const split = (m: StrMap, system: boolean): StrMap =>
  new Map([...m].filter(([k]) => isSystemMetadataKey(k) === system))

export interface EditBaseline {
  id: string
  workspace: string
  name: string
  /** As received; never converted to a number. `''` when absent. */
  resourceVersion: string
  phase: SandboxPhase
  pending: boolean
  image: string
  command: string[]
  environment: StrMap
  labels: StrMap
  annotations: StrMap
  systemLabels: StrMap
  systemAnnotations: StrMap
}

export function baselineOf(s: pb.Sandbox): EditBaseline {
  const labels = toMap(s.metadata?.labels)
  const annotations = toMap(s.metadata?.annotations)
  return {
    id: s.metadata?.id ?? '',
    workspace: s.metadata?.workspace || 'default',
    name: s.metadata?.name ?? '',
    resourceVersion: s.metadata?.resource_version ?? '',
    phase: sandboxPhase(s),
    pending: hasPendingOperation(s),
    image: s.spec?.template?.image ?? '',
    command: [...(s.spec?.command ?? [])],
    environment: toMap(s.spec?.environment),
    labels: split(labels, false),
    annotations: split(annotations, false),
    systemLabels: split(labels, true),
    systemAnnotations: split(annotations, true),
  }
}

/** Why Save is not possible against `latest`, or null. */
export function saveBlocker(original: EditBaseline, latest: EditBaseline): string | null {
  if (latest.id !== original.id)
    return 'This sandbox was deleted and recreated. Close this dialog and open Edit again.'
  if (latest.resourceVersion === '' || latest.resourceVersion === '0')
    return 'The sandbox has no resource version; reload and try again.'
  if (latest.phase !== 'SANDBOX_PHASE_STOPPED') return 'The sandbox must be stopped to edit it.'
  if (latest.pending) return 'An earlier operation on this sandbox is still pending.'
  return null
}

export interface EditValues {
  image: string
  argv: { value: string }[]
  environment: KeyValue[]
  labels: KeyValue[]
  annotations: KeyValue[]
}

export const valuesOf = (b: EditBaseline): EditValues => ({
  image: b.image,
  argv: b.command.map((value) => ({ value })),
  environment: toRows(b.environment),
  labels: toRows(b.labels),
  annotations: toRows(b.annotations),
})

const rowsSchema = (keyRe: RegExp, rule: string, system: boolean) =>
  z.array(z.object({ key: z.string(), value: z.string() })).superRefine((rows, ctx) => {
    const seen = new Set<string>()
    rows.forEach((r, i) => {
      const k = r.key.trim()
      let msg = ''
      if (!k && r.value) msg = 'Enter a key for this value.'
      else if (k && system && isSystemMetadataKey(k)) msg = `${k} is managed by the gateway`
      else if (k && !keyRe.test(k)) msg = `${k} ${rule}.`
      else if (k && seen.has(k)) msg = `${k} is used twice.`
      if (k) seen.add(k)
      if (msg) ctx.addIssue({ code: 'custom', message: msg, path: [i, 'key'] })
    })
  })

const LABEL_RULE = "is not a valid key (letters, digits, '-', '_', '.', optional prefix/)"

export function editSchema(b: EditBaseline) {
  return z.object({
    image: z
      .string()
      .refine((v) => v.trim() !== '', 'Enter an image.')
      .refine(
        (v) => v.trim() === b.image || isValidImageRef(v.trim()),
        'Not a valid image reference, e.g. ghcr.io/org/image:tag',
      ),
    // Free text, sent verbatim: no shell parsing.
    argv: z.array(z.object({ value: z.string() })),
    environment: rowsSchema(
      ENV_KEY_RE,
      "must start with a letter or '_' and use only letters, digits and '_'",
      false,
    ),
    labels: rowsSchema(LABEL_KEY_RE, LABEL_RULE, true),
    annotations: rowsSchema(LABEL_KEY_RE, LABEL_RULE, true),
  })
}

export type EditField = 'image' | 'command' | 'environment' | 'labels' | 'annotations'
export type UpdateBody = Omit<pb.UpdateSandboxRequest, 'workspace_scope' | 'request_id'>

const MAP_FIELDS = ['environment', 'labels', 'annotations'] as const
type MapField = (typeof MAP_FIELDS)[number]

/** The update for `v` against `latest`, or null when nothing differs. */
export function buildUpdateRequest(
  latest: EditBaseline,
  v: EditValues,
): { body: UpdateBody; changed: EditField[] } | null {
  const body: UpdateBody = { name: latest.name, expected_resource_version: latest.resourceVersion }
  const changed: EditField[] = []
  const image = v.image.trim()
  if (image !== latest.image) {
    body.image = image
    changed.push('image')
  }
  const argv = v.argv.map((a) => a.value)
  if (!arraysEqual(argv, latest.command)) {
    body.command = { argv }
    changed.push('command')
  }
  for (const f of MAP_FIELDS) {
    const m = rowsToSafeMap(v[f])
    if (!mapsEqual(m, latest[f])) {
      body[f] = { values: toRecord(m) }
      changed.push(f)
    }
  }
  return changed.length ? { body, changed } : null
}

/** The form values that produced `body` against `base` (the inverse of buildUpdateRequest). */
export function valuesWithBody(base: EditBaseline, body: UpdateBody): EditValues {
  const v = valuesOf(base)
  return {
    image: body.image ?? v.image,
    argv: body.command ? (body.command.argv ?? []).map((value) => ({ value })) : v.argv,
    environment: body.environment ? toRows(toMap(body.environment.values)) : v.environment,
    labels: body.labels ? toRows(toMap(body.labels.values)) : v.labels,
    annotations: body.annotations ? toRows(toMap(body.annotations.values)) : v.annotations,
  }
}

/** What sending `field` does, for the "Will replace" summary. */
export function replacementNote(field: EditField, body: UpdateBody): string {
  if (field === 'command' && (body.command?.argv ?? []).length === 0)
    return "Restores the image's default command."
  if (field === 'environment' && Object.keys(body.environment?.values ?? {}).length === 0)
    return 'Clears all overrides. Template defaults still apply.'
  if (field === 'labels') return 'Replaces all your labels; gateway-owned keys are kept.'
  if (field === 'annotations') return 'Replaces all your annotations; gateway-owned keys are kept.'
  return 'Replaces the current value.'
}

export interface FieldConflict {
  field: EditField
  key?: string
  mine: string | string[] | undefined
  theirs: string | string[] | undefined
}

/**
 * Three-way merge of the user's values with a newer gateway state: per scalar
 * field (image, whole argv) and per map key (absent = deleted). Changes on
 * one side only are taken; different changes to the same field or key are
 * conflicts, provisionally holding the user's value.
 */
export function mergeOnConflict(
  original: EditBaseline,
  mine: EditValues,
  latest: EditBaseline,
): { values: EditValues; conflicts: FieldConflict[] } {
  const conflicts: FieldConflict[] = []
  const pick = <T>(o: T, m: T, l: T, eq: (a: T, b: T) => boolean, onConflict: () => void): T => {
    if (eq(m, o)) return l
    if (eq(l, o) || eq(m, l)) return m
    onConflict()
    return m
  }

  const myImage = mine.image.trim()
  const image = pick(
    original.image,
    myImage,
    latest.image,
    (a, b) => a === b,
    () => conflicts.push({ field: 'image', mine: myImage, theirs: latest.image }),
  )
  const myArgv = mine.argv.map((a) => a.value)
  const argv = pick(original.command, myArgv, latest.command, arraysEqual, () =>
    conflicts.push({ field: 'command', mine: myArgv, theirs: latest.command }),
  )

  const maps = {} as Record<MapField, KeyValue[]>
  for (const f of MAP_FIELDS) {
    const o = original[f]
    const m = rowsToSafeMap(mine[f])
    const l = latest[f]
    const merged = new Map<string, string>()
    for (const k of new Set([...l.keys(), ...m.keys(), ...o.keys()])) {
      const v = pick(
        o.get(k),
        m.get(k),
        l.get(k),
        (a, b) => a === b,
        () => conflicts.push({ field: f, key: k, mine: m.get(k), theirs: l.get(k) }),
      )
      if (v !== undefined) merged.set(k, v)
    }
    maps[f] = toRows(merged)
  }
  return { values: { image, argv: argv.map((value) => ({ value })), ...maps }, conflicts }
}

/** Applies the user's choice for one conflict. */
export function resolveConflict(
  values: EditValues,
  c: FieldConflict,
  choice: 'mine' | 'theirs',
): EditValues {
  const v = choice === 'mine' ? c.mine : c.theirs
  if (c.field === 'image') return { ...values, image: typeof v === 'string' ? v : '' }
  if (c.field === 'command')
    return { ...values, argv: (Array.isArray(v) ? v : []).map((value) => ({ value })) }
  const key = c.key ?? ''
  const rows = values[c.field]
  const at = rows.findIndex((r) => r.key.trim() === key)
  let next: KeyValue[]
  if (typeof v !== 'string') next = rows.filter((r) => r.key.trim() !== key)
  else if (at >= 0) next = rows.map((r, i) => (i === at ? { key, value: v } : r))
  else next = [...rows, { key, value: v }]
  return { ...values, [c.field]: next }
}

/** Whether every field in `body` has its submitted value in `fresh`. */
function observed(body: UpdateBody, fresh: EditBaseline): boolean[] {
  const out: boolean[] = []
  if (body.image !== undefined) out.push(fresh.image === body.image)
  if (body.command !== undefined) out.push(arraysEqual(fresh.command, body.command.argv ?? []))
  for (const f of MAP_FIELDS) {
    const u = body[f]
    if (u !== undefined) out.push(mapsEqual(fresh[f], toMap(u.values)))
  }
  return out
}

export type Observation = 'replaced' | 'pending' | 'desired-observed' | 'not-observed'

/**
 * What a fresh read shows about an unconfirmed update. Never a confirmation:
 * another client may have set the same values. Only a successful RPC (first
 * call or replay) confirms.
 */
export function observeOutcome(
  body: UpdateBody,
  fresh: EditBaseline,
  original: Pick<EditBaseline, 'id'>,
): Observation {
  if (fresh.id !== original.id) return 'replaced'
  if (fresh.pending) return 'pending'
  return observed(body, fresh).every(Boolean) ? 'desired-observed' : 'not-observed'
}

/**
 * Nothing in `fresh` suggests the update had any effect: same sandbox and
 * version, nothing pending, no submitted value visible. Only then may an
 * `UNIMPLEMENTED` answer be taken at face value.
 */
export const noVisibleChange = (
  body: UpdateBody,
  original: Pick<EditBaseline, 'id' | 'resourceVersion'>,
  fresh: EditBaseline,
): boolean =>
  fresh.id === original.id &&
  !fresh.pending &&
  fresh.resourceVersion === original.resourceVersion &&
  !observed(body, fresh).some(Boolean)

/** A new update attempt: the body and a fresh request ID, stamped with its submission time. */
export interface Attempt {
  body: UpdateBody
  requestId: string
  submittedAt: number
}

export const newAttempt = (
  body: UpdateBody,
  now = Date.now(),
  newId: () => string = () => crypto.randomUUID(),
): Attempt => ({ body, requestId: newId(), submittedAt: now })

/**
 * Check outcome stays available for 23 h after submission: upstream replays
 * a result for 24 h (by default) from completion, which is never before
 * submission; one hour of margin.
 */
export const CHECK_OUTCOME_WINDOW_MS = 23 * 60 * 60 * 1000

export const canCheckOutcome = (a: { submittedAt: number }, now = Date.now()): boolean =>
  now - a.submittedAt < CHECK_OUTCOME_WINDOW_MS
