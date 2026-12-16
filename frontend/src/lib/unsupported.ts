import { create } from 'zustand'

import type { SandboxRef } from './sandbox'

/**
 * What the WebUI learned is not supported, from `UNIMPLEMENTED` answers. In
 * memory only (never persisted): a reload or a gateway upgrade starts over.
 */
export type LifecycleFeature = 'suspend' | 'resume' | 'update'

export const UNSUPPORTED_REASON: Record<LifecycleFeature, string> = {
  suspend: 'This gateway does not support suspending sandboxes.',
  resume: 'This gateway does not support resuming sandboxes.',
  update: 'This gateway does not support editing sandboxes.',
}

interface UnsupportedState {
  /** `<gateway>\0<feature>` keys. */
  features: ReadonlySet<string>
  /** `<gateway>\0<workspace>\0<name>`: the compute driver cannot change the workload. */
  workloads: ReadonlySet<string>
}

const useStore = create<UnsupportedState>()(() => ({ features: new Set(), workloads: new Set() }))

const featureKey = (gw: string, f: LifecycleFeature) => `${gw}\0${f}`
const workloadKey = (gw: string, ref: SandboxRef) => `${gw}\0${ref.workspace}\0${ref.name}`

export function markUnsupported(gw: string, feature: LifecycleFeature) {
  useStore.setState((s) => ({ features: new Set(s.features).add(featureKey(gw, feature)) }))
}

export const useUnsupported = (gw: string, feature: LifecycleFeature): boolean =>
  useStore((s) => s.features.has(featureKey(gw, feature)))

/** This sandbox's compute driver cannot change its image, command or environment. */
export function markWorkloadUnsupported(gw: string, ref: SandboxRef) {
  useStore.setState((s) => ({ workloads: new Set(s.workloads).add(workloadKey(gw, ref)) }))
}

export const useWorkloadUnsupported = (gw: string, ref: SandboxRef): boolean =>
  useStore((s) => s.workloads.has(workloadKey(gw, ref)))

export function resetUnsupported() {
  useStore.setState({ features: new Set(), workloads: new Set() })
}
