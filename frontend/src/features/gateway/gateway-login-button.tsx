import { useQueryClient } from '@tanstack/react-query'
import { useEffect, type MouseEvent } from 'react'

import {
  cliCommand,
  flowBusy,
  flowRetryable,
  loginMode,
  logoutMode,
  type AuthContext,
} from './gateway-auth'
import { api } from '@/api/client'
import { useGatewayLogout } from '@/api/mutations'
import { useOAuthFlow } from '@/api/oauth'
import { qk, useSession } from '@/api/queries'
import type { Gateway } from '@/api/types'
import { useConfirm } from '@/components/common/confirm-context'
import { CopyButton } from '@/components/common/copy-button'
import { OAuthFlowStatus } from '@/components/common/oauth-flow-status'
import { WriteButton } from '@/components/common/write-button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'

const CANCELLED = 'Sign-in was cancelled (for example by a logout).'
const REGISTRY_READ_ONLY = 'The CLI registry is read-only here (for example in the Docker image).'

const stop = (e: MouseEvent) => e.stopPropagation()

/** The session facts that decide how sign-in is offered; undefined while loading. */
function useAuthContext(): AuthContext | undefined {
  const { data } = useSession()
  if (!data) return undefined
  return {
    readOnly: data.read_only,
    registryWritable: data.registryWritable,
    oauthRedirectUri: data.oauthRedirectUri,
  }
}

/** The CLI command to run instead, with a copy button. */
function CliHint({
  action,
  gateway,
  registryReadOnly,
}: {
  action: 'login' | 'logout'
  gateway: Gateway
  registryReadOnly: boolean
}) {
  const cmd = cliCommand(action, gateway.name)
  return (
    <div className="space-y-1 text-xs" onClick={stop}>
      <div className="flex items-center gap-1">
        <span className="text-muted-foreground">Run in a terminal:</span>
        <code className="font-mono">{cmd}</code>
        <CopyButton value={cmd} />
      </div>
      {registryReadOnly && <p className="text-muted-foreground">{REGISTRY_READ_ONLY}</p>}
    </div>
  )
}

/** Signs in to an OIDC gateway in a new tab, or shows the CLI command. */
export function GatewayLoginButton({ gateway }: { gateway: Gateway }) {
  const ctx = useAuthContext()
  const flow = useOAuthFlow()
  const qc = useQueryClient()
  const { status } = flow
  const name = gateway.name

  useEffect(() => {
    if (status !== 'succeeded') return
    void qc.invalidateQueries({ queryKey: qk.gateways })
    void qc.invalidateQueries({ queryKey: qk.gw(name) })
  }, [status, qc, name])

  if (!ctx) return null
  const mode = loginMode(gateway, ctx)
  if (mode === 'none') return null
  if (mode === 'cli') {
    return <CliHint action="login" gateway={gateway} registryReadOnly={!ctx.registryWritable} />
  }
  if (mode === 'read-only') {
    // The wrapper stops clicks a disabled button cannot catch (it has no pointer events).
    return (
      <div className="inline-flex" onClick={stop}>
        <WriteButton size="sm" variant="outline">
          Log in
        </WriteButton>
      </div>
    )
  }
  const retry = flowRetryable(status)
  return (
    <div className="space-y-2" onClick={stop}>
      <WriteButton
        size="sm"
        variant="outline"
        disabled={flowBusy(status)}
        onClick={(e) => {
          e.stopPropagation()
          if (retry) flow.reset()
          flow.start(() => api.gatewayLogin(name))
        }}
      >
        {retry ? 'Try again' : 'Log in'}
      </WriteButton>
      {status === 'cancelled' ? (
        <p className="text-sm text-muted-foreground">{CANCELLED}</p>
      ) : (
        <OAuthFlowStatus flow={flow} />
      )}
    </div>
  )
}

/** Signs out of an OIDC gateway after confirmation, or shows the CLI command. */
export function GatewayLogoutButton({ gateway }: { gateway: Gateway }) {
  const ctx = useAuthContext()
  const confirm = useConfirm()
  const logout = useGatewayLogout()
  if (!ctx) return null
  const mode = logoutMode(gateway, ctx)
  if (mode === 'none') return null
  if (mode === 'cli') {
    return <CliHint action="logout" gateway={gateway} registryReadOnly={!ctx.registryWritable} />
  }
  return (
    <div className="inline-flex" onClick={stop}>
      <WriteButton
        size="sm"
        variant="outline"
        onClick={(e) => {
          e.stopPropagation()
          if (mode !== 'browser') return
          confirm({
            title: `Log out of ${gateway.name}?`,
            description:
              'The WebUI and the CLI both lose access until you log in again. ' +
              'Open terminals and port forwards keep running until they end.',
            confirmLabel: 'Log out',
            destructive: true,
            onConfirm: () => logout.mutateAsync(gateway.name),
          })
        }}
      >
        Log out
      </WriteButton>
    </div>
  )
}

/** Log out with a valid token, Log in otherwise; nothing for gateways without sign-in. */
export function GatewayAuthActions({ gateway }: { gateway: Gateway }) {
  if (gateway.auth_mode === 'oidc' && gateway.oidc_token === 'valid') {
    return <GatewayLogoutButton gateway={gateway} />
  }
  return <GatewayLoginButton gateway={gateway} />
}

/**
 * A dialog around `GatewayLoginButton`. Closing it does not cancel a sign-in
 * that is already running in the other tab.
 */
export function GatewayLoginDialog({
  gateway,
  open,
  onOpenChange,
}: {
  gateway: Gateway
  open: boolean
  onOpenChange: (open: boolean) => void
}) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>Log in to {gateway.name}</DialogTitle>
          <DialogDescription>
            Sign in with the gateway&apos;s identity provider in a new tab. The token is saved where
            the OpenShell CLI keeps it, so the CLI is signed in too.
          </DialogDescription>
        </DialogHeader>
        <GatewayLoginButton gateway={gateway} />
      </DialogContent>
    </Dialog>
  )
}
