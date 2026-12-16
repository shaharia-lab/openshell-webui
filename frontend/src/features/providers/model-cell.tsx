import { RefreshCwIcon } from 'lucide-react'

import { useProviderModels, useSession } from '@/api/queries'
import { ALL_WORKSPACES, type ModelInfo } from '@/api/types'
import { Button } from '@/components/ui/button'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { Spinner } from '@/components/ui/spinner'
import type { Provider } from '@/gen/datamodel'
import { cn } from '@/lib/utils'

const UNKNOWN_TIP = "this server doesn't report which model is active"
const REFRESH_TIP = 'Refresh models (may show results up to 5 s old)'

/**
 * The Model column of the Providers page: the models a local inference
 * endpoint serves and their reported status, else the provider's configured
 * `model` value. Each row is looked up in its own workspace.
 */
export function ModelCell({ gw, ws, provider }: { gw: string; ws: string; provider: Provider }) {
  const session = useSession()
  const name = provider.metadata?.name ?? ''
  const discovery = session.data?.model_discovery === true
  const rowWs = provider.metadata?.workspace || ws
  // Same condition as useProviderModels' `enabled`: a row it cannot look up
  // shows the configured value instead of waiting forever.
  const lookup = discovery && !!name && !!rowWs && rowWs !== ALL_WORKSPACES
  const query = useProviderModels(gw, rowWs, name, { enabled: discovery })
  const result = query.data

  if (!lookup || result?.source === 'unsupported') return <Configured provider={provider} />

  const refresh = (
    <Button
      variant="ghost"
      size="icon-xs"
      aria-label={`Refresh models of ${name}`}
      title={REFRESH_TIP}
      disabled={query.isFetching}
      onClick={() => void query.refetch()}
    >
      <RefreshCwIcon className={cn(query.isFetching && 'animate-spin')} />
    </Button>
  )

  // A failed lookup (timeout, gateway error) may be transient: keep the
  // configured value but let the user ask again.
  if (query.isError)
    return (
      <div className="flex min-w-0 items-center gap-1.5">
        <Configured provider={provider} />
        {refresh}
      </div>
    )
  if (!result) return <span className="text-muted-foreground">…</span>

  let content
  if (result.source === 'unreachable') {
    content = (
      <span className="text-muted-foreground" title={result.reason}>
        endpoint unreachable
      </span>
    )
  } else if (result.models.length === 0) {
    content = <span className="text-muted-foreground">no models served</span>
  } else {
    const primary = result.models.find((m) => m.status === 'loaded') ?? result.models[0]
    const rest = result.models.length - 1
    content = (
      <>
        <ModelLine model={primary} />
        {rest > 0 && (
          <DropdownMenu>
            <DropdownMenuTrigger
              render={
                <Button
                  variant="outline"
                  size="xs"
                  className="h-5 px-1.5 text-xs"
                  aria-label={`+${rest}: all models of ${name}`}
                />
              }
            >
              +{rest}
            </DropdownMenuTrigger>
            <DropdownMenuContent align="start" className="min-w-56">
              {result.models.map((m, i) => (
                <DropdownMenuItem key={i}>
                  <ModelLine model={m} />
                </DropdownMenuItem>
              ))}
            </DropdownMenuContent>
          </DropdownMenu>
        )}
      </>
    )
  }
  return (
    <div className="flex min-w-0 items-center gap-1.5">
      {content}
      {refresh}
    </div>
  )
}

/** The provider's `model` config value, a label only: OpenShell does not select a model. */
function Configured({ provider }: { provider: Provider }) {
  const model = provider.config?.model
  return model ? (
    <span className="text-muted-foreground">{`${model} (configured)`}</span>
  ) : (
    <span className="text-muted-foreground">—</span>
  )
}

/** The id after the last `/`, e.g. `org/model:Q4` shows as `model:Q4`. */
const shortName = (id: string) => id.slice(id.lastIndexOf('/') + 1) || id

function ModelLine({ model }: { model: ModelInfo }) {
  const ctx = model.context && model.context >= 1024 ? Math.round(model.context / 1024) : 0
  return (
    <span className="flex min-w-0 items-center gap-1.5">
      <StatusIndicator status={model.status} />
      <span
        className="truncate"
        title={model.status === 'unknown' ? `${model.id}\n${UNKNOWN_TIP}` : model.id}
      >
        {shortName(model.id)}
      </span>
      {ctx > 0 && (
        <>
          <span aria-hidden className="text-muted-foreground">
            ·
          </span>
          <span className="whitespace-nowrap text-muted-foreground">{`${ctx}k ctx`}</span>
        </>
      )}
    </span>
  )
}

function StatusIndicator({ status }: { status: ModelInfo['status'] }) {
  switch (status) {
    case 'loaded':
      return (
        <span
          role="img"
          aria-label="loaded"
          title="loaded"
          className="size-2 shrink-0 rounded-full bg-emerald-500"
        />
      )
    case 'loading':
      return <Spinner aria-label="loading" className="size-3 shrink-0" />
    case 'unloaded':
      return (
        <span
          role="img"
          aria-label="unloaded"
          title="unloaded"
          className="size-2 shrink-0 rounded-full bg-muted-foreground/40"
        />
      )
    default:
      return null
  }
}
