const React = require('react')
const {
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} = require('@testing-library/react')

// Admin tables reuse the TaskGrid layout (sticky header, sortable columns,
// pill, responsive grid rows, pager). Data and actions stay bound to the same
// admin endpoints, so fetch is mocked and the session is an admin fixture.
const mockSession = {
  accessToken: 'fixture-token',
  user: { name: 'Admin', email: 'admin@example.invalid', roles: ['admin'] },
}

jest.mock('next/navigation', () => ({
  useRouter: () => ({ push: jest.fn() }),
}))
jest.mock('next-auth/react', () => ({
  useSession: () => ({ data: mockSession, status: 'authenticated' }),
  signOut: jest.fn(),
}))
jest.mock('next/link', () => ({
  __esModule: true,
  default: React.forwardRef(function MockLink(props, ref) {
    return React.createElement('a', { ...props, ref })
  }),
}))
jest.mock('@/lib/api', () => ({
  getAdminDashboardV1AdminDashboardGet: jest.fn(),
  getSystemAlertsV1AdminAlertsGet: jest.fn(),
  listTenantsV1AdminTenantsGet: jest.fn(),
  listUsersV1AdminUsersGet: jest.fn(),
  listK8sInstancesV1AdminInstancesGet: jest.fn(),
  suspendInstanceV1AdminInstancesNamespaceSuspendPost: jest.fn(),
  resumeInstanceV1AdminInstancesNamespaceResumePost: jest.fn(),
  deleteInstanceV1AdminInstancesNamespaceDelete: jest.fn(),
}))

const AdminDashboard = require('../src/app/(dashboard)/dashboard/admin/page')
  .default

const API = 'http://localhost:8000'

// Server order is newest-first, so ascending Created must reorder rows.
const users = Array.from({ length: 12 }, (_, index) => {
  const n = 12 - index
  return {
    id: `u${n}`,
    email: `user${n}@example.invalid`,
    name: `User ${n}`,
    created_at: `2025-01-${String(n).padStart(2, '0')}T00:00:00Z`,
    last_login: null,
    tenant_id: null,
    tenant_name: n % 2 ? 'Acme' : 'Globex',
  }
})

const tenants = [
  {
    id: 'globex',
    realm_name: 'globex',
    display_name: 'Globex',
    plan: 'enterprise',
    created_at: '2025-02-01T00:00:00Z',
    user_count: 30,
    k8s_namespace: null,
    k8s_external_url: null,
  },
  {
    id: 'acme',
    realm_name: 'acme',
    display_name: 'Acme',
    plan: 'pro',
    created_at: '2025-02-02T00:00:00Z',
    user_count: 5,
    k8s_namespace: null,
    k8s_external_url: null,
  },
  {
    id: 'initech',
    realm_name: 'initech',
    display_name: null,
    plan: 'free',
    created_at: '2025-02-03T00:00:00Z',
    user_count: 12,
    k8s_namespace: null,
    k8s_external_url: 'https://initech.example.invalid',
  },
]

const instances = [
  {
    tenant_id: 'acme',
    tenant_name: 'Acme',
    namespace: 'acme',
    status: 'running',
    tier: 'pro',
    external_url: null,
    created_at: '2025-03-01T00:00:00Z',
  },
  {
    tenant_id: 'globex',
    tenant_name: 'Globex',
    namespace: 'globex',
    status: 'suspended',
    tier: 'enterprise',
    external_url: null,
    created_at: '2025-03-02T00:00:00Z',
  },
]

function response(body) {
  return { ok: true, status: 200, json: async () => body }
}

