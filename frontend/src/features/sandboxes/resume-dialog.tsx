import { useState } from 'react'

import { MEMORY_LOSS_WARNING, useSandboxActions, type CheckedRef } from './use-sandbox-actions'
import { DialogForm, FormDialog } from '@/components/common/form-dialog'
import { Alert, AlertDescription } from '@/components/ui/alert'
import { Checkbox } from '@/components/ui/checkbox'
import { Field, FieldDescription, FieldLabel } from '@/components/ui/field'

interface ResumeSandboxDialogProps {
  gw: string
  sandboxRef: CheckedRef
  open: boolean
  onOpenChange: (open: boolean) => void
}

/** Resumes a suspended sandbox, optionally restarting it when its memory cannot be restored. */
export function ResumeSandboxDialog({
  gw,
  sandboxRef,
  open,
  onOpenChange,
}: ResumeSandboxDialogProps) {
  return (
    <FormDialog
      open={open}
      onOpenChange={onOpenChange}
      size="sm"
      title={`Resume ${sandboxRef.name}?`}
      description="Restores the sandbox with the memory it kept when it was suspended."
    >
      <ResumeForm gw={gw} sandboxRef={sandboxRef} onDone={() => onOpenChange(false)} />
    </FormDialog>
  )
}

function ResumeForm({
  gw,
  sandboxRef,
  onDone,
}: {
  gw: string
  sandboxRef: CheckedRef
  onDone: () => void
}) {
  const actions = useSandboxActions(gw)
  const [restart, setRestart] = useState(false)
  const [pending, setPending] = useState(false)
  const [error, setError] = useState<string | null>(null)

  return (
    <DialogForm
      submitLabel="Resume sandbox"
      pending={pending}
      error={error ?? undefined}
      onSubmit={async (e) => {
        e.preventDefault()
        if (pending) return
        setPending(true)
        setError(null)
        try {
          await actions.resume(sandboxRef, restart)
          onDone()
        } catch (err) {
          setError((err as Error).message)
        } finally {
          setPending(false)
        }
      }}
    >
      <Field orientation="horizontal">
        <Checkbox
          id="resume-restart"
          checked={restart}
          onCheckedChange={(on) => setRestart(!!on)}
        />
        <div className="space-y-1">
          <FieldLabel htmlFor="resume-restart">Restart if restore fails</FieldLabel>
          <FieldDescription>
            Boot the sandbox cleanly when its memory cannot be restored.
          </FieldDescription>
        </div>
      </Field>
      {restart && (
        <Alert>
          <AlertDescription>{MEMORY_LOSS_WARNING}</AlertDescription>
        </Alert>
      )}
    </DialogForm>
  )
}
