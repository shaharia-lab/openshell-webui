import { FilePenLineIcon, KeySquareIcon, LockKeyholeIcon, PlusIcon, Trash2Icon } from 'lucide-react'
import { useMemo, useState } from 'react'

import { CreateSecretDialog } from './create-secret-dialog'
import { EditSecretDialog } from './edit-secret-dialog'
import { secretErrorMessage } from './errors'
import { ReplaceValueDialog } from './replace-value-dialog'
import { allowedEndpoints, secretLabelChips } from './summary'
import { api } from '@/api/client'
import { isPermissionDenied, isUnimplemented } from '@/api/errors'
import { useRpc } from '@/api/mutations'
import { useSecrets } from '@/api/queries'
import { Chips } from '@/components/common/chips'
import { columnsFor } from '@/components/common/columns'
import { useConfirm } from '@/components/common/confirm-context'
import { DataTable } from '@/components/common/data-table'
import { EmptyState } from '@/components/common/empty-state'
import { ErrorAlert } from '@/components/common/error-alert'
import { JsonView } from '@/components/common/json-view'
import { PageHeader } from '@/components/common/page'
import { LoadingRows } from '@/components/common/query-view'
import { RelativeTime } from '@/components/common/relative-time'
import { SearchInput } from '@/components/common/search-input'
import { WriteButton } from '@/components/common/write-button'
import { Badge } from '@/components/ui/badge'
import { Card } from '@/components/ui/card'
import type { Secret, SecretResponse } from '@/gen/openshell'
import { useDocumentTitle } from '@/hooks/use-document-title'
import { useScope } from '@/hooks/use-scope'

const col = columnsFor<Secret>()

const hostOf = (url: string) => {
  try {
    return new URL(url).host || url
  } catch {
    return url
  }
}

function Endpoints({ secret }: { secret: Secret }) {
  const urls = allowedEndpoints(secret)
  if (!urls.length) return <Badge variant="outline">Reveal-only</Badge>
  return (
    <div className="flex min-w-0 flex-wrap gap-1">
      {urls.map((u) => (
        <code
          key={u}
          title={u}
          className="max-w-[18rem] truncate rounded-md border bg-muted/60 px-1.5 py-0.5 font-mono text-[11px] leading-4"
        >
          {hostOf(u)}
        </code>
      ))}
    </div>
  )
}

export default function SecretsPage() {
  useDocumentTitle('Secrets')
  const { gw, ws, allWorkspaces } = useScope()
  const scope = `${gw}/${ws}`
  // The scope the create dialog was opened in: a switch closes it.
  const [creatingIn, setCreatingIn] = useState<string | null>(null)
  const setCreating = (open: boolean) => setCreatingIn(open ? scope : null)

  return (
    <div className="space-y-6">
      <PageHeader
        title="Secrets"
        description="Write-only workspace values that provider refresh can use as material. Values are never shown."
        actions={
          <WriteButton
            onClick={() => setCreating(true)}
            disabledReason={allWorkspaces ? 'Pick one workspace to create a secret in.' : undefined}
          >
            <PlusIcon /> New secret
          </WriteButton>
        }
      />
      {allWorkspaces ? (
        <Card>
          <EmptyState
            icon={<LockKeyholeIcon />}
            title="Pick a workspace"
            description="Secrets belong to one workspace. Pick a workspace in the top bar to see its secrets."
          />
        </Card>
      ) : (
        // Keyed by scope: a gateway or workspace switch unmounts every dialog.
        <SecretsBody
          key={scope}
          gw={gw}
          ws={ws}
          creating={creatingIn === scope}
          setCreating={setCreating}
        />
      )}
    </div>
  )
}

