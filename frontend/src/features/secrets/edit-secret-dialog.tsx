import { zodResolver } from '@hookform/resolvers/zod'
import { useForm, useWatch } from 'react-hook-form'
import { z } from 'zod'

import { secretErrorMessage } from './errors'
import { allowedEndpoints, descriptionSchema } from './summary'
import { useFetchedVersion, type FetchedSecret } from './use-fetched-version'
import { useRpc } from '@/api/mutations'
import type { RpcRequest } from '@/api/rpc'
import { DialogForm, FormDialog } from '@/components/common/form-dialog'
import { FormField } from '@/components/common/form-field'
import { KeyValueEditor } from '@/components/common/key-value-editor'
import { LoadingRows } from '@/components/common/query-view'
import { Badge } from '@/components/ui/badge'
import { Field, FieldDescription, FieldLabel, FieldLegend, FieldSet } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { labelRowsSchema, mapToRows, rowsToMap } from '@/lib/validation'

const schema = z.object({ description: descriptionSchema, labels: labelRowsSchema })
type Values = z.infer<typeof schema>

const CLI_ONLY = 'Set at creation; change with the OpenShell CLI (operator only).'

/** Order-independent form of a label map, for change detection. */
const mapKey = (m: Record<string, string>) =>
  JSON.stringify(Object.entries(m).sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)))

interface EditSecretDialogProps {
  gw: string
  ws: string
  /** The secret to edit; null means closed. */
  name: string | null
  onOpenChange: (open: boolean) => void
}

export function EditSecretDialog({ gw, ws, name, onOpenChange }: EditSecretDialogProps) {
  return (
    <FormDialog
      open={name !== null}
      onOpenChange={onOpenChange}
      title={`Edit ${name ?? ''}`}
      description="Description and labels. The value is replaced separately."
    >
      {name !== null && (
        <EditLoader gw={gw} ws={ws} name={name} onDone={() => onOpenChange(false)} />
      )}
    </FormDialog>
  )
}

function EditLoader(props: { gw: string; ws: string; name: string; onDone: () => void }) {
  const fetched = useFetchedVersion(props.gw, props.ws, props.name)
  if (fetched.base) return <EditForm {...props} base={fetched.base} />
  return (
    <DialogForm
      onSubmit={(e) => e.preventDefault()}
      submitLabel="Save"
      submitDisabled
      error={fetched.error ? secretErrorMessage(fetched.error) : null}
    >
      {!fetched.error && <LoadingRows rows={3} />}
    </DialogForm>
  )
}

function EditForm({
  gw,
  ws,
  name,
  base,
  onDone,
}: {
  gw: string
  ws: string
  name: string
  base: FetchedSecret
  onDone: () => void
}) {
  const initialDescription = base.secret.description ?? ''
  const initialLabels = base.secret.metadata?.labels ?? {}
  const update = useRpc(gw, 'UpdateSecret', {
    toastErrors: false,
    success: `Secret ${name} updated.`,
  })
  const { control, handleSubmit } = useForm<Values>({
    resolver: zodResolver(schema),
    defaultValues: { description: initialDescription, labels: mapToRows(initialLabels) },
  })
  const [description, labels] = useWatch({ control, name: ['description', 'labels'] })
  const descriptionChanged = description !== initialDescription
  const labelsChanged = mapKey(rowsToMap(labels ?? [])) !== mapKey(initialLabels)

  const submit = handleSubmit(async (v) => {
    // Absent fields stay unchanged; present ones (even "" or {}) replace.
    const body: RpcRequest<'UpdateSecret'> = { name, expected_resource_version: base.version }
    if (v.description !== initialDescription) body.description = v.description
    const map = rowsToMap(v.labels)
    if (mapKey(map) !== mapKey(initialLabels)) body.labels = { labels: map }
    try {
      await update.mutateAsync({ ws, body })
      onDone()
    } catch {
      // Shown below as fixed text.
    }
  })

  const endpoints = allowedEndpoints(base.secret)
  return (
    <DialogForm
      onSubmit={submit}
      submitLabel="Save"
      pending={update.isPending}
      error={update.error ? secretErrorMessage(update.error) : null}
      submitDisabled={!descriptionChanged && !labelsChanged}
    >
      <Field>
        <FieldLabel>Name</FieldLabel>
        <p className="font-mono text-sm">{name}</p>
      </Field>
      <FormField
        control={control}
        name="description"
        label="Description"
        render={({ field, id, invalid }) => (
          <Input {...field} id={id} aria-invalid={invalid || undefined} autoComplete="off" />
        )}
      />
      <FieldSet>
        <FieldLegend variant="label">Labels</FieldLegend>
        <KeyValueEditor
          control={control}
          name="labels"
          addLabel="Add label"
          keyPlaceholder="team"
        />
      </FieldSet>
      <Field>
        <FieldLabel>Allowed refresh endpoints</FieldLabel>
        {endpoints.length ? (
          <ul className="space-y-1 font-mono text-xs">
            {endpoints.map((e) => (
              <li key={e}>{e}</li>
            ))}
          </ul>
        ) : (
          <Badge variant="secondary" className="w-fit">
            Reveal-only
          </Badge>
        )}
        <FieldDescription>{CLI_ONLY}</FieldDescription>
      </Field>
    </DialogForm>
  )
}
