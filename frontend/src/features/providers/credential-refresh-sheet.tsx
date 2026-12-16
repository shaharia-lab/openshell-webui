import { zodResolver } from '@hookform/resolvers/zod'
import { LogInIcon, PlusIcon, RefreshCwIcon, SettingsIcon, Trash2Icon, XIcon } from 'lucide-react'
import { useState } from 'react'
import { Controller, useFieldArray, useForm, useWatch, type Control } from 'react-hook-form'
import { Link } from 'react-router'
import { toast } from 'sonner'
import { z } from 'zod'

import { AuthorizeDialog } from './authorize-dialog'
import { authorizeCandidates, resolveProfile } from './oauth-authorize'
import { refreshHealth } from './refresh-health'
import {
  buildRefreshRequest,
  effectiveTokenEndpoint,
  materialKeyProblems,
  refreshErrorText,
  secretCompatibility,
  secretMaterialProblems,
  type RefreshFormValues,
} from './refresh-request'
import { STRATEGIES } from './refresh-strategies'
import { useRpc } from '@/api/mutations'
import {
  useGwCall,
  useProfiles,
  useProviderProfileFor,
  useSecrets,
  useSession,
} from '@/api/queries'
import { submitValueSafe, useValueSafeSubmit } from '@/api/value-safe'
import { secretErrorMessage } from '@/features/secrets/errors'
import { isRefreshEligible } from '@/features/secrets/summary'
import { Button } from '@/components/ui/button'
import { useConfirm } from '@/components/common/confirm-context'
import { DialogForm, FormDialog } from '@/components/common/form-dialog'
import { FormField } from '@/components/common/form-field'
import { KeyValueEditor } from '@/components/common/key-value-editor'
import { KeyValueList } from '@/components/common/key-value-list'
import { QueryView } from '@/components/common/query-view'
import { RelativeTime } from '@/components/common/relative-time'
import { SimpleSelect } from '@/components/common/simple-select'
import { StatusBadge } from '@/components/common/status-badge'
import { WriteButton } from '@/components/common/write-button'
import { Card, CardContent } from '@/components/ui/card'
import { FieldDescription, FieldLegend, FieldSet } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import {
  Sheet,
  SheetContent,
  SheetDescription,
  SheetHeader,
  SheetTitle,
} from '@/components/ui/sheet'
import type { Provider } from '@/gen/datamodel'
import type { ProviderProfile } from '@/gen/openshell'
import { enumLabel, formatDateTime } from '@/lib/format'
import { CONFIG_KEY_RE, configRowsSchema } from '@/lib/validation'

const OAUTH2_REFRESH = 'PROVIDER_CREDENTIAL_REFRESH_STRATEGY_OAUTH2_REFRESH_TOKEN'

const strategyLabel = (s?: string) => enumLabel(s, 'PROVIDER_CREDENTIAL_REFRESH_STRATEGY_')

interface CredentialRefreshSheetProps {
  gw: string
  provider: Provider | null
  onOpenChange: (open: boolean) => void
}

/** Refresh status of a provider's credentials, with rotate and configure. */
export function CredentialRefreshSheet({
  gw,
  provider,
  onOpenChange,
}: CredentialRefreshSheetProps) {
  return (
    <Sheet open={!!provider} onOpenChange={onOpenChange}>
      <SheetContent className="w-full overflow-y-auto data-[side=right]:sm:max-w-xl">
        <SheetHeader>
          <SheetTitle>Credential refresh · {provider?.metadata?.name}</SheetTitle>
          <SheetDescription>
            How the gateway renews this provider's credentials, and when it last did.
          </SheetDescription>
        </SheetHeader>
        {provider && (
          // Keyed by gateway, provider workspace and name: same-named providers
          // in two workspaces never share form or picker state.
          <RefreshBody
            key={`${gw}/${provider.metadata?.workspace || 'default'}/${provider.metadata?.name ?? ''}`}
            gw={gw}
            provider={provider}
          />
        )}
      </SheetContent>
    </Sheet>
  )
}

