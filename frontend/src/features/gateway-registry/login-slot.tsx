import type { ReactNode } from 'react'

import type { Gateway } from '@/api/types'
import { GatewayLoginButton } from '@/features/gateway/gateway-login-button'

/**
 * The sign-in action PR 8's gateway registry UI (Add dialog, switcher) shows
 * for a gateway; PR 12 fills it with the gateway login button.
 */
export const renderGatewayLogin: ((gateway: Gateway) => ReactNode) | undefined = (gateway) => (
  <GatewayLoginButton gateway={gateway} />
)