const switchUrl = `${API}/v1/tenants/me/kill-switch`
let fetchMock
beforeEach(() => {
  jest.spyOn(console, 'log').mockImplementation(() => {})
  window.confirm = jest.fn(() => true)
  window.alert = jest.fn()
  fetchMock = jest.fn(async (url, init = {}) => {
    if (url === switchUrl) {
      const enabled = init.body ? JSON.parse(init.body).enabled : false
      return response({ tenant_id: 'acme', enabled, active_sessions: enabled ? 0 : 2, pending_cancellations: enabled ? 3 : 0, sessions_changed: enabled ? 5 : 0 })
    }
    if (url === `${API}/health/ready`) return response({ status: 'ready' })
    if (url === `${API}/v1/worker/connected`) return response({ workers: [{ worker_id: 'worker-a' }] })
    if (url === `${API}/v1/admin/dashboard`) {
      return response({
        users: {},
        tenants: {},
        subscriptions: {},
        k8s_cluster: null,
        recent_signups: [],
      })
    }
    if (url === `${API}/v1/admin/alerts`) return response({ alerts: [] })
    if (url === `${API}/v1/admin/tenants?limit=50`) {
      return response({ tenants })
    }
    if (url === `${API}/v1/admin/users?limit=50`) return response({ users })
    if (
      init.method === 'POST' &&
      url.startsWith(`${API}/v1/admin/instances/`)
    ) {
      return response({})
    }
    if (url === `${API}/v1/admin/instances`) return response({ instances })
    throw new Error(`Unexpected fetch ${init.method ?? 'GET'} ${url}`)
  })
  global.fetch = fetchMock
})

test('the stop button is visible while status loads and works independently of slow dashboard metrics', async () => {
  const normal = fetchMock.getMockImplementation()
  fetchMock.mockImplementation((url, init) =>
    url === `${API}/v1/admin/dashboard` ? new Promise(() => {}) : normal(url, init))
  render(React.createElement(AdminDashboard))
  const stop = screen.getByRole('button', { name: 'Stop all sessions' })
  expect(stop).toBeVisible()
  expect(stop).toBeDisabled()
  await waitFor(() => expect(stop).toBeEnabled())
  expect(window.confirm).not.toHaveBeenCalled()
})

test('the overview distinguishes active sessions, pending cancellations and connected workers', async () => {
  render(React.createElement(AdminDashboard))
  await screen.findByText('Recent Users')
  const controls = screen.getByRole('region', { name: 'Tenant session controls' })
  await waitFor(() => expect(controls).toHaveTextContent('2 active sessions'))
  expect(controls).toHaveTextContent('0 pending cancellations')
  const status = await screen.findByRole('region', { name: 'Operational status' })
  await waitFor(() => expect(status).toHaveTextContent(/Connected workers\s*1/))
  expect(status).toHaveTextContent(/API readiness\s*Ready/)
  expect(fetchMock).toHaveBeenCalledWith(`${API}/v1/worker/connected`, expect.objectContaining({
    headers: expect.objectContaining({ Authorization: 'Bearer fixture-token' }),
    credentials: 'omit',
  }))
  expect(fetchMock.mock.calls.filter(([url]) => url === switchUrl)).toHaveLength(1)
  const [, probe] = fetchMock.mock.calls.find(([url]) => url === `${API}/health/ready`)
  expect(probe.credentials).toBe('omit')
  expect(probe.headers).toBeUndefined()
})

test('empty and sparse overview panels size independently and retain tenant details', async () => {
  render(React.createElement(AdminDashboard))
  const users = (await screen.findByText('Recent Users')).parentElement.parentElement
  const tenants = screen.getByText('Recent Tenants').parentElement.parentElement
  expect(users).toHaveClass('self-start')
  expect(tenants).toHaveClass('self-start')
  expect(within(users).getByText('No users yet')).toBeVisible()
  expect(within(tenants).getByText('Globex')).toBeVisible()
  expect(within(tenants).getByText('enterprise')).toBeVisible()
})

test('a missing worker endpoint does not imply zero connected workers', async () => {
  const normal = fetchMock.getMockImplementation()
  fetchMock.mockImplementation((url, init) => {
    if (url === `${API}/v1/worker/connected`) return { ok: false, status: 404 }
    if (url === `${API}/health/ready`) return { ok: false, status: 503 }
    return normal(url, init)
  })
  render(React.createElement(AdminDashboard))
  const status = await screen.findByRole('region', { name: 'Operational status' })
  await waitFor(() => expect(status).toHaveTextContent(/Connected workers\s*Unavailable/))
  expect(status).toHaveTextContent(/API readiness\s*Not ready/)
  expect(screen.getByRole('button', { name: 'Stop all sessions' })).toBeEnabled()
})