function RefreshBody({ gw, provider }: { gw: string; provider: Provider }) {
  const name = provider.metadata?.name ?? ''
  const ws = provider.metadata?.workspace || 'default'
  const status = useGwCall(gw, 'GetProviderRefreshStatus', ws, { provider: name })
  const [configuring, setConfiguring] = useState<string | null>(null)
  const confirm = useConfirm()
  const rotate = useRpc(gw, 'RotateProviderCredential', {
    success: (_, v) => `${v.body.credential_key} rotated.`,
  })
  const remove = useRpc(gw, 'DeleteProviderRefresh', {
    toastErrors: false,
    success: 'Refresh configuration removed.',
  })
  const keys = Object.keys(provider.credentials ?? {})
  const [authorizing, setAuthorizing] = useState<string | null>(null)
  const session = useSession()
  // The provider's own workspace's profiles, resolved by the rule the backend uses.
  const profiles = useProfiles(gw, ws)
  const resolved = profiles.isSuccess
    ? resolveProfile(profiles.data.profiles ?? [], provider)
    : undefined
  // Unknown profile: offer the provider's keys and let the backend decide.
  const authorizeKeys = resolved ? authorizeCandidates(resolved) : keys
  const authorizeReason =
    session.data?.oauthRedirectUri === null
      ? 'Browser sign-in needs the WebUI on a loopback address (127.0.0.1).'
      : resolved && authorizeKeys.length === 0
        ? "No credential of this provider's profile can be authorized in the browser (it needs oauth2_refresh_token refresh for a public client)."
        : undefined

  return (
    <div className="space-y-4 px-4 pb-4">
      <div className="flex justify-end gap-2">
        <WriteButton
          size="sm"
          variant="outline"
          disabledReason={authorizeReason}
          onClick={() => setAuthorizing('')}
        >
          <LogInIcon /> Authorize in browser
        </WriteButton>
        <WriteButton size="sm" variant="outline" onClick={() => setConfiguring('')}>
          <SettingsIcon /> Configure refresh
        </WriteButton>
      </div>
      <QueryView query={status}>
        {(data) =>
          data.credentials?.length ? (
            <div className="space-y-3">
              {data.credentials.map((c) => (
                <Card key={c.credential_key} size="sm">
                  <CardContent className="space-y-3">
                    <div className="flex flex-wrap items-center gap-2">
                      <code className="font-mono text-sm font-medium">{c.credential_key}</code>
                      <StatusBadge tone={refreshHealth(c).tone} title={c.status}>
                        {refreshHealth(c).label}
                      </StatusBadge>
                      <div className="ml-auto flex gap-1">
                        {c.strategy === OAUTH2_REFRESH &&
                          authorizeKeys.includes(c.credential_key ?? '') && (
                            <WriteButton
                              size="icon-sm"
                              variant="ghost"
                              aria-label="Reauthorize in browser"
                              disabledReason={authorizeReason}
                              onClick={() => setAuthorizing(c.credential_key ?? '')}
                            >
                              <LogInIcon />
                            </WriteButton>
                          )}
                        <WriteButton
                          size="sm"
                          variant="ghost"
                          disabled={rotate.isPending}
                          onClick={() =>
                            rotate.mutate({
                              ws,
                              body: { provider: name, credential_key: c.credential_key },
                            })
                          }
                        >
                          <RefreshCwIcon /> Rotate now
                        </WriteButton>
                        <WriteButton
                          size="icon-sm"
                          variant="ghost"
                          aria-label="Configure"
                          onClick={() => setConfiguring(c.credential_key ?? '')}
                        >
                          <SettingsIcon />
                        </WriteButton>
                        <WriteButton
                          size="icon-sm"
                          variant="ghost"
                          aria-label="Remove refresh configuration"
                          onClick={() =>
                            confirm({
                              title: `Stop refreshing ${c.credential_key}?`,
                              description:
                                'The stored refresh material is deleted. The current credential value stays until it expires.',
                              confirmLabel: 'Remove',
                              destructive: true,
                              onConfirm: () =>
                                remove.mutateAsync({
                                  ws,
                                  body: {
                                    provider: name,
                                    credential_key: c.credential_key,
                                    allow_missing: true,
                                  },
                                }),
                            })
                          }
                        >
                          <Trash2Icon />
                        </WriteButton>
                      </div>
                    </div>
                    <KeyValueList
                      items={[
                        { label: 'Strategy', value: strategyLabel(c.strategy) },
                        {
                          label: 'Expires',
                          value: c.expiration_time && (
                            <span title={formatDateTime(c.expiration_time)}>
                              <RelativeTime iso={c.expiration_time} />
                            </span>
                          ),
                          optional: true,
                        },
                        {
                          label: 'Next refresh',
                          value: c.next_refresh_time && <RelativeTime iso={c.next_refresh_time} />,
                          optional: true,
                        },
                        {
                          label: 'Last refresh',
                          value: c.last_refresh_time && <RelativeTime iso={c.last_refresh_time} />,
                          optional: true,
                        },
                        {
                          label: 'Last error',
                          value: c.last_error && (
                            <span className="text-destructive">{c.last_error}</span>
                          ),
                          optional: true,
                        },
                        {
                          label: 'Failure',
                          value: [c.failure_code, c.provider_error_subtype]
                            .filter(Boolean)
                            .join(' / '),
                          optional: true,
                        },
                        {
                          label: 'Recovery',
                          value:
                            c.recovery_action &&
                            c.recovery_action !==
                              'PROVIDER_CREDENTIAL_REFRESH_RECOVERY_ACTION_UNSPECIFIED'
                              ? enumLabel(
                                  c.recovery_action,
                                  'PROVIDER_CREDENTIAL_REFRESH_RECOVERY_ACTION_',
                                )
                              : '',
                          optional: true,
                        },
                      ]}
                    />
                  </CardContent>
                </Card>
              ))}
            </div>
          ) : (
            <p className="text-sm text-muted-foreground">
              No credential of this provider refreshes. Static credentials stay as entered until you
              update them.
            </p>
          )
        }
      </QueryView>

      <FormDialog
        open={authorizing !== null}
        onOpenChange={(o) => !o && setAuthorizing(null)}
        title="Authorize in browser"
        description="Sign in with the issuer in a new tab. The WebUI server saves the refresh token as refresh material and rotates the credential once; the token never reaches this page. Closing this dialog does not cancel a sign-in in progress."
      >
        {authorizing !== null && (
          <AuthorizeDialog
            gw={gw}
            ws={ws}
            provider={name}
            keys={authorizeKeys}
            profileKnown={!!resolved}
            profile={resolved}
            initialKey={authorizing}
            onDone={() => setAuthorizing(null)}
          />
        )}
      </FormDialog>

      <FormDialog
        open={configuring !== null}
        onOpenChange={(o) => !o && setConfiguring(null)}
        title="Configure credential refresh"
        description="The gateway mints new values from this material. Material values are stored as secrets."
      >
        {configuring !== null && (
          <ConfigureForm
            gw={gw}
            ws={ws}
            provider={provider}
            keys={keys}
            initialKey={configuring}
            onDone={() => setConfiguring(null)}
          />
        )}
      </FormDialog>
    </div>
  )
}

