import { useMutation, useQueryClient, type QueryClient } from '@tanstack/react-query'
import { toast } from 'sonner'

import { api } from './client'
import { errorMessage } from './errors'
import { qk } from './queries'
import type { AddGatewayRequest, AddGatewayResponse, SetDefaultGatewayResponse } from './types'

interface Options {
  /**
   * Toast failures. Dialogs turn this off and show the error inline, so the
   * user can fix the input.
   */
  toastErrors?: boolean
}

/** The registry list and the audit log change with every registry write. */
const refresh = (qc: QueryClient) =>
  Promise.all([
    qc.invalidateQueries({ queryKey: qk.gateways }),
    qc.invalidateQueries({ queryKey: ['audit'] }),
  ])

const onError = (toastErrors: boolean, what: string) => (err: Error) => {
  if (toastErrors) toast.error(what, { description: errorMessage(err) })
}

/** Registers a gateway in the OpenShell CLI registry. */
export function useAddGateway({ toastErrors = true }: Options = {}) {
  const qc = useQueryClient()
  return useMutation<AddGatewayResponse, Error, AddGatewayRequest>({
    mutationKey: ['gateway-registry', 'add'],
    mutationFn: api.addGateway,
    onError: onError(toastErrors, 'Adding the gateway failed'),
    onSettled: () => refresh(qc),
  })
}

/** Removes a gateway's CLI registration and forgets everything cached for it. */
export function useRemoveGateway({ toastErrors = true }: Options = {}) {
  const qc = useQueryClient()
  return useMutation<void, Error, string>({
    mutationKey: ['gateway-registry', 'remove'],
    mutationFn: api.removeGateway,
    onSuccess: (_, name) => qc.removeQueries({ queryKey: qk.gw(name) }),
    onError: onError(toastErrors, 'Removing the gateway failed'),
    onSettled: () => refresh(qc),
  })
}

/** Makes a gateway the CLI's active one. */
export function useSetDefaultGateway({ toastErrors = true }: Options = {}) {
  const qc = useQueryClient()
  return useMutation<SetDefaultGatewayResponse, Error, string>({
    mutationKey: ['gateway-registry', 'default'],
    mutationFn: api.setDefaultGateway,
    onError: onError(toastErrors, 'Setting the CLI default failed'),
    onSettled: () => refresh(qc),
  })
}
