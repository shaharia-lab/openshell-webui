import { render, screen } from '@testing-library/react'
import { describe, expect, it } from 'vitest'

import { OAuthFlowStatus } from '../oauth-flow-status'
import type { useOAuthFlow } from '@/api/oauth'

type Flow = ReturnType<typeof useOAuthFlow>

const flow = (f: Partial<Flow>): Flow => ({
  start: () => {},
  reset: () => {},
  status: 'idle',
  ...f,
})

describe('OAuthFlowStatus', () => {
  it('OAuthFlowStatus renders each status and the noopener fallback link', () => {
    const { container, rerender } = render(<OAuthFlowStatus flow={flow({ status: 'idle' })} />)
    expect(container).toBeEmptyDOMElement()

    for (const status of ['starting', 'pending'] as const) {
      rerender(<OAuthFlowStatus flow={flow({ status })} />)
      expect(screen.getByRole('status')).toHaveTextContent('Waiting for sign-in in the new tab…')
    }
    rerender(<OAuthFlowStatus flow={flow({ status: 'completing' })} />)
    expect(screen.getByText('Finishing sign-in…')).toBeInTheDocument()
    rerender(<OAuthFlowStatus flow={flow({ status: 'succeeded' })} />)
    expect(screen.getByText('Signed in.')).toBeInTheDocument()
    rerender(<OAuthFlowStatus flow={flow({ status: 'expired' })} />)
    expect(screen.getByText('The sign-in expired. Try again.')).toBeInTheDocument()
    rerender(<OAuthFlowStatus flow={flow({ status: 'cancelled' })} />)
    expect(screen.getByText('The sign-in was cancelled.')).toBeInTheDocument()
    rerender(<OAuthFlowStatus flow={flow({ status: 'failed', error: 'fake failure text' })} />)
    expect(screen.getByText('Sign-in failed')).toBeInTheDocument()
    expect(screen.getByText('fake failure text')).toBeInTheDocument()

    rerender(
      <OAuthFlowStatus
        flow={flow({ status: 'pending', fallbackUrl: 'https://idp.example.test/authorize' })}
      />,
    )
    const link = screen.getByRole('link')
    expect(link).toHaveAttribute('href', 'https://idp.example.test/authorize')
    expect(link).toHaveAttribute('rel', 'noopener noreferrer')
    expect(link).toHaveAttribute('target', '_blank')
  })
})
