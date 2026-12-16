import { useState, type ReactNode } from 'react'
import { toast } from 'sonner'

import { Command } from './add-gateway-dialog'
import { removeCommand, selectCommand } from './cli-command'
import { useRemoveGateway, useSetDefaultGateway } from '@/api/gateway-registry'
import { useSession } from '@/api/queries'
import type { Gateway } from '@/api/types'
import { useConfirm } from '@/components/common/confirm-context'
import { FormDialog } from '@/components/common/form-dialog'
import { Button } from '@/components/ui/button'
import { DialogClose, DialogFooter } from '@/components/ui/dialog'

const READ_ONLY_NOTE =
  'The CLI registry is read-only here (for example, in the Docker image). Run this command on the host.'

interface Actions {
  remove: (g: Gateway) => void
  setDefault: (g: Gateway) => void
  /** Render this once: it shows the CLI command when the registry is read-only. */
  dialog: ReactNode
}

/** Remove a gateway's CLI registration or make it the CLI default. */
export function useGatewayActions(): Actions {
  const confirm = useConfirm()
  const session = useSession()
  const removeGateway = useRemoveGateway({ toastErrors: false })
  const setDefaultGateway = useSetDefaultGateway()
  const [command, setCommand] = useState<{ title: string; text: string } | null>(null)
  const registryReadOnly = session.data?.registryWritable === false

  const remove = (g: Gateway) => {
    if (registryReadOnly) {
      setCommand({ title: `Remove gateway "${g.name}"`, text: removeCommand(g.name) })
      return
    }
    confirm({
      title: `Remove gateway "${g.name}"?`,
      description: `This removes its CLI registration and stored sign-in tokens on this machine. mTLS certificates are kept in gateways/${g.name}/mtls/ in the CLI's configuration directory (~/.config/openshell by default). The gateway service keeps running.`,
      destructive: true,
      typeToConfirm: g.name,
      confirmLabel: 'Remove',
      onConfirm: async () => {
        await removeGateway.mutateAsync(g.name)
        toast.success(`Removed gateway "${g.name}"`)
      },
    })
  }

  const setDefault = (g: Gateway) => {
    if (registryReadOnly) {
      setCommand({ title: `Make "${g.name}" the CLI default`, text: selectCommand(g.name) })
      return
    }
    setDefaultGateway.mutate(g.name, {
      onSuccess: (res) =>
        toast.success(`"${g.name}" is now the CLI default`, {
          description: res.env_override
            ? `OPENSHELL_GATEWAY=${res.env_override} overrides the CLI default.`
            : undefined,
        }),
    })
  }

  const dialog = (
    <FormDialog
      open={!!command}
      onOpenChange={(open) => !open && setCommand(null)}
      size="sm"
      title={command?.title}
      description={READ_ONLY_NOTE}
    >
      <div className="p-4">{command && <Command text={command.text} />}</div>
      <DialogFooter className="m-0 rounded-b-xl">
        <DialogClose render={<Button type="button" variant="outline" />}>Close</DialogClose>
      </DialogFooter>
    </FormDialog>
  )

  return { remove, setDefault, dialog }
}
