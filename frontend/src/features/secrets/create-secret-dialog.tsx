import { zodResolver } from '@hookform/resolvers/zod'
import { PlusIcon, XIcon } from 'lucide-react'
import { useRef, useState } from 'react'
import { Controller, useFieldArray, useForm, useWatch } from 'react-hook-form'
import { toast } from 'sonner'
import { z } from 'zod'

import { createSecretErrorText } from './errors'
import { SecretValueInput, type SecretValueHandle } from './secret-value-input'
import { createSecret } from './submit'
import {
  MAX_ENDPOINTS,
  MAX_VALUE_BYTES,
  descriptionSchema,
  isTokenEndpoint,
  secretNameSchema,
  utf8Bytes,
} from './summary'
import { useValueSafeSubmit } from '@/api/value-safe'
import { DialogForm, FormDialog } from '@/components/common/form-dialog'
import { FormField } from '@/components/common/form-field'
import { KeyValueEditor } from '@/components/common/key-value-editor'
import { Button } from '@/components/ui/button'
import { Field, FieldDescription, FieldLabel, FieldLegend, FieldSet } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { labelRowsSchema, rowsToMap } from '@/lib/validation'

export const ENDPOINT_RULE =
  'Use an https URL (http only for localhost, 127.0.0.1 or [::1]) with a host and no user info, query or fragment.'

const schema = z
  .object({
    name: secretNameSchema,
    description: descriptionSchema,
    labels: labelRowsSchema,
    refreshUse: z.enum(['refresh', 'reveal-only'], { error: 'Choose how the secret may be used.' }),
    endpoints: z.array(z.object({ url: z.string() })),
  })
  .superRefine((v, ctx) => {
    if (v.refreshUse !== 'refresh') return
    if (!v.endpoints.length)
      ctx.addIssue({ code: 'custom', message: 'Add at least one endpoint.', path: ['endpoints'] })
    if (v.endpoints.length > MAX_ENDPOINTS)
      ctx.addIssue({
        code: 'custom',
        message: `At most ${MAX_ENDPOINTS} endpoints.`,
        path: ['endpoints'],
      })
    v.endpoints.forEach((e, i) => {
      const message = !e.url.trim()
        ? 'Enter an endpoint.'
        : isTokenEndpoint(e.url)
          ? ''
          : ENDPOINT_RULE
      if (message) ctx.addIssue({ code: 'custom', message, path: ['endpoints', i, 'url'] })
    })
  })
type Input = z.input<typeof schema>
type Values = z.output<typeof schema>

interface CreateSecretDialogProps {
  gw: string
  ws: string
  open: boolean
  onOpenChange: (open: boolean) => void
}

export function CreateSecretDialog({ gw, ws, open, onOpenChange }: CreateSecretDialogProps) {
  return (
    <FormDialog
      open={open}
      onOpenChange={onOpenChange}
      title="New secret"
      description={`A write-only value in workspace ${ws}. The WebUI never shows it again.`}
    >
      <CreateSecretForm gw={gw} ws={ws} onDone={() => onOpenChange(false)} />
    </FormDialog>
  )
}

