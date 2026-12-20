const React = require('react')
const { render, screen, fireEvent, waitFor, cleanup } = require('@testing-library/react')
const mockFetch = jest.fn()
jest.mock('@/hooks/useTenantApi', () => ({ useTenantApi: () => ({ tenantFetch: mockFetch, isAuthenticated: true, isLoading: false, hasTenant: true }) }))
const Page = require('@/app/(dashboard)/dashboard/okr/page').default
const row = (id, status = 'draft') => ({ id, objective: `Objective ${id}`, status, key_results: [] })
afterEach(cleanup)
beforeEach(() => mockFetch.mockReset())
test('pages through native results and uses global statistics', async () => {
  mockFetch.mockImplementation(async path => {
    if (path === '/v1/okr/stats') return { data: { total: 101, by_status: { draft: 101 }, completion_rate: 0 } }
    if (path === '/v1/okr?limit=100&offset=100') return { data: [row('last')] }
    return { data: Array.from({ length: 100 }, (_, i) => row(String(i))) }
  })
  render(React.createElement(Page))
  await screen.findByText('Objective 0')
  await waitFor(() => expect(screen.getByRole('button', { name: 'Next' })).toBeEnabled())
  expect(screen.getAllByText('101')).toHaveLength(2)
  fireEvent.click(screen.getByRole('button', { name: 'Next' }))
  await screen.findByText('Objective last')
  expect(screen.getByText('Page 2')).toBeInTheDocument()
  expect(screen.getByRole('button', { name: 'Next' })).toBeDisabled()
  fireEvent.click(screen.getByRole('button', { name: 'Previous' }))
  await screen.findByText('Objective 0')
  expect(mockFetch).toHaveBeenCalledWith('/v1/okr?limit=100&offset=100')
})
test.each([
  ['draft', 'Approve', 'PUT'],
  ['draft', 'Deny', 'PUT'],
  ['approved', 'Record run', 'POST'],
  ['approved', 'Delete Objective one', 'DELETE'],
])('surfaces %s action %s failures without reporting success', async (status, button, method) => {
  mockFetch.mockImplementation(async (path, options) => {
    if (options?.method) return { error: 'Permission denied by policy' }
    if (path === '/v1/okr/stats') return { data: { total: 1, by_status: { [status]: 1 }, completion_rate: null } }
    return { data: [row('one', status)] }
  })
  render(React.createElement(Page))
  await screen.findByText('Objective one')
  fireEvent.click(screen.getByRole('button', { name: button }))
  expect(await screen.findByRole('alert')).toHaveTextContent('Permission denied by policy')
  expect(screen.getByText('Objective one')).toBeInTheDocument()
  expect(mockFetch.mock.calls.filter(([, options]) => options?.method === method)).toHaveLength(1)
  expect(screen.queryByText('0%')).not.toBeInTheDocument()
})
