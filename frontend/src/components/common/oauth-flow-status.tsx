import type { JSX } from 'react'

import { ErrorAlert } from './error-alert'
import type { useOAuthFlow } from '@/api/oauth'

const TEXT = {
  starting: 'Waiting for sign-in in the new tab…',
  pending: 'Waiting for sign-in in the new tab…',
  completing: 'Finishing sign-in…',
  succeeded: 'Signed in.',
  expired: 'The sign-in expired. Try again.',
  cancelled: 'The sign-in was cancelled.',
} as const

/** The state of a browser sign-in driven by `useOAuthFlow()`. */
export function OAuthFlowStatus({
  flow,
}: {
  flow: ReturnType<typeof useOAuthFlow>
}): JSX.Element | null {
  if (flow.status === 'idle') return null
  if (flow.status === 'failed') {
    return <ErrorAlert title="Sign-in failed" error={flow.error ?? 'Sign-in failed'} />
  }
  const waiting = flow.status === 'starting' || flow.status === 'pending'
  return (
    <div className="space-y-1 text-sm">
      <p role={waiting ? 'status' : undefined} className="text-muted-foreground">
        {TEXT[flow.status]}
      </p>
      {flow.fallbackUrl && (
        <p>
          The browser blocked the new tab.{' '}
          <a
            href={flow.fallbackUrl}
            target="_blank"
            rel="noopener noreferrer"
            className="underline underline-offset-4"
          >
            Open the sign-in page
          </a>
        </p>
      )}
    </div>
  )
}
