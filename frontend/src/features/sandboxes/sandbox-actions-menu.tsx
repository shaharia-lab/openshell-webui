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
  const [resuming, setResuming] = useState(false)
  const suspendUnsupported = useUnsupported(gw, 'suspend')
  const resumeUnsupported = useUnsupported(gw, 'resume')
  const updateUnsupported = useUnsupported(gw, 'update')
  const [editing, setEditing] = useState(false)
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
                onClick={() => setResuming(true)}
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
                onClick={() => setEditing(true)}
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
      <ResumeSandboxDialog gw={gw} sandboxRef={ref} open={resuming} onOpenChange={setResuming} />
      {editing && <EditSandboxDialog gw={gw} sandbox={sandbox} open onOpenChange={setEditing} />}
    </>
  )
}
