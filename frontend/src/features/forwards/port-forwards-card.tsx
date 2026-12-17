import { PlusIcon } from 'lucide-react'
import { useState } from 'react'

import { ForwardItem } from './forward-item'
import { SshPortButton } from './ssh-port-button'
import { StartForwardDialog } from './start-forward-dialog'
import { useForwards } from '@/api/queries'
import { Section } from '@/components/common/page'
import { QueryView } from '@/components/common/query-view'
import { WriteButton } from '@/components/common/write-button'
import { ItemGroup } from '@/components/ui/item'

/** The port forwards of one sandbox, on its Overview tab. */
export function PortForwardsCard({
  gw,
  sandbox,
  workspace,
  hostKeyFingerprint = '',
}: {
  gw: string
  sandbox: string
  workspace: string
  /** The sandbox's published SSH host key; empty when the gateway publishes none. */
  hostKeyFingerprint?: string
}) {
  const forwards = useForwards()
  const [starting, setStarting] = useState(false)

  return (
    <Section
      title="Port forwards"
      description="Local ports on the WebUI's machine that reach a port inside this sandbox."
      actions={
        <div className="flex gap-2" data-slot="forward-actions">
          <WriteButton size="sm" variant="outline" onClick={() => setStarting(true)}>
            <PlusIcon /> Forward port
          </WriteButton>
          <SshPortButton
            gw={gw}
            workspace={workspace}
            sandbox={sandbox}
            hostKeyFingerprint={hostKeyFingerprint}
          />
        </div>
      }
    >
      <QueryView query={forwards}>
        {(data) => {
          const mine = data.filter(
            (f) => f.gw === gw && f.workspace === workspace && f.sandbox === sandbox,
          )
          if (!mine.length)
            return <p className="text-sm text-muted-foreground">No port forwards.</p>
          return (
            <ItemGroup className="gap-2">
              {mine.map((f) => (
                <ForwardItem key={f.id} forward={f} hostKeyFingerprint={hostKeyFingerprint} />
              ))}
            </ItemGroup>
          )
        }}
      </QueryView>
      <StartForwardDialog
        gw={gw}
        workspace={workspace}
        sandbox={sandbox}
        open={starting}
        onOpenChange={setStarting}
      />
    </Section>
  )
}
