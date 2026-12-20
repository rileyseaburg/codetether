/** @jest-environment jsdom */
require('@testing-library/jest-dom')
const React = require('react')
const { render, screen, waitFor, act, cleanup } = require('@testing-library/react')
const mockHeaders = { Authorization: 'Bearer example' }
let mockTenant = 'one'
const mockFetch = jest.fn()
const mockWatch = jest.fn()
jest.mock('../src/hooks/useTenantApi', () => ({
  useTenantApi: () => ({ apiUrl: '/api', tenantFetch: mockFetch, isAuthenticated: true, tenantId: mockTenant }),
  useTenantHeaders: () => mockHeaders,
}))
jest.mock('../src/lib/monitor-stream', () => ({ watchMonitor: (...args) => mockWatch(...args) }))
const Activity = require('../src/app/(dashboard)/dashboard/activity/page').default
const message = (content) => ({ content, type: 'agent', agent_name: 'Agent', timestamp: '2026-01-01T00:00:00Z' })
afterEach(cleanup)
test('merges late history with live activity and aborts old tenant callbacks', async () => {
  let resolveHistory
  mockFetch.mockImplementationOnce(() => new Promise((resolve) => { resolveHistory = resolve }))
  mockWatch.mockResolvedValue(undefined)
  const view = render(React.createElement(Activity))
  const old = mockWatch.mock.calls[0][0]
  act(() => old.onMessage(message('live message')))
  await act(async () => resolveHistory({ data: [message('history message')] }))
  expect(screen.getByText('live message')).toBeInTheDocument()
  expect(screen.getByText('history message')).toBeInTheDocument()
  expect(old.getHeaders().Authorization).toBe('Bearer example')
  mockTenant = 'two'
  mockFetch.mockResolvedValue({ data: [] })
  view.rerender(React.createElement(Activity))
  await waitFor(() => expect(old.signal.aborted).toBe(true))
  act(() => { old.onMessage(message('old tenant leak')); old.onError('old tenant error') })
  expect(screen.queryByText('old tenant leak')).not.toBeInTheDocument()
  expect(screen.queryByText('old tenant error')).not.toBeInTheDocument()
  expect(screen.queryByText('live message')).not.toBeInTheDocument()
})