const secretRowsSchema = z.array(z.object({ key: z.string(), secret: z.string() }))

const configureSchema = z
  .object({
    key: z.string().min(1, 'Pick a credential.'),
    strategy: z.string().min(1),
    material: configRowsSchema,
    secretMaterial: secretRowsSchema,
    expires: z.string(),
  })
  .superRefine((v, ctx) => {
    v.secretMaterial.forEach((r, i) => {
      const k = r.key.trim()
      if (!k && r.secret)
        ctx.addIssue({
          code: 'custom',
          message: 'Enter a key.',
          path: ['secretMaterial', i, 'key'],
        })
      else if (k && !CONFIG_KEY_RE.test(k))
        ctx.addIssue({
          code: 'custom',
          message: `${k} may use only letters, digits, '.', '_' and '-'.`,
          path: ['secretMaterial', i, 'key'],
        })
      else if (k && !r.secret)
        ctx.addIssue({
          code: 'custom',
          message: 'Pick a secret.',
          path: ['secretMaterial', i, 'secret'],
        })
    })
    const { both, repeated } = materialKeyProblems(v)
    if (both.length)
      ctx.addIssue({
        code: 'custom',
        message: `A material key comes from either a value or a secret, not both: ${both.join(', ')}.`,
        path: ['secretMaterial'],
      })
    if (repeated.length)
      ctx.addIssue({
        code: 'custom',
        message: `Each secret-backed material key can appear once: ${repeated.join(', ')}.`,
        path: ['secretMaterial'],
      })
  })
type ConfigureValues = z.infer<typeof configureSchema>