test('Admin confirms the current tenant before stopping or reopening sessions', async () => {
  render(React.createElement(AdminDashboard))
  await screen.findByText(/acme · New sessions allowed/)
  const stop = screen.getByRole('button', { name: 'Stop all sessions' })
  window.confirm.mockReturnValueOnce(false)
  fireEvent.click(stop)
  expect(window.confirm).toHaveBeenCalledWith(expect.stringContaining('acme'))
  const writes = () => fetchMock.mock.calls.filter(([url, init]) =>
    url === switchUrl && init.method === 'POST')
  expect(writes()).toHaveLength(0)
  fireEvent.click(stop)
  const reopen = await screen.findByRole('button', { name: 'Allow new sessions' })
  expect(screen.getByText('Blocked')).toBeVisible()
  expect(screen.getByText(/0 active sessions/)).toBeInTheDocument()
  expect(screen.getByText(/3 pending cancellations/)).toBeInTheDocument()
  expect(screen.getByText(/5 marked stopped/)).toBeInTheDocument()
  expect(writes()[0][1]).toMatchObject({
    credentials: 'omit',
    headers: { Authorization: 'Bearer fixture-token', 'Content-Type': 'application/json' },
    body: '{"enabled":true}',
  })
  fireEvent.click(reopen)
  await screen.findByRole('button', { name: 'Stop all sessions' })
  expect(writes().map(([, init]) => init.body)).toEqual(['{"enabled":true}', '{"enabled":false}'])
})

test('an uncertain stop requires reading the switch again, even when metrics are down', async () => {
  let enabled = false
  fetchMock.mockImplementation(async (url, init) => {
    if (url !== switchUrl) return { ok: false, status: 503 }
    if (init.method === 'POST') {
      enabled = true
      throw new Error('response lost')
    }
    return response({ tenant_id: 'acme', enabled, pending_cancellations: 0 })
  })
  render(React.createElement(AdminDashboard))
  await screen.findByText(/acme · New sessions allowed/)
  fireEvent.click(screen.getByRole('button', { name: 'Stop all sessions' }))
  await screen.findByText(/Change unconfirmed/)
  expect(screen.getByRole('button', { name: 'Stop all sessions' })).toBeDisabled()
  fireEvent.click(screen.getByRole('button', { name: 'Check status' }))
  await screen.findByRole('button', { name: 'Allow new sessions' })
  expect(fetchMock.mock.calls.filter(([, init]) => init.method === 'POST')).toHaveLength(1)
})

test('a missing API route leaves the stop button visible and disabled until a fresh status succeeds', async () => {
  const normal = fetchMock.getMockImplementation()
  let missing = true
  fetchMock.mockImplementation((url, init) =>
    missing && url === switchUrl ? { ok: false, status: 404 } : normal(url, init))
  render(React.createElement(AdminDashboard))
  await screen.findByText(/HTTP 404/)
  expect(screen.getByRole('alert')).toHaveTextContent('missing the session control endpoint')
  const stop = screen.getByRole('button', { name: 'Stop all sessions' })
  expect(stop).toBeDisabled()
  fireEvent.click(stop)
  expect(window.confirm).not.toHaveBeenCalled()
  missing = false
  fireEvent.click(screen.getByRole('button', { name: 'Check status' }))
  await waitFor(() => expect(stop).toBeEnabled())
})

async function openTab(name, tableLabel, firstRowText) {
  render(React.createElement(AdminDashboard))
  fireEvent.click(await screen.findByRole('button', { name }))
  const table = await screen.findByRole('table', { name: tableLabel })
  await within(table).findByText(firstRowText)
  return table
}

function body(table) {
  return within(table).getAllByRole('rowgroup')[1]
}

function pill(table, text) {
  const label = within(table).getByText(text)
  expect(label).toHaveClass('truncate')
  return { label, wrapper: label.parentElement }
}

