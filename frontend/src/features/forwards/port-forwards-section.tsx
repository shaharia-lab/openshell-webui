import { ForwardItem } from './forward-item'
import { useForwards } from '@/api/queries'
import { Section } from '@/components/common/page'
import { QueryView } from '@/components/common/query-view'
import { ItemGroup } from '@/components/ui/item'

/** Every port forward of this WebUI, on the Services page. Hidden while there are none. */
export function PortForwardsSection() {
  const forwards = useForwards()
  if (forwards.isPending || (forwards.data && !forwards.data.length)) return null

  return (
    <Section
      title="Port forwards"
      description="Forwards to every sandbox, on all gateways. They end when the WebUI stops."
    >
      <QueryView query={forwards}>
        {(data) => (
          <ItemGroup className="gap-2">
            {data.map((f) => (
              <ForwardItem key={f.id} forward={f} showSandbox />
            ))}
          </ItemGroup>
        )}
      </QueryView>
    </Section>
  )
}
