import { ExternalLinkIcon } from 'lucide-react'

import { isWebUrl, serviceAddresses } from './addresses'
import { CopyButton } from '@/components/common/copy-button'
import type { ServiceEndpointResponse } from '@/gen/openshell'

/**
 * A service address exactly as the gateway returned it. Only http(s) URLs
 * become links; anything else (e.g. `javascript:`) is plain text.
 */
export function ServiceUrl({ url }: { url?: string }) {
  if (!url) return <span className="text-muted-foreground">—</span>
  return (
    <span className="inline-flex max-w-full items-center gap-1">
      {isWebUrl(url) ? (
        <a
          href={url}
          target="_blank"
          rel="noopener noreferrer"
          className="inline-flex min-w-0 items-center gap-1 font-mono text-xs break-all hover:underline"
        >
          {url}
          <ExternalLinkIcon className="size-3 shrink-0" />
        </a>
      ) : (
        <span className="min-w-0 font-mono text-xs break-all">{url}</span>
      )}
      <CopyButton value={url} label="Copy URL" />
    </span>
  )
}

/** Every address of a service, labelled when there is more than one. */
export function ServiceUrls({ service }: { service: ServiceEndpointResponse }) {
  const addresses = serviceAddresses(service)
  if (addresses.length === 0) return <ServiceUrl />
  if (addresses.length === 1) return <ServiceUrl url={addresses[0].url} />
  return (
    <span className="flex flex-col gap-0.5">
      {addresses.map((a) => (
        <span key={a.label} className="inline-flex max-w-full items-center gap-1.5">
          <span className="shrink-0 text-xs text-muted-foreground">{a.label}</span>
          <ServiceUrl url={a.url} />
        </span>
      ))}
    </span>
  )
}
