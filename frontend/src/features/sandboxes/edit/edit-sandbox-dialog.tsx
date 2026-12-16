import { zodResolver } from '@hookform/resolvers/zod'
import { useQueryClient } from '@tanstack/react-query'
import { useMemo, useRef, useState, type ReactNode } from 'react'
import { useForm, useWatch, type Control } from 'react-hook-form'
import { fetchSandboxFresh, useSandboxActions } from '../use-sandbox-actions'
import { ArgvEditor } from './argv-editor'
import { OutcomeView } from './outcome-view'
import { useUpdateOutcome, type Submitted } from './use-update-outcome'
import {
  baselineOf,
  buildUpdateRequest,
  editSchema,
  mergeOnConflict,
  replacementNote,
  resolveConflict,
  saveBlocker,
  valuesOf,
  valuesWithBody,
  type EditBaseline,
  type EditField,
  type EditValues,
  type FieldConflict,
  type StrMap,
} from './update-request'
import { safeErrorMessage } from '@/api/errors'
import { DialogForm, FormDialog } from '@/components/common/form-dialog'
import { FormField } from '@/components/common/form-field'
import { KeyValueEditor } from '@/components/common/key-value-editor'
import { Alert, AlertDescription } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import type { Sandbox } from '@/gen/openshell'
import { refOf } from '@/lib/sandbox'
import { useWorkloadUnsupported } from '@/lib/unsupported'

interface EditSandboxDialogProps {
  gw: string
  sandbox: Sandbox
  open: boolean
  onOpenChange: (open: boolean) => void
}

/** Edits a stopped sandbox's image, command, environment, labels and annotations. */
export function EditSandboxDialog({ gw, sandbox, open, onOpenChange }: EditSandboxDialogProps) {
  const name = sandbox.metadata?.name ?? ''
  return (
    <FormDialog
      open={open}
      onOpenChange={onOpenChange}
      size="lg"
      title={`Edit ${name}`}
      description="Only the fields you change are sent; each replaces the whole current value."
    >
      <EditForm gw={gw} sandbox={sandbox} onDone={() => onOpenChange(false)} />
    </FormDialog>
  )
}

const FIELD_LABEL: Record<EditField, string> = {
  image: 'Image',
  command: 'Command',
  environment: 'Environment',
  labels: 'Labels',
  annotations: 'Annotations',
}

const MERGED_NOTICE =
  'This sandbox changed since you opened it. Changes that do not overlap with yours were taken in; resolve the rest and save again.'