test('users table has a sticky sortable header and pages the full result set', async () => {
  const table = await openTab('Users', 'Users', 'user12@example.invalid')
  expect(table).toHaveClass('block')
  expect(table.querySelector('thead')).toHaveClass(
    'sticky',
    'top-0',
    'z-10',
    'block',
  )
  expect(body(table)).toHaveClass('block')
  const headers = within(table).getAllByRole('columnheader')
  expect(headers).toHaveLength(4)
  expect(headers[1]).toHaveClass('hidden', 'sm:block')
  expect(headers[2]).toHaveClass('hidden', 'md:block')
  expect(headers[3]).toHaveClass('hidden', 'lg:block')
  // Hidden columns stay out of the layout: one track per visible column.
  const headerLayout = table.querySelector('thead tr').className
  expect(headerLayout).toContain('grid-cols-[minmax(0,1fr)]')
  expect(headerLayout).toContain('sm:grid-cols-[minmax(0,1fr)_9rem]')
  expect(headerLayout).toContain('md:grid-cols-[minmax(0,1fr)_9rem_7rem]')
  expect(headerLayout).toContain('lg:grid-cols-[minmax(0,1fr)_9rem_7rem_7rem]')
  for (const row of body(table).querySelectorAll('tr')) {
    expect(row.className).toContain(headerLayout)
  }
  for (const label of ['User', 'Tenant', 'Created', 'Last Login']) {
    expect(within(table).getByRole('button', { name: label })).toHaveAttribute(
      'type',
      'button',
    )
  }
  const firstRow = () => within(body(table).querySelector('tr'))
  expect(firstRow().getByText(/^Globex · /)).toHaveClass('sm:hidden')

  const nav = screen.getByRole('navigation', { name: 'Users pagination' })
  expect(within(nav).getByText('1–10 of 12')).toBeInTheDocument()
  expect(within(nav).getByRole('button', { name: 'First page' })).toBeDisabled()
  expect(
    within(nav).getByRole('button', { name: 'Previous page' }),
  ).toBeDisabled()
  expect(within(nav).getByRole('button', { name: 'Page 1' })).toHaveAttribute(
    'aria-current',
    'page',
  )
  expect(within(nav).getByRole('button', { name: 'Page 2' })).toBeEnabled()
  expect(body(table).querySelectorAll('tr')).toHaveLength(10)

  const created = within(table).getByRole('button', { name: 'Created' })
  const header = created.closest('th')
  expect(header.getAttribute('aria-sort')).toBeNull()
  expect(created).toHaveAttribute('title', 'Sort by Created')
  expect(created.querySelector('svg.lucide-arrow-up-down')).toBeInTheDocument()

  fireEvent.click(created)
  expect(header).toHaveAttribute('aria-sort', 'ascending')
  expect(firstRow().getByText('user1@example.invalid')).toBeInTheDocument()
  expect(created.querySelector('svg.lucide-arrow-up')).toBeInTheDocument()

  fireEvent.click(created)
  expect(header).toHaveAttribute('aria-sort', 'descending')
  firstRow().getByText('user12@example.invalid')
  expect(created.querySelector('svg.lucide-arrow-down')).toBeInTheDocument()

  fireEvent.click(created)
  expect(header.getAttribute('aria-sort')).toBeNull()
  expect(created.querySelector('svg.lucide-arrow-up-down')).toBeInTheDocument()
  expect(firstRow().getByText('user12@example.invalid')).toBeInTheDocument()

  fireEvent.click(within(nav).getByRole('button', { name: 'Next page' }))
  expect(within(nav).getByText('11–12 of 12')).toBeInTheDocument()
  expect(within(nav).getByRole('button', { name: 'Next page' })).toBeDisabled()
  expect(within(nav).getByRole('button', { name: 'Last page' })).toBeDisabled()
  expect(firstRow().getByText('user2@example.invalid')).toBeInTheDocument()
  expect(body(table).querySelectorAll('tr')).toHaveLength(2)

  fireEvent.click(within(nav).getByRole('button', { name: 'Previous page' }))
  expect(within(nav).getByText('1–10 of 12')).toBeInTheDocument()
  fireEvent.click(within(nav).getByRole('button', { name: 'Last page' }))
  expect(within(nav).getByText('11–12 of 12')).toBeInTheDocument()

  fireEvent.change(within(nav).getByRole('combobox', { name: 'Rows per page' }), {
    target: { value: '25' },
  })
  expect(within(nav).getByText('1–12 of 12')).toBeInTheDocument()
  expect(body(table).querySelectorAll('tr')).toHaveLength(12)
  expect(screen.queryByRole('button', { name: 'Page 2' })).toBeNull()
})

