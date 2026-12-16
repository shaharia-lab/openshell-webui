import { useState } from 'react'

import { useSecret } from '@/api/queries'
import type * as pb from '@/gen/openshell'

export interface FetchedSecret {
  secret: pb.Secret
  /** `resource_version` as read when the dialog opened. */
  version: string
}

/**
 * The secret as fetched after the dialog mounted (never older cached data),
 * captured once: later refetches do not change the version an edit expects.
 */
export function useFetchedVersion(gw: string, ws: string, name: string) {
  const q = useSecret(gw, ws, name)
  const [base, setBase] = useState<FetchedSecret | null>(null)
  if (!base && q.isFetchedAfterMount && q.status === 'success' && q.data.secret) {
    setBase({ secret: q.data.secret, version: q.data.secret.metadata?.resource_version ?? '0' })
  }
  return { base, error: base ? null : q.isFetchedAfterMount ? q.error : null }
}
