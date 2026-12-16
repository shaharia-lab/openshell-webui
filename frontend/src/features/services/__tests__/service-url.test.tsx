import { render, screen } from '@testing-library/react'
import { describe, expect, it } from 'vitest'

import { serviceAddresses } from '../addresses'
import { ServiceUrl, ServiceUrls } from '../service-url'

describe('serviceAddresses', () => {
  it('lists application then gateway address', () => {
    expect(
      serviceAddresses({
        url: 'https://app.example.test',
        application_url: 'https://app.example.test',
        gateway_url: 'https://gw.example.test/s',
      }),
    ).toEqual([
      { label: 'Application', url: 'https://app.example.test' },
      { label: 'Gateway', url: 'https://gw.example.test/s' },
    ])
  })
  it('falls back to url on an older gateway', () => {
    expect(serviceAddresses({ url: 'http://box--web.openshell.localhost:8080/' })).toEqual([
      { url: 'http://box--web.openshell.localhost:8080/' },
    ])
    expect(serviceAddresses({})).toEqual([])
  })
  it('shows identical application and gateway URLs once', () => {
    expect(
      serviceAddresses({
        url: 'https://a.test',
        application_url: 'https://a.test',
        gateway_url: 'https://a.test',
      }),
    ).toEqual([{ label: 'Gateway', url: 'https://a.test' }])
  })
  it('handles application-only and gateway-only responses', () => {
    expect(
      serviceAddresses({ url: 'https://app.test', application_url: 'https://app.test' }),
    ).toEqual([{ label: 'Application', url: 'https://app.test' }])
    expect(serviceAddresses({ url: 'https://gw.test', gateway_url: 'https://gw.test' })).toEqual([
      { label: 'Gateway', url: 'https://gw.test' },
    ])
  })
})

describe('ServiceUrl', () => {
  it('links only http and https URLs', () => {
    render(<ServiceUrl url="javascript:alert(1)" />)
    expect(screen.queryByRole('link')).toBeNull()
    expect(screen.getByText('javascript:alert(1)')).toBeInTheDocument()
  })
  it('renders a malformed URL as text without crashing', () => {
    render(<ServiceUrl url="http://[not a url" />)
    expect(screen.queryByRole('link')).toBeNull()
    expect(screen.getByText('http://[not a url')).toBeInTheDocument()
  })
  it('keeps the placeholder for an empty response', () => {
    render(<ServiceUrls service={{}} />)
    expect(screen.getByText('—')).toBeInTheDocument()
  })
  it('preserves explicit ports and labels two addresses', () => {
    render(
      <ServiceUrls
        service={{
          url: 'https://app.test:8443/',
          application_url: 'https://app.test:8443/',
          gateway_url: 'http://box--web.openshell.localhost:8080/',
        }}
      />,
    )
    expect(screen.getByRole('link', { name: /app\.test:8443/ })).toHaveAttribute(
      'href',
      'https://app.test:8443/',
    )
    expect(screen.getByRole('link', { name: /openshell\.localhost:8080/ })).toBeInTheDocument()
    expect(screen.getByText('Application')).toBeInTheDocument()
    expect(screen.getByText('Gateway')).toBeInTheDocument()
  })
  it('shows an older gateway url unlabelled', () => {
    render(<ServiceUrls service={{ url: 'http://box--web.openshell.localhost:8080/' }} />)
    expect(screen.getByRole('link')).toHaveAttribute(
      'href',
      'http://box--web.openshell.localhost:8080/',
    )
    expect(screen.queryByText('Gateway')).toBeNull()
  })
})
