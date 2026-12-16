import { PlusIcon } from 'lucide-react'
import { useState } from 'react'

import { ForwardItem } from './forward-item'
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
}: {
  gw: string
  sandbox: string
  workspace: string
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
          {/* PR 13: the "Open SSH port" control goes here */}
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
                <ForwardItem key={f.id} forward={f} />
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
