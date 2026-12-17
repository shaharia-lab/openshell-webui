import { Link } from 'react-router'

import { describeTarget, localUrl, sshCommand } from './target'
import { useStopForward } from '@/api/mutations'
import type { ForwardInfo } from '@/api/types'
import { CopyButton } from '@/components/common/copy-button'
import { StatusBadge } from '@/components/common/status-badge'
import { WriteButton } from '@/components/common/write-button'
import { Item, ItemActions, ItemContent, ItemDescription, ItemTitle } from '@/components/ui/item'
import { useScope } from '@/hooks/use-scope'
import { sandboxHref } from '@/lib/sandbox'

/**
 * One port forward: target, local address, connections, last error and Stop
 * or Remove. An SSH port also shows its `ssh` command and, when given, the
 * sandbox's host key fingerprint.
 */
export function ForwardItem({
  forward: f,
  showSandbox,
  hostKeyFingerprint,
}: {
  forward: ForwardInfo
  showSandbox?: boolean
  hostKeyFingerprint?: string
}) {
  const { gw, ws } = useScope()
  const stop = useStopForward()
  const url = localUrl(f)
  const ended = !!f.ended_at
  const action = ended ? 'Remove' : 'Stop'
  const ssh = f.target.kind === 'ssh' && !ended ? sshCommand(f) : null

  return (
    <Item variant="outline" size="sm">
      <ItemContent className="min-w-0">
        <ItemTitle className="flex-wrap">
          {showSandbox &&
            (f.gw === gw ? (
              <Link
                className="underline-offset-4 hover:underline"
                to={sandboxHref({ workspace: f.workspace, name: f.sandbox })}
              >
                {f.sandbox}
              </Link>
            ) : (
              <span>{f.sandbox}</span>
            ))}
          <span className="font-mono font-normal text-muted-foreground">
            {describeTarget(f.target)}
          </span>
          {ended && <StatusBadge tone="danger">Ended</StatusBadge>}
        </ItemTitle>
        <ItemDescription className="line-clamp-none">
          <span className="flex flex-wrap items-center gap-1">
            {url ? (
              <a
                href={url}
                target="_blank"
                rel="noreferrer"
                className="font-mono underline underline-offset-4"
              >
                {f.local_addr}
              </a>
            ) : (
              <span className="font-mono">{f.local_addr}</span>
            )}
            {url && <CopyButton value={f.local_addr} label="Copy local address" />}
            {!ended && (
              <span>
                · {f.connections} {f.connections === 1 ? 'connection' : 'connections'}
              </span>
            )}
          </span>
          {ssh && (
            <span className="flex flex-wrap items-center gap-1">
              <code className="font-mono">{ssh}</code>
              <CopyButton value={ssh} label="Copy SSH command" />
            </span>
          )}
          {ssh && hostKeyFingerprint && (
            <span className="block text-xs">
              <span className="flex flex-wrap items-center gap-1">
                <span>Host key:</span>
                <code className="font-mono break-all">{hostKeyFingerprint}</code>
                <CopyButton value={hostKeyFingerprint} label="Copy host key" />
              </span>
              <span className="block text-muted-foreground">
                Your first connection asks you to trust this key. Check that the fingerprint
                matches.
              </span>
            </span>
          )}
          {showSandbox && (f.gw !== gw || f.workspace !== ws) && (
            <span className="block text-xs">
              {f.gw} / {f.workspace}
            </span>
          )}
          {f.last_error && (
            <span className="block text-xs text-muted-foreground">{f.last_error}</span>
          )}
        </ItemDescription>
      </ItemContent>
      <ItemActions>
        <WriteButton
          size="sm"
          variant="outline"
          aria-label={`${action} forward ${f.local_addr}`}
          disabled={stop.isPending}
          onClick={() => stop.mutate(f.id)}
        >
          {action}
        </WriteButton>
      </ItemActions>
    </Item>
  )
}
