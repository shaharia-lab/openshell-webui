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
  const [resuming, setResuming] = useState(false)
  const suspendUnsupported = useUnsupported(gw, 'suspend')
  const resumeUnsupported = useUnsupported(gw, 'resume')
  const updateUnsupported = useUnsupported(gw, 'update')
  const [editing, setEditing] = useState(false)
  const ref = { ...refOf(sandbox), id: sandbox.metadata?.id }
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
            onClick={() => setResuming(true)}
          >
            <PlayIcon /> Resume
          </WriteButton>
          {startButton}
          <ResumeSandboxDialog
            gw={gw}
            sandboxRef={ref}
            open={resuming}
            onOpenChange={setResuming}
          />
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
            onClick={() => setEditing(true)}
          >
            <PencilIcon /> Edit
          </WriteButton>
          {editing && (
            <EditSandboxDialog gw={gw} sandbox={sandbox} open onOpenChange={setEditing} />
          )}
        </>
      ) : (
        stopButton
      )}
    </>
  )
}
