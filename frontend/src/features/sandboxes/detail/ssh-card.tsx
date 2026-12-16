import { InfoIcon } from 'lucide-react'

import { useSshConfig } from '@/api/queries'
import { CopyButton } from '@/components/common/copy-button'
import { Section } from '@/components/common/page'
import { QueryView } from '@/components/common/query-view'
import { Alert, AlertDescription } from '@/components/ui/alert'
import type { SandboxRef } from '@/lib/sandbox'

/** The CLI's `openshell sandbox ssh-config <name>` block, ready to copy. */
export function SshCard({ gw, sandboxRef }: { gw: string; sandboxRef: SandboxRef }) {
  const query = useSshConfig(gw, sandboxRef)
  const alias = `openshell-${sandboxRef.name}.${sandboxRef.workspace}`

  return (
    <Section
      title="SSH"
      description={
        <>
          Append this to <code>~/.ssh/config</code>, then run <code>ssh {alias}</code>.
        </>
      }
    >
      <QueryView query={query}>
        {(cfg) => (
          <div className="space-y-3">
            {!cfg.cli_found && (
              <Alert>
                <InfoIcon />
                <AlertDescription className="space-y-2">
                  <p>
                    The openshell CLI is not on the WebUI&apos;s PATH (for example, in the
                    WebUI&apos;s Docker image). This block names <code>openshell</code> and the
                    WebUI&apos;s own config path, which may not match the machine you run ssh on.
                    There, run:
                  </p>
                  <div className="flex items-center gap-1">
                    <code className="font-mono text-xs break-all">{cfg.cli_command}</code>
                    <CopyButton value={cfg.cli_command} label="Copy command" />
                  </div>
                </AlertDescription>
              </Alert>
            )}
            <div className="relative">
              <pre className="overflow-x-auto rounded-md border bg-muted/40 p-3 pr-9 font-mono text-xs">
                {cfg.text}
              </pre>
              <CopyButton
                value={cfg.text}
                label="Copy SSH config"
                className="absolute top-2 right-2"
              />
            </div>
          </div>
        )}
      </QueryView>
    </Section>
  )
}
