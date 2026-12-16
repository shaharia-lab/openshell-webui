import type { QueryClient } from '@tanstack/react-query'

import type { RpcRequest } from '@/api/rpc'
import { submitValueSafe } from '@/api/value-safe'

export interface CreateSecretInput {
  name: string
  description: string
  /** Built with `rowsToMap`. */
  labels: Record<string, string>
  refresh: { allowedEndpoints: string[] } | 'reveal-only'
  value: string
}

export interface ReplaceValueInput {
  name: string
  expectedResourceVersion: string
  value: string
}

/** Creates a secret without keeping the value anywhere; the response is discarded. */
export async function createSecret(
  qc: QueryClient,
  gw: string,
  ws: string,
  input: CreateSecretInput,
): Promise<void> {
  const body: RpcRequest<'CreateSecret'> = { name: input.name, value: input.value }
  if (input.description) body.description = input.description
  if (Object.keys(input.labels).length) body.labels = input.labels
  if (input.refresh !== 'reveal-only')
    body.refresh_use = { allowed_endpoints: input.refresh.allowedEndpoints }
  await submitValueSafe(qc, gw, ws, 'CreateSecret', body)
}

/** Replaces only the value, guarded by the version read when the dialog opened. */
export async function replaceSecretValue(
  qc: QueryClient,
  gw: string,
  ws: string,
  input: ReplaceValueInput,
): Promise<void> {
  await submitValueSafe(qc, gw, ws, 'UpdateSecret', {
    name: input.name,
    value: input.value,
    expected_resource_version: input.expectedResourceVersion,
  })
}
