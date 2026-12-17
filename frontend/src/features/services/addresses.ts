import type { ServiceEndpointResponse } from '@/gen/openshell'

export interface ServiceAddress {
  label?: 'Application' | 'Gateway'
  url: string
}

/**
 * The addresses to show for an exposed service, in order: the application
 * address, then the gateway address. Identical addresses are shown once as
 * "Gateway" (true whatever the ingress config). An older gateway returns only
 * `url`, shown unlabelled as before.
 */
export function serviceAddresses(
  r: Pick<ServiceEndpointResponse, 'url' | 'application_url' | 'gateway_url'>,
): ServiceAddress[] {
  const app = r.application_url
  const gw = r.gateway_url
  if (!app && !gw) return r.url ? [{ url: r.url }] : []
  if (app && gw && app === gw) return [{ label: 'Gateway', url: gw }]
  const out: ServiceAddress[] = []
  if (app) out.push({ label: 'Application', url: app })
  if (gw) out.push({ label: 'Gateway', url: gw })
  return out
}

/** True when the URL parses and uses http or https, so it is safe as a link. */
export function isWebUrl(url: string): boolean {
  try {
    const { protocol } = new URL(url)
    return protocol === 'http:' || protocol === 'https:'
  } catch {
    return false
  }
}
