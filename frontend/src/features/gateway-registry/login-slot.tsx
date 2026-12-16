import type { ReactNode } from 'react'

import type { Gateway } from '@/api/types'

/**
 * The "Log in" action offered after an OIDC gateway is added. Gateway login
 * (PR 12) fills this in; until then the dialog shows the CLI command.
 */
export const renderGatewayLogin: ((gateway: Gateway) => ReactNode) | undefined = undefined
