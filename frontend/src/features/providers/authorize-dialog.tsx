import { zodResolver } from '@hookform/resolvers/zod'
import { useQueryClient } from '@tanstack/react-query'
import { RefreshCwIcon, TriangleAlertIcon } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import { useForm } from 'react-hook-form'
import { toast } from 'sonner'
import { z } from 'zod'

import { issuerProblem } from './oauth-authorize'
import { api } from '@/api/client'
import { SANITIZED_ERROR } from '@/api/errors'
import { useRpc } from '@/api/mutations'
import { useOAuthFlow } from '@/api/oauth'
import { qk } from '@/api/queries'
import { DialogForm } from '@/components/common/form-dialog'
import { FormField } from '@/components/common/form-field'
import { OAuthFlowStatus } from '@/components/common/oauth-flow-status'
import { SimpleSelect } from '@/components/common/simple-select'
import { WriteButton } from '@/components/common/write-button'
import { Alert, AlertDescription } from '@/components/ui/alert'
import { Input } from '@/components/ui/input'

const schema = z.object({
  credential_key: z.string().min(1, 'Pick a credential.'),
  issuer: z.string().superRefine((v, ctx) => {
    const problem = issuerProblem(v)
    if (problem) ctx.addIssue({ code: 'custom', message: problem })
  }),
  client_id: z.string().refine((v) => v.trim().length > 0, 'Enter the client ID.'),
})
type Values = z.infer<typeof schema>

const BUSY = ['starting', 'pending', 'completing']

interface AuthorizeDialogProps {
  gw: string
  /** The provider's own workspace. */
  ws: string
  provider: string
  keys: string[]
  /** Whether `keys` come from the provider's resolved profile. */
  profileKnown: boolean
  initialKey?: string
  onDone: () => void
}

/**
 * "Authorize in browser": the backend runs the issuer's sign-in, saves the
 * refresh token as refresh material and rotates once. No token reaches the
 * page. Closing the dialog does not cancel a sign-in in progress.
 */
export function AuthorizeDialog({
  gw,
  ws,
  provider,
  keys,
  profileKnown,
  initialKey,
  onDone,
}: AuthorizeDialogProps) {
  const qc = useQueryClient()
  const flow = useOAuthFlow()
  // The key the backend resolved for the current flow, never resolved here
  // again: the profile may change during the sign-in.
  const [flowKey, setFlowKey] = useState<string>()
  const rotate = useRpc(gw, 'RotateProviderCredential', {
    onSuccess: (res, v) => {
      const key = v.body.credential_key
      if (res.status?.status === 'refreshed' && !res.status.last_error) {
        toast.success(`${key} rotated.`)
      } else {
        toast.warning(`The gateway did not confirm that ${key} was rotated.`, {
          description: "Check the credential's refresh status before rotating again.",
        })
      }
    },
  })
  const { control, handleSubmit } = useForm<Values>({
    resolver: zodResolver(schema),
    defaultValues: { credential_key: initialKey || keys[0] || '', issuer: '', client_id: '' },
  })

  const savedNotRotated =
    flow.status === 'failed' && flow.error === SANITIZED_ERROR.oauthSavedRotateFailed
  // The first rotation may still be running: never offer another one here.
  const rotateUnconfirmed =
    flow.status === 'failed' && flow.error === SANITIZED_ERROR.oauthSavedRotateUnconfirmed

  // useOAuthFlow has no success callback: react to each terminal state once.
  const handled = useRef<string>('')
  useEffect(() => {
    const mark = `${flow.status}:${flow.error ?? ''}`
    if (handled.current === mark) return
    handled.current = mark
    if (flow.status === 'succeeded') {
      toast.success(flowKey ? `Authorized ${flowKey}.` : 'Authorized.')
      void qc.invalidateQueries({ queryKey: qk.gw(gw) })
      onDone()
    } else if (savedNotRotated || rotateUnconfirmed) {
      void qc.invalidateQueries({ queryKey: qk.gw(gw) })
    }
  }, [flow.status, flow.error, savedNotRotated, rotateUnconfirmed, flowKey, qc, gw, onDone])

  const onValid = (v: Values) => {
    if (BUSY.includes(flow.status)) return
    if (flow.status !== 'idle') flow.reset()
    flow.start(async () => {
      setFlowKey(undefined)
      const started = await api.providerOAuthAuthorize(gw, ws, provider, {
        credential_key: v.credential_key,
        issuer: v.issuer.trim(),
        client_id: v.client_id.trim(),
      })
      setFlowKey(started.credential_key)
      return started
    })
  }

  return (
    <DialogForm
      onSubmit={(e) => void handleSubmit(onValid)(e)}
      submitLabel={flow.status === 'completing' ? 'Finishing…' : 'Authorize'}
      submitDisabled={BUSY.includes(flow.status) || rotate.isPending}
    >
      <FormField
        control={control}
        name="credential_key"
        label="Credential"
        description={
          profileKnown
            ? undefined
            : "The WebUI could not read this provider's profile; the WebUI server checks the credential when you start."
        }
        render={({ field, id }) => (
          <SimpleSelect
            id={id}
            aria-label="Credential"
            className="w-full font-mono text-xs"
            value={field.value}
            onValueChange={field.onChange}
            options={keys.map((k) => ({ value: k, label: k }))}
          />
        )}
      />
      <FormField
        control={control}
        name="issuer"
        label="Issuer"
        description="The OIDC issuer whose token endpoint is the credential's refresh token URL."
        render={({ field, id }) => (
          <Input
            {...field}
            id={id}
            type="url"
            placeholder="https://sso.example.com/realms/services"
            autoComplete="off"
            spellCheck={false}
          />
        )}
      />
      <FormField
        control={control}
        name="client_id"
        label="Client ID"
        description="A public client registered for this WebUI's loopback callback."
        render={({ field, id }) => (
          <Input {...field} id={id} autoComplete="off" spellCheck={false} />
        )}
      />
      {savedNotRotated || rotateUnconfirmed ? (
        <Alert>
          <TriangleAlertIcon />
          <AlertDescription className="space-y-2">
            <p>{flow.error}</p>
            {savedNotRotated && flowKey && (
              <WriteButton
                type="button"
                size="sm"
                variant="outline"
                disabled={rotate.isPending}
                // Any answer outdates this alert; the card shows the new status.
                onClick={() =>
                  rotate.mutate(
                    { ws, body: { provider, credential_key: flowKey } },
                    { onSuccess: onDone },
                  )
                }
              >
                <RefreshCwIcon /> Rotate now
              </WriteButton>
            )}
          </AlertDescription>
        </Alert>
      ) : (
        <OAuthFlowStatus flow={flow} />
      )}
      {flow.status === 'cancelled' && (
        <p className="text-sm text-muted-foreground">
          This sign-in was replaced by a newer one for the same credential.
        </p>
      )}
    </DialogForm>
  )
}
