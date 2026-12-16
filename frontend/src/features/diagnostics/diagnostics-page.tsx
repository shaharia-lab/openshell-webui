import { RefreshCwIcon } from 'lucide-react'

import { useDiagnostics } from '@/api/queries'
import type { GatewayDiagnostics, TokenDiagnostics } from '@/api/types'
import { columnsFor } from '@/components/common/columns'
import { DataTable } from '@/components/common/data-table'
import { KeyValueList } from '@/components/common/key-value-list'
import { PageHeader, Section } from '@/components/common/page'
import { QueryView } from '@/components/common/query-view'
import { RelativeTime } from '@/components/common/relative-time'
import { StatusBadge } from '@/components/common/status-badge'
import { Button } from '@/components/ui/button'
import { Spinner } from '@/components/ui/spinner'
import { useDocumentTitle } from '@/hooks/use-document-title'

function TokenState({ token }: { token: TokenDiagnostics }) {
  switch (token.state) {
    case 'missing':
      return <span>Missing</span>
    case 'unreadable':
      return <span>Token file unreadable</span>
    case 'no_access_token':
      return <span>No access token</span>
    case 'expired':
      return (
        <span className="flex flex-wrap items-center gap-1">
          <StatusBadge tone="danger">Expired</StatusBadge>
          {token.expires_at && <RelativeTime iso={token.expires_at} />}
        </span>
      )
    case 'valid':
      return token.expires_at ? (
        <span>
          Expires <RelativeTime iso={token.expires_at} />
        </span>
      ) : (
        <span>No expiry</span>
      )
  }
}

function TokenCell({ row }: { row: GatewayDiagnostics }) {
  const token = row.oidc_token
  if (!token) return <span className="text-muted-foreground">—</span>
  const hint = token.state !== 'valid' || row.login_prompt_required
  return (
    <div className="space-y-1">
      <TokenState token={token} />
      {hint && (
        <p className="font-mono text-xs text-muted-foreground">
          Run `openshell gateway login {row.name}`
        </p>
      )}
    </div>
  )
}

const col = columnsFor<GatewayDiagnostics>()
const columns = [
  col.accessor('name', {
    header: 'Name',
    cell: ({ getValue }) => <span className="font-medium">{getValue()}</span>,
  }),
  col.accessor('auth_mode', { header: 'Auth mode' }),
  col.accessor('health', {
    header: 'Health',
    cell: ({ row }) =>
      row.original.health === 'ok' ? (
        <StatusBadge tone="success">ok</StatusBadge>
      ) : (
        <span className="flex flex-wrap items-center gap-1">
          <StatusBadge tone="danger">error</StatusBadge>
          <span className="text-sm">{row.original.error}</span>
        </span>
      ),
  }),
  col.accessor((g) => g.latency_ms ?? -1, {
    id: 'latency',
    header: 'Latency',
    cell: ({ row }) =>
      row.original.latency_ms === undefined ? (
        <span className="text-muted-foreground">—</span>
      ) : (
        `${row.original.latency_ms} ms`
      ),
  }),
  col.accessor((g) => g.oidc_token?.state ?? '', {
    id: 'oidc',
    header: 'OIDC token',
    enableSorting: false,
    cell: ({ row }) => <TokenCell row={row.original} />,
    meta: { className: 'whitespace-normal' },
  }),
]

/** The WebUI's `openshell doctor check`, plus each gateway's health and token. */
export default function DiagnosticsPage() {
  useDocumentTitle('Diagnostics')
  const query = useDiagnostics()

  return (
    <div className="space-y-6">
      <PageHeader
        title="Diagnostics"
        description="Docker on this machine, and the health and sign-in state of every registered gateway."
        actions={
          <Button
            variant="outline"
            size="sm"
            onClick={() => void query.refetch()}
            disabled={query.isFetching}
          >
            {query.isFetching ? <Spinner /> : <RefreshCwIcon />} Refresh
          </Button>
        }
      />
      <QueryView query={query}>
        {(d) => (
          <>
            <Section title="Docker">
              <KeyValueList
                items={[
                  {
                    label: 'Docker',
                    value: d.docker.available ? (
                      <span className="flex flex-wrap items-center gap-2">
                        <StatusBadge tone="success">ok</StatusBadge>
                        {d.docker.version && <span>version {d.docker.version}</span>}
                      </span>
                    ) : (
                      <span className="flex flex-wrap items-center gap-2">
                        <StatusBadge tone="danger">error</StatusBadge>
                        <span>{d.docker.error}</span>
                      </span>
                    ),
                  },
                  {
                    label: 'DOCKER_HOST',
                    mono: true,
                    value: d.docker.docker_host ?? (
                      <span className="font-sans text-muted-foreground">
                        (not set, using default socket)
                      </span>
                    ),
                  },
                ]}
              />
            </Section>
            <Section title="Gateways" flush>
              <DataTable
                data={d.gateways}
                columns={columns}
                getRowId={(g) => g.name}
                empty="No gateways are registered."
              />
            </Section>
          </>
        )}
      </QueryView>
    </div>
  )
}