test('tenants table keeps the plan pill, links, and sorts numeric columns', async () => {
  const table = await openTab('Tenants', 'Tenants', 'Globex')
  expect(within(table).getAllByRole('columnheader')).toHaveLength(5)
  expect(table.querySelector('thead tr').className).toContain(
    'lg:grid-cols-[minmax(0,1fr)_6.5rem_4rem_7rem_minmax(0,12rem)]',
  )
  const rows = () => within(body(table)).getAllByRole('row')
  expect(rows()).toHaveLength(3)
  expect(rows()[0]).toHaveTextContent('Globex')
  expect(rows()[1]).toHaveTextContent('Acme')
  expect(rows()[2]).toHaveTextContent('initech')

  const enterprise = pill(table, 'enterprise')
  expect(enterprise.wrapper).toHaveClass('rounded-full', 'inline-flex')
  expect(enterprise.wrapper).toHaveClass('bg-cyan-100', 'text-cyan-800')
  expect(enterprise.label.previousElementSibling).toHaveClass(
    'rounded-full',
    'bg-current',
  )
  expect(pill(table, 'pro').wrapper).toHaveClass('bg-green-100')
  expect(pill(table, 'free').wrapper).toHaveClass('bg-gray-100')
  expect(within(rows()[2]).getByText('Unnamed')).toBeInTheDocument()

  const usersHeader = within(table).getByRole('button', { name: 'Users' })
  fireEvent.click(usersHeader)
  expect(usersHeader.closest('th')).toHaveAttribute('aria-sort', 'ascending')
  expect(rows()[0]).toHaveTextContent('Acme')
  expect(rows()[1]).toHaveTextContent('initech')
  expect(rows()[2]).toHaveTextContent('Globex')
  fireEvent.click(usersHeader)
  expect(usersHeader.closest('th')).toHaveAttribute('aria-sort', 'descending')
  expect(rows()[0]).toHaveTextContent('Globex')
  expect(rows()[2]).toHaveTextContent('Acme')

  const link = within(table).getByRole('link')
  expect(link).toHaveTextContent('https://initech.example.invalid')
  expect(link).toHaveAttribute('href', 'https://initech.example.invalid')
  expect(link).toHaveAttribute('target', '_blank')
  expect(link).toHaveAttribute('rel', 'noopener noreferrer')
})