function EditForm({ gw, sandbox, onDone }: { gw: string; sandbox: Sandbox; onDone: () => void }) {
  const qc = useQueryClient()
  const ref = refOf(sandbox)
  const actions = useSandboxActions(gw)
  const [original, setOriginal] = useState<EditBaseline>(() => baselineOf(sandbox))
  const [latest, setLatest] = useState<EditBaseline>(original)
  const [conflicts, setConflicts] = useState<FieldConflict[]>([])
  const [notice, setNotice] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [pending, setPending] = useState(false)
  /** Double-submit guard; a ref so two clicks before a render cannot both pass. */
  const saving = useRef(false)
  const workloadUnsupported = useWorkloadUnsupported(gw, ref)

  const schema = useMemo(() => editSchema(latest), [latest])
  const form = useForm<EditValues>({
    resolver: zodResolver(schema),
    defaultValues: valuesOf(original),
    mode: 'onChange',
  })
  const watched = useWatch({ control: form.control }) as EditValues
  const request = buildUpdateRequest(latest, watched)
  const blocker = saveBlocker(original, latest)

  /**
   * Takes in a newer gateway state: three-way merge of `mine` (built on
   * `base`) with `fresh`, unless the sandbox was replaced or cannot be edited.
   */
  const mergeWith = (fresh: EditBaseline, mine: EditValues, base: EditBaseline = original) => {
    setLatest(fresh)
    if (saveBlocker(base, fresh)) {
      setOriginal(base)
      form.reset(mine)
      return
    }
    const merged = mergeOnConflict(base, mine, fresh)
    form.reset(merged.values)
    setConflicts(merged.conflicts)
    setOriginal(fresh)
    setNotice(MERGED_NOTICE)
  }

  /** Shows the values an attempt sent, on the baseline it was built against. */
  const restore = (s: Submitted) => {
    const mine = valuesWithBody(s.original, s.body)
    setOriginal(s.original)
    setLatest(s.original)
    setConflicts([])
    form.reset(mine)
    return mine
  }

  const outcome = useUpdateOutcome(gw, sandbox, {
    // After a close and reopen this form holds the reopened baseline, so the
    // user's change comes from the attempt itself, never from the form.
    onConflict: (fresh, submitted) => {
      const base = submitted?.original ?? original
      const mine = submitted ? valuesWithBody(submitted.original, submitted.body) : form.getValues()
      if (fresh) mergeWith(fresh, mine, base)
      else {
        if (submitted) restore(submitted)
        setError('The WebUI could not reload the sandbox. Close this dialog and try again.')
      }
    },
    onRejected: (submitted) => {
      if (submitted) restore(submitted)
    },
    onFresh: (fresh) => {
      setOriginal(fresh)
      setLatest(fresh)
      setConflicts([])
      setNotice(null)
      setError(null)
      form.reset(valuesOf(fresh))
    },
  })
  const { state } = outcome

  const reload = async (): Promise<EditBaseline | undefined> => {
    try {
      const fresh = await fetchSandboxFresh(qc, gw, ref)
      if (!fresh) setError(`${ref.name} no longer exists.`)
      return fresh && baselineOf(fresh)
    } catch (err) {
      setError(safeErrorMessage(err))
      return undefined
    }
  }

  const save = async (mine: EditValues) => {
    if (saving.current) return
    saving.current = true
    setPending(true)
    setError(null)
    setNotice(null)
    try {
      // Fresh identity check before every new attempt: same id, still editable, same version.
      const fresh = await reload()
      if (!fresh) return
      if (saveBlocker(original, fresh)) {
        setLatest(fresh)
        return
      }
      if (fresh.resourceVersion !== latest.resourceVersion) {
        mergeWith(fresh, mine)
        return
      }
      const req = buildUpdateRequest(fresh, mine)
      if (req) await outcome.submit(req.body, fresh)
    } finally {
      saving.current = false
      setPending(false)
    }
  }
  const onSubmit = (e: React.FormEvent) => void form.handleSubmit(save)(e)

  const resolve = (c: FieldConflict, choice: 'mine' | 'theirs') => {
    const next = resolveConflict(form.getValues(), c, choice)
    form.reset(next, { keepDefaultValues: true })
    setConflicts((cs) => cs.filter((x) => x !== c))
  }

  const showForm = state.kind === 'editing' || (state.kind === 'unsupported' && state.workload)
  const shownError = error ?? (state.kind === 'editing' ? state.error : undefined)

  return (
    <>
      {!showForm && (
        <OutcomeView
          state={state}
          onCheckOutcome={() => void outcome.checkOutcome()}
          onStartNewEdit={() => void outcome.startNewEdit()}
          onStartNow={(id) => {
            void actions.startChecked({ ...ref, id })
            onDone()
          }}
        />
      )}
      <div hidden={!showForm} className="contents">
        <DialogForm
          onSubmit={onSubmit}
          submitLabel="Save changes"
          pending={pending}
          error={shownError ?? undefined}
          submitDisabled={!request || !form.formState.isValid || conflicts.length > 0 || !!blocker}
        >
          {blocker && (
            <Alert variant="destructive">
              <AlertDescription>{blocker}</AlertDescription>
            </Alert>
          )}
          {notice && !blocker && (
            <Alert>
              <AlertDescription>{notice}</AlertDescription>
            </Alert>
          )}
          {conflicts.length > 0 && <ConflictList conflicts={conflicts} onResolve={resolve} />}
          {workloadUnsupported && (
            <Alert>
              <AlertDescription>
                This sandbox&apos;s compute driver cannot change the image, command or environment.
                Labels and annotations can still be edited.
              </AlertDescription>
            </Alert>
          )}

          <FormField
            control={form.control}
            name="image"
            label="Image"
            render={({ field, id, invalid }) => (
              <Input
                {...field}
                id={id}
                aria-invalid={invalid || undefined}
                disabled={workloadUnsupported}
                className="font-mono text-xs"
                autoComplete="off"
                spellCheck={false}
              />
            )}
          />
          <Section title="Command">
            <ArgvEditor control={form.control} name="argv" disabled={workloadUnsupported} />
          </Section>
          <Section title="Environment">
            <fieldset disabled={workloadUnsupported} className="contents">
              <KeyValueEditor control={form.control} name="environment" />
            </fieldset>
          </Section>
          <Section title="Labels">
            <KeyValueEditor
              control={form.control}
              name="labels"
              addLabel="Add label"
              keyPlaceholder="key"
            />
            <SystemKeys keys={latest.systemLabels} />
          </Section>
          <Section title="Annotations">
            <KeyValueEditor
              control={form.control}
              name="annotations"
              addLabel="Add annotation"
              keyPlaceholder="key"
            />
            <SystemKeys keys={latest.systemAnnotations} />
          </Section>
          <WillReplace control={form.control} latest={latest} />
        </DialogForm>
      </div>
    </>
  )
}

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section aria-label={title} className="space-y-2">
      <h3 className="text-sm font-medium">{title}</h3>
      {children}
    </section>
  )
}

