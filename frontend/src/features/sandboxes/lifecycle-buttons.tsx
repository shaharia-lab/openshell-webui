import { ClockIcon, PauseIcon, PencilIcon, PlayIcon, SquareIcon } from 'lucide-react'
import { useState } from 'react'

import { EditSandboxDialog } from './edit/edit-sandbox-dialog'
import { ResumeSandboxDialog } from './resume-dialog'
import {
  BUSY_REASON,
  STARTABLE_PHASES,
  SUSPEND_DESCRIPTION,
  useSandboxActions,
} from './use-sandbox-actions'
import { WriteButton } from '@/components/common/write-button'
import type { Sandbox } from '@/gen/openshell'
import {
  canEdit,
  canStop,
  hasPendingOperation,
  PENDING_OPERATION_REASON,
  refOf,
  sandboxPhase,
} from '@/lib/sandbox'
import { UNSUPPORTED_REASON, useUnsupported } from '@/lib/unsupported'

/** Suspend, Resume, Start and Stop for the sandbox detail header. */
export function SandboxLifecycleButtons({ gw, sandbox }: { gw: string; sandbox: Sandbox }) {
  const actions = useSandboxActions(gw)
  const suspendUnsupported = useUnsupported(gw, 'suspend')
  const resumeUnsupported = useUnsupported(gw, 'resume')
  const updateUnsupported = useUnsupported(gw, 'update')
  const ref = { ...refOf(sandbox), id: sandbox.metadata?.id }
  // Dialogs remember which sandbox they were opened for, so they close (and
  // never act on another sandbox) when this component is given a new one.
  const target = `${gw}/${ref.workspace}/${ref.name}/${ref.id ?? ''}`
  const [open, setOpen] = useState<{ dialog: 'edit' | 'resume'; target: string } | null>(null)
  const editing = open?.dialog === 'edit' && open.target === target
  const resuming = open?.dialog === 'resume' && open.target === target
  const show = (dialog: 'edit' | 'resume') => (on: boolean) =>
    setOpen(on ? { dialog, target } : null)
  const phase = sandboxPhase(sandbox)
  const pending = hasPendingOperation(sandbox)
  const busy = actions.busy(ref)
  const blocked = pending ? PENDING_OPERATION_REASON : busy ? BUSY_REASON : undefined

  const startButton = (
    <WriteButton
      variant="outline"
      disabledReason={blocked}
      onClick={() => void actions.startChecked(ref)}
    >
      <PlayIcon /> Start
    </WriteButton>
  )
  const stopButton = (
    <WriteButton
      variant="outline"
      disabledReason={
        blocked ?? (canStop(sandbox) ? undefined : 'Only a running sandbox can be stopped.')
      }
      onClick={() => actions.stop(ref)}
    >
      <SquareIcon /> Stop
    </WriteButton>
  )

  return (
    <>
      {pending && (
        <span role="status" className="flex items-center gap-1 text-sm text-muted-foreground">
          <ClockIcon className="size-4" /> {PENDING_OPERATION_REASON}
        </span>
      )}
      {phase === 'SANDBOX_PHASE_READY' ? (
        <>
          <WriteButton
            variant="outline"
            title={SUSPEND_DESCRIPTION}
            disabledReason={
              (suspendUnsupported ? UNSUPPORTED_REASON.suspend : undefined) ?? blocked
            }
            onClick={() => void actions.suspend(ref)}
          >
            <PauseIcon /> Suspend
          </WriteButton>
          {stopButton}
        </>
      ) : phase === 'SANDBOX_PHASE_SUSPENDED' ? (
        <>
          <WriteButton
            variant="outline"
            disabledReason={(resumeUnsupported ? UNSUPPORTED_REASON.resume : undefined) ?? blocked}
            onClick={() => show('resume')(true)}
          >
            <PlayIcon /> Resume
          </WriteButton>
          {startButton}
        </>
      ) : STARTABLE_PHASES.includes(phase) ? (
        <>
          {startButton}
          <WriteButton
            variant="outline"
            disabledReason={
              (updateUnsupported ? UNSUPPORTED_REASON.update : undefined) ??
              (pending
                ? PENDING_OPERATION_REASON
                : actions.busy(ref, false)
                  ? BUSY_REASON
                  : undefined) ??
              (canEdit(sandbox) ? undefined : 'The sandbox must be stopped to edit it.')
            }
            onClick={() => show('edit')(true)}
          >
            <PencilIcon /> Edit
          </WriteButton>
        </>
      ) : (
        stopButton
      )}
      {/* Outside the phase branches: a phase change must not unmount an open dialog. */}
      <ResumeSandboxDialog
        key={`resume ${target}`}
        gw={gw}
        sandboxRef={ref}
        open={resuming}
        onOpenChange={show('resume')}
      />
      {editing && (
        <EditSandboxDialog
          key={`edit ${target}`}
          gw={gw}
          sandbox={sandbox}
          open
          onOpenChange={show('edit')}
        />
      )}
    </>
  )
}
