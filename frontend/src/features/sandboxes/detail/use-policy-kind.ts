import { useEffectivePolicy, useSandboxPolicy } from '@/api/queries'
import { policyKind, type PolicyKind } from '@/lib/policy'

/**
 * The sandbox's policy kind (see `policyKind`), shared by the policy and
 * proposals tabs; `retry` refetches both policy queries.
 */
export function usePolicyKind(
  gw: string,
  ws: string,
  name: string,
): { kind: PolicyKind; retry: () => void } {
  const status = useSandboxPolicy(gw, ws, name)
  const effective = useEffectivePolicy(gw, ws, name)
  return {
    kind: policyKind(status, effective),
    retry: () => {
      void status.refetch()
      void effective.refetch()
    },
  }
}
