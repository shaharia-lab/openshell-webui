import { TerminalIcon } from 'lucide-react'
import { useState } from 'react'

import { useStartForward } from '@/api/mutations'
import { DialogForm, FormDialog } from '@/components/common/form-dialog'
import { WriteButton } from '@/components/common/write-button'

/** The backend's `texts::NO_FINGERPRINT`, shown before any request is made. */
export const NO_FINGERPRINT =
  'this gateway publishes no SSH host key for the sandbox, so the WebUI cannot verify it; use `openshell sandbox connect` from the CLI'

/**
 * Opens an SSH port for a sandbox after an explicit confirmation: while it is
 * open, any local process can get a shell through it.
 */
export function SshPortButton({
  gw,
  workspace,
  sandbox,
  hostKeyFingerprint,
}: {
  gw: string
  workspace: string
  sandbox: string
  hostKeyFingerprint: string
}) {
  const [open, setOpen] = useState(false)
  return (
    <>
      <WriteButton
        size="sm"
        variant="outline"
        disabledReason={hostKeyFingerprint ? undefined : NO_FINGERPRINT}
        onClick={() => setOpen(true)}
      >
        <TerminalIcon /> Open SSH port
      </WriteButton>
      <FormDialog
        open={open}
        onOpenChange={setOpen}
        size="sm"
        title={`Open an SSH port to ${sandbox}`}
        description="Opens a local port that plain `ssh` and VS Code Remote-SSH can use, as `openshell ssh-proxy` does."
      >
        <SshPortForm
          gw={gw}
          workspace={workspace}
          sandbox={sandbox}
          onDone={() => setOpen(false)}
        />
      </FormDialog>
    </>
  )
}

function SshPortForm({
  gw,
  workspace,
  sandbox,
  onDone,
}: {
  gw: string
  workspace: string
  sandbox: string
  onDone: () => void
}) {
  const start = useStartForward()
  return (
    <DialogForm
      onSubmit={(e) => {
        e.preventDefault()
        start.mutate({ gw, ws: workspace, sandbox, body: { kind: 'ssh' } }, { onSuccess: onDone })
      }}
      submitLabel="Open"
      pending={start.isPending}
      error={start.error}
    >
      <div className="space-y-1 text-sm text-muted-foreground">
        <p>
          While this port is open, any program or user on this computer can open a shell in the
          sandbox through it.
        </p>
        <p>
          This computer is the machine running the WebUI. The port closes when you stop it, when the
          sandbox stops, and when the WebUI exits.
        </p>
      </div>
    </DialogForm>
  )
}
