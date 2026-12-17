import { useEffectivePolicy, useSandboxPolicy } from '@/api/queries'
import { policyKind, type PolicyKind } from '@/lib/policy'

/**
 * The sandbox's policy kind (see `policyKind`), shared by the policy and
 * proposals tabs; `retry` refetches both policy queries. `confirmYaml`
 * refetches both and resolves true only when the fresh answers still show
 * a YAML policy: call it right before a policy write.
 */
export function usePolicyKind(
  gw: string,
  ws: string,
  name: string,
): { kind: PolicyKind; retry: () => void; confirmYaml: () => Promise<boolean> } {
  const status = useSandboxPolicy(gw, ws, name)
  const effective = useEffectivePolicy(gw, ws, name)
  return {
    kind: policyKind(status, effective),
    retry: () => {
      void status.refetch()
      void effective.refetch()
    },
    confirmYaml: async () => {
      const [s, e] = await Promise.all([status.refetch(), effective.refetch()])
      return policyKind(s, e) === 'yaml'
    },
  }
}
