import { RouteIcon, TriangleAlertIcon } from 'lucide-react'
import { useEffect, useMemo, useState } from 'react'
import { Link } from 'react-router'

import { ROUTE_ERROR_TEXT, type PermanentKind } from './route-stream'
import { useServiceRoutes } from './use-service-routes'
import { columnsFor } from '@/components/common/columns'
import { DataTable } from '@/components/common/data-table'
import { EmptyState } from '@/components/common/empty-state'
import { Alert, AlertDescription } from '@/components/ui/alert'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import {
  Card,
  CardAction,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import type { DiscoveredServiceRoute } from '@/gen/openshell'
import { formatClock, formatRelative } from '@/lib/format'
import { sandboxHref } from '@/lib/sandbox'
import { cn } from '@/lib/utils'

const col = columnsFor<DiscoveredServiceRoute>()

/** Matches the gateway's 5 s `expires_at` granularity. */
const CLOCK_MS = 5000

/** Stopped kinds shown as a muted notice rather than an alert. */
const NOTICE: ReadonlySet<PermanentKind> = new Set(['unsupported', 'disabled'])

/**
 * Stopped kinds that may clear without a gateway or workspace change: upstream
 * answers FailedPrecondition both when discovery is off and when one route
 * cannot be listed. Retried only on request, so a disabled gateway is not polled.
 */
const RETRY: ReadonlySet<PermanentKind> = new Set(['disabled'])

/**
 * The service routes the gateway reports, kept live over SSE. Endpoints are
 * supervisor TLS endpoints, so hostnames and endpoints are plain text, never
 * links.
 */
export function RoutesSection({ gw, ws }: { gw: string; ws: string }) {
  const { routes, loaded, status, stopped, updatedAt, retry } = useServiceRoutes(gw, ws)
  const hasExpiry = routes.some((r) => r.expires_at)

  // One clock for "(expired)" and "Last updated"; it ticks even while live.
  const [now, setNow] = useState(() => Date.now())
  const needClock = hasExpiry || (status !== 'live' && status !== 'stopped')
  useEffect(() => {
    if (!needClock) return
    const tick = () => setNow(Date.now())
    // Catch up at once when the clock (re)starts, then every CLOCK_MS.
    const first = setTimeout(tick, 0)
    const id = setInterval(tick, CLOCK_MS)
    return () => {
      clearTimeout(first)
      clearInterval(id)
    }
  }, [needClock])

  const columns = useMemo(
    () => [
      col.accessor((r) => r.workspace ?? '', { id: 'workspace', header: 'Workspace' }),
      col.accessor((r) => r.sandbox ?? '', {
        id: 'sandbox',
        header: 'Sandbox',
        cell: ({ row, getValue }) => (
          <Link
            className="hover:underline"
            to={sandboxHref({ workspace: row.original.workspace ?? '', name: getValue() })}
          >
            {getValue()}
          </Link>
        ),
      }),
      col.accessor((r) => r.name ?? '', {
        id: 'name',
        header: 'Name',
        cell: ({ getValue }) =>
          getValue() || <span className="text-muted-foreground">(unnamed)</span>,
      }),
      col.accessor((r) => r.hostname ?? '', { id: 'hostname', header: 'Hostname' }),
      col.accessor((r) => (r.endpoint?.host ? `${r.endpoint.host}:${r.endpoint.port ?? ''}` : ''), {
        id: 'endpoint',
        header: 'Endpoint',
        cell: ({ getValue }) => <code>{getValue()}</code>,
      }),
      ...(hasExpiry
        ? [
            col.accessor((r) => r.expires_at ?? '', {
              id: 'expires',
              header: () => (
                <span title="Refresh hint from the gateway, not the route's lifetime">
                  Fresh until
                </span>
              ),
              cell: ({ getValue }) => {
                const at = getValue()
                if (!at) return null
                const expired = new Date(at).getTime() < now
                return (
                  <span
                    className={cn(expired && 'text-muted-foreground')}
                    title="Refresh hint from the gateway, not the route's lifetime"
                  >
                    {formatClock(at)}
                    {expired && <span className="ml-1">(expired)</span>}
                  </span>
                )
              },
            }),
          ]
        : []),
    ],
    [hasExpiry, now],
  )

  const stale = status === 'stale'

  return (
    <Card className="gap-0 py-0" data-stale={stale ? 'true' : undefined}>
      <CardHeader className="border-b py-3">
        <CardTitle role="heading" aria-level={2}>
          Routes
        </CardTitle>
        <CardDescription>
          Routes the gateway reports as installed by sandbox supervisors. Endpoints are supervisor
          TLS endpoints, not browser URLs, and a listed route does not mean the service is healthy.
        </CardDescription>
        <CardAction>
          {status === 'live' ? (
            <Badge variant="secondary">Live</Badge>
          ) : updatedAt !== undefined ? (
            <span className="text-xs text-muted-foreground">
              Last updated {formatRelative(new Date(updatedAt).toISOString(), now)}
            </span>
          ) : null}
        </CardAction>
      </CardHeader>
      {status === 'stopped' && stopped ? (
        <CardContent className="py-4">
          {NOTICE.has(stopped) ? (
            <div className="flex items-center justify-between gap-4">
              <p className="text-sm text-muted-foreground">{ROUTE_ERROR_TEXT[stopped]}</p>
              {RETRY.has(stopped) && (
                <Button variant="outline" size="sm" onClick={retry}>
                  Retry
                </Button>
              )}
            </div>
          ) : (
            <Alert variant="destructive">
              <TriangleAlertIcon />
              <AlertDescription>{ROUTE_ERROR_TEXT[stopped]}</AlertDescription>
            </Alert>
          )}
        </CardContent>
      ) : (
        <>
          {stale && (
            <div
              role="status"
              className="flex items-center gap-2 border-b px-4 py-2 text-sm text-amber-700 dark:text-amber-400"
            >
              <TriangleAlertIcon className="size-4" />
              Disconnected, data may be stale. Reconnecting…
            </div>
          )}
          {loaded ? (
            routes.length ? (
              <div className={cn(stale && 'opacity-60')}>
                <DataTable
                  data={routes}
                  columns={columns}
                  getRowId={(r) => `${r.workspace}/${r.sandbox}/${r.name ?? ''}`}
                />
              </div>
            ) : (
              <EmptyState
                icon={<RouteIcon />}
                title="No routes"
                description="No sandbox supervisor has reported an installed route."
              />
            )
          ) : status === 'connecting' ? (
            <div className="space-y-2 p-4" aria-label="Loading routes">
              <Skeleton className="h-8 w-full" />
              <Skeleton className="h-8 w-full" />
            </div>
          ) : null}
        </>
      )}
    </Card>
  )
}
