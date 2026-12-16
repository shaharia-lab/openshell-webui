import { zodResolver } from '@hookform/resolvers/zod'
import type { ReactNode } from 'react'
import { Controller, useForm, useWatch, type Control } from 'react-hook-form'
import { z } from 'zod'

import { addCommand, DEFAULT_OIDC_CLIENT_ID, schemeMismatch } from './cli-command'
import { useAddGateway } from '@/api/gateway-registry'
import { useSession } from '@/api/queries'
import type { AddGatewayRequest, AddGatewayResponse, Gateway } from '@/api/types'
import { CopyButton } from '@/components/common/copy-button'
import { DialogForm, FormDialog } from '@/components/common/form-dialog'
import { FormField } from '@/components/common/form-field'
import { Alert, AlertDescription } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
import { DialogClose, DialogFooter } from '@/components/ui/dialog'
import { Field, FieldDescription, FieldLabel, FieldLegend, FieldSet } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'

const UNSUPPORTED_NOTE =
  'ssh:// remote gateways and Cloudflare edge gateways: use `openshell gateway add` in a terminal.'
const READ_ONLY_NOTE =
  'The CLI registry is read-only here (for example, in the Docker image). Run this command on the host.'
/** `openshell gateway add` always activates and has no flag against it. */
const ACTIVATES_NOTE = "This command also makes the gateway the CLI's active one."

const MODES = [
  { value: 'plaintext', label: 'Plaintext (http://)' },
  { value: 'mtls', label: 'mTLS (local certificates)' },
  { value: 'oidc', label: 'OIDC' },
] as const

const schema = z
  .object({
    endpoint: z.string().trim().min(1, 'Enter the gateway endpoint.'),
    name: z.string(),
    mode: z.enum(['plaintext', 'mtls', 'oidc']),
    issuer: z.string(),
    client_id: z.string(),
    audience: z.string(),
    scopes: z.string(),
    set_default: z.boolean(),
  })
  .superRefine((v, ctx) => {
    if (v.mode === 'oidc' && !v.issuer.trim())
      ctx.addIssue({ code: 'custom', path: ['issuer'], message: 'Enter the OIDC issuer.' })
  })
type Values = z.infer<typeof schema>

const DEFAULTS: Values = {
  endpoint: '',
  name: '',
  mode: 'plaintext',
  issuer: '',
  client_id: '',
  audience: '',
  scopes: '',
  set_default: true,
}

/** The request for the form values: trimmed, empty optional fields left out. */
function toRequest(v: Values): AddGatewayRequest {
  const opt = (s: string) => (s.trim() ? s.trim() : undefined)
  const base = {
    endpoint: v.endpoint.trim(),
    ...(opt(v.name) ? { name: opt(v.name) } : {}),
    set_default: v.set_default,
  }
  if (v.mode !== 'oidc') return { ...base, mode: v.mode }
  return {
    ...base,
    mode: 'oidc',
    issuer: v.issuer.trim(),
    ...(opt(v.client_id) ? { client_id: opt(v.client_id) } : {}),
    ...(opt(v.audience) ? { audience: opt(v.audience) } : {}),
    ...(opt(v.scopes) ? { scopes: opt(v.scopes) } : {}),
  }
}

interface Props {
  open: boolean
  onOpenChange: (open: boolean) => void
  /** The "Log in" action for an added OIDC gateway (gateway login fills it in). */
  loginAction?: (gateway: Gateway) => ReactNode
}

/** Registers a gateway in the OpenShell CLI registry, as `openshell gateway add`. */
export function AddGatewayDialog({ open, onOpenChange, loginAction }: Props) {
  return (
    <FormDialog
      open={open}
      onOpenChange={onOpenChange}
      title="Add gateway"
      description="Registers a gateway in the OpenShell CLI on this machine, as openshell gateway add does."
    >
      <AddGatewayForm loginAction={loginAction} />
    </FormDialog>
  )
}

