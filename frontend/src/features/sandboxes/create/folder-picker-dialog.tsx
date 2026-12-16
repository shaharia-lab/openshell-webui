import { FolderIcon, LinkIcon } from 'lucide-react'
import { Fragment, useState } from 'react'

import { errorMessage } from '@/api/errors'
import { useDirs, useMountRoots } from '@/api/queries'
import type { MountRoot } from '@/api/types'
import {
  Breadcrumb,
  BreadcrumbItem,
  BreadcrumbLink,
  BreadcrumbList,
  BreadcrumbPage,
  BreadcrumbSeparator,
} from '@/components/ui/breadcrumb'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Label } from '@/components/ui/label'
import { Spinner } from '@/components/ui/spinner'
import { Switch } from '@/components/ui/switch'
import { cn } from '@/lib/utils'

/** Must match the backend's listing cap. */
const LISTING_CAP = 2000

/** Picks a folder under one of the WebUI's mount roots. */
export function FolderPickerDialog({
  open,
  onOpenChange,
  onSelect,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  onSelect: (path: string) => void
}) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="flex max-h-[min(80dvh,40rem)] flex-col sm:max-w-xl">
        <DialogHeader>
          <DialogTitle>Choose a folder</DialogTitle>
          <DialogDescription>
            Folders on this machine that the WebUI may share into sandboxes.
          </DialogDescription>
        </DialogHeader>
        {/* Mounted only while open, so each opening starts at the roots. */}
        {open && <Browser onSelect={onSelect} />}
      </DialogContent>
    </Dialog>
  )
}

/** The breadcrumb segments from the root to path, each with its own path. */
function crumbs(root: MountRoot, path: string) {
  const rest = path.slice(root.path.length).split('/').filter(Boolean)
  let at = root.path
  return [
    { label: root.label, path: root.path },
    ...rest.map((name) => {
      at = `${at.endsWith('/') ? at : `${at}/`}${name}`
      return { label: name, path: at }
    }),
  ]
}

function Browser({ onSelect }: { onSelect: (path: string) => void }) {
  const roots = useMountRoots()
  const [root, setRoot] = useState<MountRoot | null>(null)
  const [path, setPath] = useState<string | null>(null)
  const [showHidden, setShowHidden] = useState(false)
  const dirs = useDirs(path)

  // Only the listing for the path on screen counts, never one still loading or for another path.
  const current =
    dirs.isSuccess && !dirs.isFetching && !dirs.isPlaceholderData && dirs.data?.path === path
  const open = (r: MountRoot | null, p: string | null) => {
    setRoot(r)
    setPath(p)
  }

  const entries = (current ? dirs.data.entries : []).filter((e) => showHidden || !e.hidden)

  return (
    <>
      <div className="flex items-center gap-3">
        <Breadcrumb className="min-w-0 flex-1">
          <BreadcrumbList>
            <BreadcrumbItem>
              {root ? (
                <BreadcrumbLink render={<button type="button" />} onClick={() => open(null, null)}>
                  Roots
                </BreadcrumbLink>
              ) : (
                <BreadcrumbPage>Roots</BreadcrumbPage>
              )}
            </BreadcrumbItem>
            {root &&
              path &&
              crumbs(root, path).map((c, i, all) => (
                <Fragment key={c.path}>
                  <BreadcrumbSeparator />
                  <BreadcrumbItem>
                    {i === all.length - 1 ? (
                      <BreadcrumbPage className="font-mono text-xs">{c.label}</BreadcrumbPage>
                    ) : (
                      <BreadcrumbLink
                        render={<button type="button" />}
                        className="font-mono text-xs"
                        onClick={() => open(root, c.path)}
                      >
                        {c.label}
                      </BreadcrumbLink>
                    )}
                  </BreadcrumbItem>
                </Fragment>
              ))}
          </BreadcrumbList>
        </Breadcrumb>
        {root && (
          <div className="flex shrink-0 items-center gap-2">
            <Switch id="picker-hidden" checked={showHidden} onCheckedChange={setShowHidden} />
            <Label htmlFor="picker-hidden" className="text-xs">
              Show hidden
            </Label>
          </div>
        )}
      </div>

      <div className="min-h-40 flex-1 overflow-y-auto rounded-md border">
        {!root ? (
          roots.isError ? (
            <p className="p-3 text-sm text-destructive">{errorMessage(roots.error)}</p>
          ) : !roots.data ? (
            <Loading />
          ) : (
            <ul>
              {roots.data.roots.map((r) => (
                <li key={r.path}>
                  <Row name={r.label} hint={r.path} onClick={() => open(r, r.path)} />
                </li>
              ))}
            </ul>
          )
        ) : dirs.isError && !dirs.isFetching ? (
          <p role="alert" className="p-3 text-sm break-words text-destructive">
            {errorMessage(dirs.error)}
          </p>
        ) : !current ? (
          <Loading />
        ) : entries.length ? (
          <ul>
            {entries.map((e) => (
              <li key={e.path}>
                <Row
                  name={e.name}
                  symlink={e.symlink}
                  disabled={e.symlink || !e.readable}
                  hint={
                    e.symlink
                      ? 'symlink, cannot be mounted'
                      : !e.readable
                        ? 'no permission'
                        : undefined
                  }
                  onClick={() => open(root, e.path)}
                />
              </li>
            ))}
          </ul>
        ) : (
          <p className="p-3 text-sm text-muted-foreground">No subfolders.</p>
        )}
      </div>
      {current && dirs.data.truncated && (
        <p className="text-xs text-muted-foreground">
          This folder has more than {LISTING_CAP} subfolders; only {LISTING_CAP} are shown.
        </p>
      )}

      <DialogFooter>
        <DialogClose render={<Button type="button" variant="outline" />}>Cancel</DialogClose>
        <Button
          type="button"
          disabled={!current}
          onClick={() => current && onSelect(dirs.data.path)}
        >
          Select this folder
        </Button>
      </DialogFooter>
    </>
  )
}

function Loading() {
  return (
    <div className="flex items-center gap-2 p-3 text-sm text-muted-foreground">
      <Spinner /> Loading…
    </div>
  )
}

function Row({
  name,
  hint,
  symlink,
  disabled,
  onClick,
}: {
  name: string
  hint?: string
  symlink?: boolean
  disabled?: boolean
  onClick: () => void
}) {
  const Icon = symlink ? LinkIcon : FolderIcon
  return (
    <button
      type="button"
      disabled={disabled}
      onClick={onClick}
      className={cn(
        'flex w-full items-center gap-2 px-3 py-1.5 text-left text-sm hover:bg-muted',
        'disabled:cursor-not-allowed disabled:opacity-50 disabled:hover:bg-transparent',
      )}
    >
      <Icon className="size-4 shrink-0 text-muted-foreground" />
      <span className="truncate font-mono text-xs">{name}</span>
      {hint && <span className="ml-auto truncate text-xs text-muted-foreground">{hint}</span>}
    </button>
  )
}