function ConfigureForm({
  gw,
  ws,
  provider,
  keys,
  initialKey,
  onDone,
}: {
  gw: string
  ws: string
  provider: Provider
  keys: string[]
  initialKey: string
  onDone: () => void
}) {
  const name = provider.metadata?.name ?? ''
  const secrets = useSecrets(gw, ws)
  const profile = useProviderProfileFor(gw, provider)
  // Only the provider's own profile, from an enabled query whose last fetch
  // succeeded, counts: cached data after a failed refetch, or under a disabled
  // query's key, is "unknown".
  const resolved =
    profile.isEnabled && profile.isSuccess && profile.data.profile?.id === provider.type
      ? profile.data.profile
      : undefined
  // Material values go through the value-safe path: never into a mutation's variables.
  const { run, pending, error } = useValueSafeSubmit(refreshErrorText)
  const {
    control,
    handleSubmit,
    getValues,
    setValue,
    setError,
    formState: { errors },
  } = useForm<ConfigureValues>({
    resolver: zodResolver(configureSchema),
    defaultValues: {
      key: initialKey || keys[0] || '',
      strategy: STRATEGIES[0].value,
      material: [],
      secretMaterial: [],
      expires: '',
    },
  })
  const clearMaterial = () =>
    getValues('material').forEach((_, i) => setValue(`material.${i}.value`, ''))
  const onValid = async (v: RefreshFormValues) => {
    // Picks may have gone stale since they were made (list refetched, credential
    // or material changed): check them against what is known now. Unknown
    // compatibility still passes; the gateway decides.
    // A successful list may omit the empty repeated field: that is known empty.
    // A failed one (cached data included) can check nothing: picks are refused.
    const listed = secrets.isSuccess
      ? (secrets.data.secrets ?? [])
      : secrets.isError
        ? 'failed'
        : undefined
    const problems = secretMaterialProblems(v, listed, resolved)
    if (problems.length) {
      for (const p of problems)
        setError(`secretMaterial.${p.index}.secret`, { message: p.message }, { shouldFocus: true })
      return
    }
    const ok = await run(async (qc) => {
      await submitValueSafe(qc, gw, ws, 'ConfigureProviderRefresh', buildRefreshRequest(name, v))
    }, clearMaterial)
    if (ok) {
      toast.success(`Refresh configured for ${v.key}.`)
      onDone()
    }
  }
  return (
    <DialogForm
      onSubmit={(e) => void handleSubmit(onValid)(e)}
      submitLabel="Save"
      pending={pending}
      error={error}
    >
      <div className="grid gap-4 sm:grid-cols-2">
        <FormField
          control={control}
          name="key"
          label="Credential"
          render={({ field, id }) => (
            <SimpleSelect
              id={id}
              className="w-full font-mono text-xs"
              value={field.value}
              onValueChange={field.onChange}
              options={keys.map((k) => ({ value: k, label: k }))}
            />
          )}
        />
        <FormField
          control={control}
          name="strategy"
          label="Strategy"
          render={({ field, id }) => (
            <SimpleSelect
              id={id}
              className="w-full"
              value={field.value}
              onValueChange={field.onChange}
              options={STRATEGIES}
            />
          )}
        />
      </div>
      <FieldSet>
        <FieldLegend variant="label">Material</FieldLegend>
        <FieldDescription>
          Names depend on the strategy and the provider profile, e.g. refresh_token, client_id,
          role_arn.
        </FieldDescription>
        <KeyValueEditor
          control={control}
          name="material"
          secret
          addLabel="Add material"
          keyPlaceholder="name"
          valuePlaceholder="value"
        />
      </FieldSet>
      <SecretMaterial secrets={secrets} profile={resolved} control={control} />
      {/* Key collisions are reported on the whole list (field-array root). */}
      {(errors.secretMaterial?.root?.message ?? errors.secretMaterial?.message) && (
        <p className="text-sm text-destructive">
          {errors.secretMaterial?.root?.message ?? errors.secretMaterial?.message}
        </p>
      )}
      <FormField
        control={control}
        name="expires"
        label="Current value expires"
        description="Optional, when the credential's current value stops working."
        render={({ field, id }) => (
          <Input {...field} id={id} type="datetime-local" className="w-fit" />
        )}
      />
    </DialogForm>
  )
}