function SecretsBody({
  gw,
  ws,
  creating,
  setCreating,
}: {
  gw: string
  ws: string
  creating: boolean
  setCreating: (open: boolean) => void
}) {
  const secrets = useSecrets(gw, ws)
  const refetchList = secrets.refetch
  const confirm = useConfirm()
  const [filter, setFilter] = useState('')
  const [editing, setEditing] = useState<string | null>(null)
  const [replacing, setReplacing] = useState<string | null>(null)
  const { mutateAsync: deleteSecret } = useRpc(gw, 'DeleteSecret', {
    toastErrors: false,
    success: (_, v) => `Secret ${v.body.name} deleted.`,
  })

  const columns = useMemo(
    () => [
      col.accessor((s) => s.metadata?.name ?? '', {
        id: 'name',
        header: 'Name',
        cell: ({ getValue }) => <span className="font-medium">{getValue()}</span>,
      }),
      col.accessor((s) => s.description ?? '', {
        id: 'description',
        header: 'Description',
        cell: ({ getValue }) =>
          getValue() ? (
            <span className="block max-w-[20rem] truncate" title={getValue()}>
              {getValue()}
            </span>
          ) : (
            <span className="text-muted-foreground">—</span>
          ),
        meta: { className: 'hidden @lg/table:table-cell' },
      }),
      col.accessor((s) => secretLabelChips(s).join(' '), {
        id: 'labels',
        header: 'Labels',
        cell: ({ row }) => <Chips items={secretLabelChips(row.original)} limit={3} />,
        meta: { className: 'hidden @3xl/table:table-cell' },
      }),
      col.accessor((s) => allowedEndpoints(s).join(' '), {
        id: 'endpoints',
        header: 'Allowed refresh endpoints',
        cell: ({ row }) => <Endpoints secret={row.original} />,
      }),
      col.accessor((s) => s.value_update_time ?? '', {
        id: 'updated',
        header: 'Value updated',
        sortFn: 'datetime',
        cell: ({ getValue }) => <RelativeTime iso={getValue()} />,
        meta: { className: 'hidden @xl/table:table-cell' },
      }),
      col.display({
        id: 'actions',
        header: () => <span className="sr-only">Actions</span>,
        meta: { className: 'w-28 text-right' },
        cell: ({ row }) => {
          const name = row.original.metadata?.name ?? ''
          // The identity the user saw: DeleteSecret has no version precondition.
          const listedId = row.original.metadata?.id ?? ''
          const listedVersion = row.original.metadata?.resource_version ?? ''
          return (
            <div className="flex justify-end gap-1">
              <WriteButton
                size="icon-sm"
                variant="ghost"
                aria-label={`Edit details of ${name}`}
                onClick={() => setEditing(name)}
              >
                <FilePenLineIcon />
              </WriteButton>
              <WriteButton
                size="icon-sm"
                variant="ghost"
                aria-label={`Replace value of ${name}`}
                onClick={() => setReplacing(name)}
              >
                <KeySquareIcon />
              </WriteButton>
              <WriteButton
                size="icon-sm"
                variant="ghost"
                aria-label={`Delete secret ${name}`}
                onClick={() =>
                  confirm({
                    title: `Delete secret ${name}?`,
                    description: 'The secret and its value are deleted. This cannot be undone.',
                    confirmLabel: 'Delete secret',
                    destructive: true,
                    onConfirm: async () => {
                      // Fresh metadata read (never the value) right before deleting:
                      // refuse if the secret was changed or recreated since listing.
                      // Narrows the race; a change between this read and the delete
                      // is still possible.
                      let current: SecretResponse
                      try {
                        current = await api.get<SecretResponse>(
                          gw,
                          `secrets/${encodeURIComponent(name)}`,
                          { workspace: ws },
                        )
                      } catch (e) {
                        throw new Error(secretErrorMessage(e), { cause: e })
                      }
                      const meta = current.secret?.metadata
                      if (
                        (meta?.id ?? '') !== listedId ||
                        (meta?.resource_version ?? '') !== listedVersion
                      ) {
                        void refetchList()
                        throw new Error(
                          'This secret was changed or recreated since the list was loaded. Check it and delete again.',
                        )
                      }
                      try {
                        await deleteSecret({ ws, body: { name } })
                      } catch (e) {
                        // Fixed text only: never the error's own message.
                        throw new Error(secretErrorMessage(e), { cause: e })
                      }
                    },
                  })
                }
              >
                <Trash2Icon />
              </WriteButton>
            </div>
          )
        },
      }),
    ],
    [confirm, deleteSecret, gw, ws, refetchList],
  )

  // Permanent errors come before cached data: after a refetch fails with one,
  // TanStack keeps the old list, which must not stay visible or writable.
  const unsupported = isUnimplemented(secrets.error)
  const denied = isPermissionDenied(secrets.error)
  const lost = unsupported || denied
  let body: React.ReactNode
  if (unsupported) {
    body = (
      <Card>
        <EmptyState
          icon={<LockKeyholeIcon />}
          title="Not supported"
          description="Workspace secrets are not supported by this gateway."
        />
      </Card>
    )
  } else if (denied) {
    body = (
      <Card>
        <EmptyState
          icon={<LockKeyholeIcon />}
          title="No access"
          description="You don't have access to workspace secrets in this workspace."
        />
      </Card>
    )
  } else if (secrets.data === undefined && secrets.error) {
    body = (
      <ErrorAlert
        error={secretErrorMessage(secrets.error)}
        title="Could not load secrets"
        onRetry={() => void secrets.refetch()}
      />
    )
  } else if (secrets.data === undefined) {
    body = <LoadingRows />
  } else if (secrets.data.secrets?.length) {
    body = (
      <>
        <Card className="gap-0 py-0">
          <div className="border-b p-3">
            <SearchInput value={filter} onChange={setFilter} placeholder="Filter secrets" />
          </div>
          <DataTable
            data={secrets.data.secrets}
            columns={columns}
            filter={filter}
            getRowId={(s) => s.metadata?.id || s.metadata?.name || ''}
          />
        </Card>
        <JsonView value={secrets.data.secrets} label="Secrets as JSON" />
      </>
    )
  } else {
    body = (
      <Card>
        <EmptyState
          icon={<LockKeyholeIcon />}
          title="No secrets"
          description="Store OAuth client secrets or private keys once; provider refresh can then use them without the WebUI ever showing them."
          action={
            <WriteButton onClick={() => setCreating(true)}>
              <PlusIcon /> Create a secret
            </WriteButton>
          }
        />
      </Card>
    )
  }

  return (
    <>
      {body}
      {/* Access lost (or support gone): every dialog closes. A permanent error
          is only left by a scope change, which remounts this body. */}
      <CreateSecretDialog gw={gw} ws={ws} open={creating && !lost} onOpenChange={setCreating} />
      <EditSecretDialog
        gw={gw}
        ws={ws}
        name={lost ? null : editing}
        onOpenChange={() => setEditing(null)}
      />
      <ReplaceValueDialog
        gw={gw}
        ws={ws}
        name={lost ? null : replacing}
        onOpenChange={() => setReplacing(null)}
      />
    </>
  )
}