function AddGatewayForm({ loginAction }: Pick<Props, 'loginAction'>) {
  const session = useSession()
  const commandOnly = session.data?.registryWritable === false || session.data?.read_only === true
  const add = useAddGateway({ toastErrors: false })
  const { control, handleSubmit, register } = useForm<Values>({
    resolver: zodResolver(schema),
    defaultValues: DEFAULTS,
  })
  const mode = useWatch({ control, name: 'mode' })

  if (add.data) return <Result result={add.data} loginAction={loginAction} />

  const fields = (
    <>
      <FormField
        control={control}
        name="endpoint"
        label="Endpoint"
        description="Without a scheme, https:// is assumed."
        render={({ field, id, invalid }) => (
          <Input
            {...field}
            id={id}
            aria-invalid={invalid || undefined}
            placeholder={mode === 'plaintext' ? 'http://127.0.0.1:8080' : 'https://127.0.0.1:17670'}
            autoComplete="off"
            autoFocus
          />
        )}
      />
      <FieldSet>
        <FieldLegend variant="label">Authentication</FieldLegend>
        <div role="radiogroup" aria-label="Authentication" className="space-y-2 text-sm">
          {MODES.map((m) => (
            <label key={m.value} className="flex items-center gap-2">
              <input type="radio" value={m.value} {...register('mode')} />
              {m.label}
            </label>
          ))}
        </div>
        {mode === 'mtls' && (
          <FieldDescription>
            Uses the client certificates of a locally installed gateway package (
            <code>$OPENSHELL_LOCAL_TLS_DIR</code> or <code>~/.local/state/openshell/tls</code>), or
            the ones already in this gateway&apos;s CLI directory.
          </FieldDescription>
        )}
      </FieldSet>
      {mode === 'oidc' && <OidcFields control={control} />}
      <FormField
        control={control}
        name="name"
        label="Name"
        description="Letters, digits, dot, dash and underscore."
        render={({ field, id, invalid }) => (
          <Input
            {...field}
            id={id}
            aria-invalid={invalid || undefined}
            placeholder="Derived from the endpoint (openshell for this machine)"
            autoComplete="off"
          />
        )}
      />
      {!commandOnly && (
        <Controller
          control={control}
          name="set_default"
          render={({ field }) => (
            <Field orientation="horizontal">
              <Checkbox
                id="gw-set-default"
                checked={field.value}
                onCheckedChange={field.onChange}
              />
              <FieldLabel htmlFor="gw-set-default">
                Make it the CLI&apos;s active gateway
              </FieldLabel>
            </Field>
          )}
        />
      )}
      <p className="text-xs text-muted-foreground">{UNSUPPORTED_NOTE}</p>
    </>
  )

  if (commandOnly) return <CommandOnly control={control}>{fields}</CommandOnly>

  return (
    <DialogForm
      onSubmit={handleSubmit((v) => add.mutate(toRequest(v)))}
      submitLabel="Add gateway"
      pending={add.isPending}
      error={add.error}
    >
      {fields}
    </DialogForm>
  )
}

function OidcFields({ control }: { control: Control<Values> }) {
  const text = (
    name: 'issuer' | 'client_id' | 'audience' | 'scopes',
    label: string,
    ph: string,
  ) => (
    <FormField
      control={control}
      name={name}
      label={label}
      render={({ field, id, invalid }) => (
        <Input
          {...field}
          id={id}
          aria-invalid={invalid || undefined}
          placeholder={ph}
          autoComplete="off"
        />
      )}
    />
  )
  return (
    <>
      {text('issuer', 'Issuer', 'https://idp.example.com/realms/openshell')}
      {text('client_id', 'Client ID', DEFAULT_OIDC_CLIENT_ID)}
      {text('audience', 'Audience', 'Optional')}
      {text('scopes', 'Scopes', 'Optional, space-separated')}
    </>
  )
}

/** The form, with the equivalent CLI command instead of a submit button. */
function CommandOnly({ control, children }: { control: Control<Values>; children: ReactNode }) {
  const values = useWatch({ control }) as Values
  const req = toRequest({ ...DEFAULTS, ...values })
  const mismatch = req.endpoint ? schemeMismatch(req) : undefined
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="min-h-0 flex-1 space-y-5 overflow-y-auto p-4">
        {children}
        <Alert>
          <AlertDescription>{READ_ONLY_NOTE}</AlertDescription>
        </Alert>
        {mismatch ? (
          <p className="text-sm text-destructive">{mismatch}</p>
        ) : (
          <div className="space-y-2">
            <Command text={addCommand(req)} />
            <p className="text-xs text-muted-foreground">{ACTIVATES_NOTE}</p>
          </div>
        )}
      </div>
      <DialogFooter className="m-0 rounded-b-xl">
        <DialogClose render={<Button type="button" variant="outline" />}>Close</DialogClose>
      </DialogFooter>
    </div>
  )
}

/** A read-only command with a copy button. */
export function Command({ text }: { text: string }) {
  return (
    <div className="flex items-start gap-2 rounded-md border bg-muted/40 p-2">
      <pre className="min-w-0 flex-1 font-mono text-xs break-all whitespace-pre-wrap">{text}</pre>
      <CopyButton value={text} />
    </div>
  )
}

function Result({
  result,
  loginAction,
}: {
  result: AddGatewayResponse
  loginAction?: (gateway: Gateway) => ReactNode
}) {
  const g = result.gateway
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="min-h-0 flex-1 space-y-4 overflow-y-auto p-4 text-sm">
        <p className="font-medium">Added {g.name}</p>
        {result.warning && (
          <Alert className="border-amber-500/25 bg-amber-500/10 text-amber-700 dark:text-amber-400">
            <AlertDescription className="text-inherit">{result.warning}</AlertDescription>
          </Alert>
        )}
        {result.env_override && (
          <p className="text-muted-foreground">
            OPENSHELL_GATEWAY={result.env_override} overrides the CLI default.
          </p>
        )}
        {g.auth_mode === 'oidc' &&
          (loginAction ? (
            loginAction(g)
          ) : (
            <div className="space-y-2">
              <Label>Log in with</Label>
              <Command text={`openshell gateway login ${g.name}`} />
            </div>
          ))}
      </div>
      <DialogFooter className="m-0 rounded-b-xl">
        <DialogClose render={<Button type="button" />}>Done</DialogClose>
      </DialogFooter>
    </div>
  )
}