/** "Material from workspace secrets": key + secret rows from the provider's workspace. */
function SecretMaterial({
  secrets,
  profile,
  control,
}: {
  secrets: ReturnType<typeof useSecrets>
  /** The provider's own resolved profile, or undefined when unknown. */
  profile: ProviderProfile | undefined
  control: Control<ConfigureValues>
}) {
  const { fields, append, remove } = useFieldArray({ control, name: 'secretMaterial' })
  const [key, strategy, material, secretMaterial] = useWatch({
    control,
    name: ['key', 'strategy', 'material', 'secretMaterial'],
  })
  const endpoint = effectiveTokenEndpoint(profile, {
    key,
    strategy,
    material: material ?? [],
    secretMaterial: secretMaterial ?? [],
  })
  // Only a successful list offers secrets: data cached before a failed refetch
  // (e.g. permission lost) is never offered.
  const eligible = secrets.isSuccess ? (secrets.data.secrets ?? []).filter(isRefreshEligible) : []
  const options = eligible
    .map((s) => {
      const name = s.metadata?.name ?? ''
      const c = secretCompatibility(s, endpoint)
      return c.kind === 'incompatible'
        ? { value: name, label: `${name} (Not allowed for ${c.endpoint})`, disabled: true }
        : { value: name, label: name }
    })
    .sort((a, b) => Number(!!a.disabled) - Number(!!b.disabled))

  let status: React.ReactNode = null
  if (secrets.error) {
    status = <p className="text-sm text-muted-foreground">{secretErrorMessage(secrets.error)}</p>
  } else if (!secrets.isSuccess) {
    status = <p className="text-sm text-muted-foreground">Loading secrets…</p>
  } else if (!eligible.length) {
    status = (
      <p className="text-sm text-muted-foreground">
        No secret in this workspace can be used for refresh. Create one with allowed refresh
        endpoints on the{' '}
        <Link to="/secrets" className="underline underline-offset-2">
          Secrets page
        </Link>
        .
      </p>
    )
  } else if (endpoint) {
    status = (
      <FieldDescription>
        Secrets are disabled unless they allow {endpoint}, the token endpoint of this credential.
        The gateway has the final say; the OpenShell CLI remains available.
      </FieldDescription>
    )
  }
  // Rows stay visible whatever the list does: a pick that is submitted is always shown.
  const content = (
    <div className="space-y-2">
      {status}
      {fields.map((f, i) => (
        <div key={f.id} className="grid grid-cols-[minmax(0,2fr)_minmax(0,3fr)_auto] gap-2">
          <Controller
            control={control}
            name={`secretMaterial.${i}.key`}
            render={({ field, fieldState }) => (
              <div className="space-y-1">
                <Input
                  {...field}
                  aria-label={`Secret material key ${i + 1}`}
                  aria-invalid={fieldState.invalid || undefined}
                  className="font-mono text-xs"
                  placeholder="client_secret"
                  autoComplete="off"
                  spellCheck={false}
                />
                {fieldState.error && (
                  <p className="text-xs text-destructive">{fieldState.error.message}</p>
                )}
              </div>
            )}
          />
          <Controller
            control={control}
            name={`secretMaterial.${i}.secret`}
            render={({ field, fieldState }) => (
              <div className="space-y-1">
                <SimpleSelect
                  aria-label={`Secret for material ${i + 1}`}
                  className="w-full font-mono text-xs"
                  value={field.value}
                  onValueChange={field.onChange}
                  options={options}
                  placeholder="Pick a secret"
                />
                {fieldState.error && (
                  <p className="text-xs text-destructive">{fieldState.error.message}</p>
                )}
              </div>
            )}
          />
          <Button
            type="button"
            variant="ghost"
            size="icon-sm"
            aria-label={`Remove secret material ${i + 1}`}
            onClick={() => remove(i)}
          >
            <XIcon />
          </Button>
        </div>
      ))}
    </div>
  )

  return (
    <FieldSet>
      <FieldLegend variant="label">Material from workspace secrets</FieldLegend>
      <FieldDescription>
        The gateway reads the value from the secret at each refresh. Only secrets with allowed
        refresh endpoints are listed.
      </FieldDescription>
      {content}
      {eligible.length > 0 && (
        <Button
          type="button"
          variant="outline"
          size="xs"
          className="w-fit"
          onClick={() => append({ key: '', secret: '' })}
        >
          <PlusIcon /> Add secret material
        </Button>
      )}
    </FieldSet>
  )
}
