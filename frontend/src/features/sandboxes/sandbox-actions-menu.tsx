import {
  EllipsisIcon,
  PauseIcon,
  PencilIcon,
  PlayIcon,
  ScrollTextIcon,
  SquareIcon,
  SquareTerminalIcon,
  Trash2Icon,
} from 'lucide-react'
import { useState } from 'react'
import { useNavigate } from 'react-router'

import { EditSandboxDialog } from './edit/edit-sandbox-dialog'
import { ResumeSandboxDialog } from './resume-dialog'
import { STARTABLE_PHASES, SUSPEND_DESCRIPTION, useSandboxActions } from './use-sandbox-actions'
import { Button } from '@/components/ui/button'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import type { Sandbox } from '@/gen/openshell'
import { useCanWrite } from '@/hooks/use-scope'
import {
  canEdit,
  canStop,
  hasPendingOperation,
  isReady,
  refOf,
  sandboxHref,
  sandboxPhase,
} from '@/lib/sandbox'
import { UNSUPPORTED_REASON, useUnsupported } from '@/lib/unsupported'

export function SandboxActionsMenu({ gw, sandbox }: { gw: string; sandbox: Sandbox }) {
  const navigate = useNavigate()
  const actions = useSandboxActions(gw)
  const canWrite = useCanWrite()
  const ref = { ...refOf(sandbox), id: sandbox.metadata?.id }
  // Dialogs remember which sandbox they were opened for, so they close (and
  // never act on another sandbox) when this component is given a new one.
  const target = `${gw}/${ref.workspace}/${ref.name}/${ref.id ?? ''}`
  const [open, setOpen] = useState<{ dialog: 'edit' | 'resume'; target: string } | null>(null)
  const editing = open?.dialog === 'edit' && open.target === target
  const resuming = open?.dialog === 'resume' && open.target === target
  const show = (dialog: 'edit' | 'resume') => (on: boolean) =>
    setOpen(on ? { dialog, target } : null)
  const suspendUnsupported = useUnsupported(gw, 'suspend')
  const resumeUnsupported = useUnsupported(gw, 'resume')
  const updateUnsupported = useUnsupported(gw, 'update')
  const phase = sandboxPhase(sandbox)
  // Mirrors SandboxLifecycleButtons: nothing while pending or while an action runs.
  const blocked = !canWrite || hasPendingOperation(sandbox) || actions.busy(ref)

  const startItem = (
    <DropdownMenuItem disabled={blocked} onClick={() => void actions.startChecked(ref)}>
      <PlayIcon /> Start
    </DropdownMenuItem>
  )
  const stopItem = (
    <DropdownMenuItem disabled={blocked || !canStop(sandbox)} onClick={() => actions.stop(ref)}>
      <SquareIcon /> Stop
    </DropdownMenuItem>
  )

  return (
    <>
      <DropdownMenu>
        <DropdownMenuTrigger
          render={<Button variant="ghost" size="icon-sm" aria-label={`Actions for ${ref.name}`} />}
        >
          <EllipsisIcon />
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end" className="min-w-44">
          <DropdownMenuItem
            disabled={!isReady(sandbox) || !canWrite}
            onClick={() => navigate(sandboxHref(ref, 'terminal'))}
          >
            <SquareTerminalIcon /> Open terminal
          </DropdownMenuItem>
          <DropdownMenuItem onClick={() => navigate(sandboxHref(ref, 'logs'))}>
            <ScrollTextIcon /> View logs
          </DropdownMenuItem>
          <DropdownMenuSeparator />
          {phase === 'SANDBOX_PHASE_READY' ? (
            <>
              <DropdownMenuItem
                disabled={blocked || suspendUnsupported}
                title={SUSPEND_DESCRIPTION}
                onClick={() => void actions.suspend(ref)}
              >
                <PauseIcon /> Suspend
              </DropdownMenuItem>
              {stopItem}
            </>
          ) : phase === 'SANDBOX_PHASE_SUSPENDED' ? (
            <>
              <DropdownMenuItem
                disabled={blocked || resumeUnsupported}
                onClick={() => show('resume')(true)}
              >
                <PlayIcon /> Resume
              </DropdownMenuItem>
              {startItem}
            </>
          ) : STARTABLE_PHASES.includes(phase) ? (
            <>
              {startItem}
              <DropdownMenuItem
                disabled={
                  !canWrite || actions.busy(ref, false) || updateUnsupported || !canEdit(sandbox)
                }
                title={updateUnsupported ? UNSUPPORTED_REASON.update : undefined}
                onClick={() => show('edit')(true)}
              >
                <PencilIcon /> Edit
              </DropdownMenuItem>
            </>
          ) : (
            stopItem
          )}
          <DropdownMenuItem
            variant="destructive"
            disabled={!canWrite}
            onClick={() => actions.remove(ref)}
          >
            <Trash2Icon /> Delete
          </DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>
      <ResumeSandboxDialog
        key={target}
        gw={gw}
        sandboxRef={ref}
        open={resuming}
        onOpenChange={show('resume')}
      />
      {editing && (
        <EditSandboxDialog
          key={target}
          gw={gw}
          sandbox={sandbox}
          open
          onOpenChange={show('edit')}
        />
      )}
    </>
  )
}