test('instances table keeps suspend, resume, and delete on the same endpoints', async () => {
  const table = await openTab('Instances', 'K8s instances', 'Acme')
  const headers = within(table).getAllByRole('columnheader')
  expect(headers.map((header) => header.textContent)).toEqual([
    'Instance',
    'Namespace',
    'Status',
    'Tier',
    'Actions',
  ])
  expect(headers[1]).toHaveClass('hidden', 'md:block')
  expect(headers[2]).toHaveClass('hidden', 'sm:block')
  expect(headers[3]).toHaveClass('hidden', 'lg:block')
  expect(within(table).queryByRole('button', { name: 'Actions' })).toBeNull()
  expect(table.querySelector('thead tr').className).toContain(
    'grid-cols-[minmax(0,1fr)_auto]',
  )
  const rows = () => within(body(table)).getAllByRole('row')
  expect(rows()).toHaveLength(2)
  expect(within(rows()[0]).getByText('acme · running')).toHaveClass('sm:hidden')
  expect(pill(table, 'running').wrapper).toHaveClass('bg-green-100')
  expect(pill(table, 'suspended').wrapper).toHaveClass('bg-yellow-100')

  // Server order is Acme (pro) then Globex (enterprise); ascending Tier flips it.
  const tier = within(table).getByRole('button', { name: 'Tier' })
  fireEvent.click(tier)
  expect(tier.closest('th')).toHaveAttribute('aria-sort', 'ascending')
  expect(within(rows()[0]).getByText('Globex')).toBeInTheDocument()
  fireEvent.click(tier)
  expect(tier.closest('th')).toHaveAttribute('aria-sort', 'descending')
  expect(within(rows()[0]).getByText('Acme')).toBeInTheDocument()
  fireEvent.click(tier)
  expect(tier.closest('th').getAttribute('aria-sort')).toBeNull()
  expect(within(rows()[0]).getByText('Acme')).toBeInTheDocument()

  const globexRow = () => within(table).getByText('Globex').closest('tr')

  fireEvent.click(within(table).getByRole('button', { name: 'Suspend' }))
  expect(within(table).getByRole('button', { name: '...' })).toBeDisabled()
  await waitFor(() =>
    expect(fetchMock).toHaveBeenCalledWith(
      `${API}/v1/admin/instances/acme/suspend`,
      expect.objectContaining({
        method: 'POST',
        headers: { Authorization: 'Bearer fixture-token' },
        credentials: 'omit',
      }),
    ),
  )
  await waitFor(() =>
    expect(
      fetchMock.mock.calls.filter(
        ([url]) => url === `${API}/v1/admin/instances`,
      ),
    ).toHaveLength(2),
  )
  await waitFor(() =>
    expect(
      within(table).getByRole('button', { name: 'Suspend' }),
    ).toBeEnabled(),
  )

  fireEvent.click(within(table).getByRole('button', { name: 'Resume' }))
  await waitFor(() =>
    expect(fetchMock).toHaveBeenCalledWith(
      `${API}/v1/admin/instances/globex/resume`,
      expect.objectContaining({ method: 'POST' }),
    ),
  )
  await waitFor(() =>
    expect(within(table).getByRole('button', { name: 'Resume' })).toBeEnabled(),
  )

  window.confirm.mockReturnValueOnce(false)
  fireEvent.click(within(globexRow()).getByRole('button', { name: 'Delete' }))
  expect(window.confirm).toHaveBeenCalledTimes(1)
  expect(
    fetchMock.mock.calls.filter(([url]) => url.endsWith('/globex/delete')),
  ).toHaveLength(0)

  fireEvent.click(within(globexRow()).getByRole('button', { name: 'Delete' }))
  await waitFor(() =>
    expect(fetchMock).toHaveBeenCalledWith(
      `${API}/v1/admin/instances/globex/delete`,
      expect.objectContaining({ method: 'POST' }),
    ),
  )
})

test('empty instance list shows the existing message without a pager', async () => {
  fetchMock.mockImplementation(async (url) => {
    if (url === `${API}/v1/admin/instances`) return response({ instances: [] })
    return response({})
  })
  render(React.createElement(AdminDashboard))
  fireEvent.click(await screen.findByRole('button', { name: 'Instances' }))
  const table = await screen.findByRole('table', { name: 'K8s instances' })
  await within(table).findByText('No K8s instances provisioned yet')
  expect(
    screen.queryByRole('navigation', { name: 'K8s instances pagination' }),
  ).toBeNull()
})

test('empty users and tenants lists show their message without a pager', async () => {
  fetchMock.mockImplementation(async (url) => {
    if (url === `${API}/v1/admin/users?limit=50`) return response({ users: [] })
    if (url === `${API}/v1/admin/tenants?limit=50`) {
      return response({ tenants: [] })
    }
    if (url === `${API}/v1/admin/alerts`) return response({ alerts: [] })
    return response({})
  })
  render(React.createElement(AdminDashboard))
  fireEvent.click(await screen.findByRole('button', { name: 'Users' }))
  const usersTable = await screen.findByRole('table', { name: 'Users' })
  await within(usersTable).findByText('No users yet')
  expect(
    screen.queryByRole('navigation', { name: 'Users pagination' }),
  ).toBeNull()
  fireEvent.click(screen.getByRole('button', { name: 'Tenants' }))
  const tenantsTable = await screen.findByRole('table', { name: 'Tenants' })
  await within(tenantsTable).findByText('No tenants yet')
  expect(
    screen.queryByRole('navigation', { name: 'Tenants pagination' }),
  ).toBeNull()
})