/** Gateway-owned keys: shown, never editable, never sent. */
function SystemKeys({ keys }: { keys: StrMap }) {
  if (!keys.size) return null
  return (
    <div className="space-y-1 rounded-md border border-dashed p-2 text-xs">
      <p className="text-muted-foreground">Managed by the gateway; kept on save.</p>
      <dl className="grid grid-cols-[auto_1fr] gap-x-2 font-mono">
        {[...keys].map(([k, v]) => (
          <div key={k} className="contents">
            <dt>{k}</dt>
            <dd className="break-all text-muted-foreground">{v}</dd>
          </div>
        ))}
      </dl>
    </div>
  )
}

function WillReplace({ control, latest }: { control: Control<EditValues>; latest: EditBaseline }) {
  const values = useWatch({ control }) as EditValues
  const request = buildUpdateRequest(latest, values)
  if (!request) return null
  return (
    <div className="space-y-1 text-sm">
      <h3 className="font-medium">Will replace</h3>
      <ul className="list-disc space-y-0.5 pl-5 text-muted-foreground">
        {request.changed.map((f) => (
          <li key={f}>
            {FIELD_LABEL[f]}: {replacementNote(f, request.body)}
          </li>
        ))}
      </ul>
    </div>
  )
}

const shown = (v: string | string[] | undefined) =>
  v === undefined ? '(removed)' : Array.isArray(v) ? v.join(' ') || '(empty)' : v || '(empty)'

function ConflictList({
  conflicts,
  onResolve,
}: {
  conflicts: FieldConflict[]
  onResolve: (c: FieldConflict, choice: 'mine' | 'theirs') => void
}) {
  return (
    <ul className="space-y-2" aria-label="Conflicting changes">
      {conflicts.map((c) => (
        <li key={`${c.field}\0${c.key ?? ''}`} className="space-y-2 rounded-md border p-3 text-sm">
          <p className="font-medium">
            {FIELD_LABEL[c.field]}
            {c.key !== undefined && <span className="font-mono"> {c.key}</span>}
          </p>
          <p className="break-all">
            Changed by someone else: {shown(c.theirs)}. Yours: {shown(c.mine)}.
          </p>
          <div className="flex gap-2">
            <Button type="button" size="xs" variant="outline" onClick={() => onResolve(c, 'mine')}>
              Keep mine
            </Button>
            <Button
              type="button"
              size="xs"
              variant="outline"
              onClick={() => onResolve(c, 'theirs')}
            >
              Use theirs
            </Button>
          </div>
        </li>
      ))}
    </ul>
  )
}