function CreateSecretForm({ gw, ws, onDone }: { gw: string; ws: string; onDone: () => void }) {
  const handle = useRef<SecretValueHandle>(null)
  const [blocked, setBlocked] = useState(false)
  const [valueError, setValueError] = useState<string | null>(null)
  const { run, pending, error } = useValueSafeSubmit(createSecretErrorText)
  const {
    control,
    handleSubmit,
    register,
    formState: { errors },
  } = useForm<Input, unknown, Values>({
    resolver: zodResolver(schema),
    defaultValues: { name: '', description: '', labels: [], refreshUse: undefined, endpoints: [] },
  })
  const endpoints = useFieldArray({ control, name: 'endpoints' })
  const refreshUse = useWatch({ control, name: 'refreshUse' })

  const onValid = async (v: Values) => {
    if (blocked) return
    const value = handle.current?.take() ?? ''
    if (!value) return setValueError('Enter a value.')
    if (utf8Bytes(value) > MAX_VALUE_BYTES)
      return setValueError(`The value must be at most ${MAX_VALUE_BYTES} bytes.`)
    setValueError(null)
    const ok = await run(
      (qc) =>
        createSecret(qc, gw, ws, {
          name: v.name,
          description: v.description,
          labels: rowsToMap(v.labels),
          refresh:
            v.refreshUse === 'refresh'
              ? { allowedEndpoints: v.endpoints.map((e) => e.url.trim()) }
              : 'reveal-only',
          value,
        }),
      () => handle.current?.clear(),
    )
    if (ok) {
      toast.success(`Secret ${v.name} created.`)
      onDone()
    }
  }

  return (
    <DialogForm
      onSubmit={(e) => void handleSubmit(onValid)(e)}
      submitLabel="Create secret"
      pending={pending}
      error={error}
      submitDisabled={!refreshUse || blocked}
    >
      <FormField
        control={control}
        name="name"
        label="Name"
        description="Lowercase letters, digits and '-'. Cannot be changed later."
        render={({ field, id, invalid }) => (
          <Input
            {...field}
            id={id}
            aria-invalid={invalid || undefined}
            placeholder="oauth-client"
            autoComplete="off"
            data-1p-ignore
            autoFocus
          />
        )}
      />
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
      <FieldSet>
        <FieldLegend variant="label">Use</FieldLegend>
        <div role="radiogroup" aria-label="Use" className="space-y-2 text-sm">
          <label className="flex items-center gap-2">
            <input
              type="radio"
              value="refresh"
              {...register('refreshUse', {
                // One endpoint row to start with.
                onChange: () => {
                  if (!endpoints.fields.length)
                    endpoints.append({ url: '' }, { shouldFocus: false })
                },
              })}
            />
            Use for provider refresh
          </label>
          <label className="flex items-center gap-2">
            <input type="radio" value="reveal-only" {...register('refreshUse')} />
            Reveal-only (CLI use; the WebUI cannot use it)
          </label>
        </div>
        {refreshUse === 'reveal-only' && (
          <FieldDescription>
            A reveal-only secret cannot be used for provider refresh, and the WebUI cannot show it.
            Only an operator can reveal it (an operator-only gateway call) or add allowed endpoints
            later with the OpenShell CLI.
          </FieldDescription>
        )}
        {refreshUse === 'refresh' && <EndpointRows control={control} endpoints={endpoints} />}
        {refreshUse === 'refresh' && errors.endpoints?.message && (
          <p className="text-sm text-destructive">{errors.endpoints.message}</p>
        )}
      </FieldSet>
      <Field data-invalid={valueError ? true : undefined}>
        <FieldLabel htmlFor="secret-value">Value</FieldLabel>
        <SecretValueInput
          id="secret-value"
          handleRef={handle}
          invalid={!!valueError}
          onBlockedChange={setBlocked}
        />
        <FieldDescription>
          Up to {MAX_VALUE_BYTES} bytes, sent exactly as typed or loaded. It cannot be read back.
        </FieldDescription>
        {valueError && <p className="text-sm text-destructive">{valueError}</p>}
      </Field>
    </DialogForm>
  )
}

function EndpointRows({
  control,
  endpoints,
}: {
  control: ReturnType<typeof useForm<Input, unknown, Values>>['control']
  endpoints: ReturnType<typeof useFieldArray<Input, 'endpoints'>>
}) {
  const { fields, append, remove } = endpoints
  return (
    <div className="space-y-2">
      <FieldDescription>
        Token endpoints the value may be sent to during refresh (1 to {MAX_ENDPOINTS}). Set at
        creation only.
      </FieldDescription>
      {fields.map((f, i) => (
        <Controller
          key={f.id}
          control={control}
          name={`endpoints.${i}.url`}
          render={({ field, fieldState }) => (
            <div className="space-y-1">
              <div className="flex gap-2">
                <Input
                  {...field}
                  aria-label={`Endpoint ${i + 1}`}
                  aria-invalid={fieldState.invalid || undefined}
                  className="font-mono text-xs"
                  placeholder="https://auth.example.com/oauth/token"
                  autoComplete="off"
                  spellCheck={false}
                />
                <Button
                  type="button"
                  variant="ghost"
                  size="icon-sm"
                  aria-label={`Remove endpoint ${i + 1}`}
                  onClick={() => remove(i)}
                >
                  <XIcon />
                </Button>
              </div>
              {fieldState.error && (
                <p className="text-xs text-destructive">{fieldState.error.message}</p>
              )}
            </div>
          )}
        />
      ))}
      <Button
        type="button"
        variant="outline"
        size="xs"
        disabled={fields.length >= MAX_ENDPOINTS}
        onClick={() => append({ url: '' })}
      >
        <PlusIcon /> Add endpoint
      </Button>
    </div>
  )
}
