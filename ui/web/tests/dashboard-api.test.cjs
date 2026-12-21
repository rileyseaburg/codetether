const React = require('react')
const { cleanup, render, renderHook, screen, fireEvent, waitFor } = require('@testing-library/react')
const { ReadableStream } = require('node:stream/web')
const { TextDecoder, TextEncoder } = require('node:util')
jest.mock('next-auth/react', () => ({ useSession: jest.fn(), signOut: jest.fn() }))
jest.mock('@/hooks/useTenantApi', () => ({ useTenantApi: jest.fn() }))
const { useSession, signOut } = require('next-auth/react')
const { useTenantApi } = require('@/hooks/useTenantApi')
const base = '/api/dev-backend'
process.env.NEXT_PUBLIC_API_URL = base
const Banner = require('@/components/TenantStatusBanner').default
const Admin = require('@/app/(dashboard)/dashboard/admin/users/page').default
const { TicketRuntimePanel } = require('@/app/(dashboard)/dashboard/boards/[boardKey]/components/TicketRuntimePanel')
const { ExecutionRunsPanel } = require('@/app/(dashboard)/dashboard/boards/[boardKey]/components/ExecutionRunsPanel')
const Output = require('@/app/(dashboard)/dashboard/output/page').default
const { watchWorkspaceEvents } = require('@/lib/workspace-stream')
const { useSessionStream } = require('@/app/(dashboard)/dashboard/sessions/hooks/useSessionStream')
const { OperationalStatus } = require('@/app/(dashboard)/dashboard/admin/OperationalStatus')
const json = (data, status = 200) => ({ ok: status === 200, status, json: async () => data })

beforeEach(() => {
  jest.clearAllMocks()
  global.fetch = jest.fn()
  useSession.mockReturnValue({ status: 'authenticated', data: {
    accessToken: 'fixture', user: { roles: ['admin'] }, tenantSlug: 'other',
    tenantApiUrl: 'https://other.example.invalid',
  } })
  useTenantApi.mockReturnValue({ apiUrl: base, tenantFetch: async () => ({ data: [{ id: 'one two' }] }) })
})
afterEach(cleanup)

test('only the current dispatch is shown as the execution, with earlier links in history', () => {
  const links = ['first', 'second'].map((id, i) => ({
    id, task_id: id, claim_epoch: i + 1, role: 'implement', status: 'queued',
  }))
  render(React.createElement(ExecutionRunsPanel, { links, activeTaskId: 'second' }))
  expect(screen.getByText(/second \/ /)).toBeVisible()
  expect(screen.getByText(/first \/ /)).not.toBeVisible()
  fireEvent.click(screen.getByText(/Earlier dispatches/))
  expect(screen.getByText(/first \/ /)).toBeVisible()
})

test('session events omit cookies and ignore idle events from other sessions', async () => {
  global.TextDecoder = TextDecoder
  const body = new ReadableStream({ start(controller) {
    controller.enqueue(new TextEncoder().encode('event: status\ndata: {"session_id":"other","status":"idle"}\n\nevent: status\ndata: {"session_id":"mine","status":"idle"}\n\n'))
  } })
  fetch.mockResolvedValue({ ok: true, headers: { get: () => 'text/event-stream' }, body })
  const props = { selectedWorkspace: 'ws', selectedWorkspaceMeta: { worker_id: 'w' },
    selectedSession: { id: 'mine' }, onIdle: jest.fn() }
  const view = renderHook(() => useSessionStream(props))
  await waitFor(() => expect(props.onIdle).toHaveBeenCalledTimes(1))
  expect(fetch).toHaveBeenCalledWith(base + '/v1/agent/workspaces/ws/events', expect.objectContaining({
    credentials: 'omit', headers: { Authorization: 'Bearer fixture', Accept: 'text/event-stream' },
  }))
  view.unmount()
  expect(fetch.mock.calls[0][1].signal.aborted).toBe(true)
})

test('dev admin reports incomplete cutover separately from worker availability', async () => {
  fetch.mockImplementation(async url => url === '/api/dev-readiness'
    ? json({ status: 'not_ready', reason: 'application_cutover_incomplete' })
    : json({ workers: [] }))
  render(React.createElement(OperationalStatus, { apiBase: base, token: 'fixture' }))
  expect(await screen.findByText(/Not ready.*cutover/i)).toBeVisible()
  expect(fetch).toHaveBeenCalledWith('/api/dev-readiness', expect.objectContaining({ credentials: 'omit' }))
})

test.each([
  { active_task_id: 'task-1' },
  { task_links: [{ status: 'queued' }] },
  { task_links: [{ status: 'running' }] },
])('an outstanding execution blocks another dispatch %j', state => {
  const fetcher = jest.fn()
  render(React.createElement(TicketRuntimePanel, {
    ticket: { id: 't', workspace_id: 'ws', ...state }, fetcher,
    workspaces: [], workers: [], agents: [], onUpdated: jest.fn(),
  }))
  const dispatch = screen.getByRole('button', { name: 'Dispatch to Runtime' })
  expect(dispatch).toBeDisabled()
  fireEvent.click(dispatch)
  expect(fetcher).not.toHaveBeenCalled()
})

test('a successful dispatch blocks a repeat while the ticket is refreshing', async () => {
  const fetcher = jest.fn(async () => json({ ticket_id: 't', task_id: 'task-2', claim_epoch: 2, notified_workers: 0 }))
  render(React.createElement(TicketRuntimePanel, {
    ticket: { id: 't', workspace_id: 'ws', claim_epoch: 1, task_links: [{ status: 'completed' }] },
    fetcher, workspaces: [], workers: [], agents: [], onUpdated: jest.fn(),
  }))
  const dispatch = screen.getByRole('button', { name: 'Dispatch to Runtime' })
  fireEvent.click(dispatch)
  await screen.findByText(/task-2/)
  expect(dispatch).toBeDisabled()
  expect(fetcher).toHaveBeenCalledTimes(1)
})

test('local banner probes liveness at the effective API without cookies or a CORS preflight', async () => {
  fetch.mockResolvedValue(json({ status: 'alive' }))
  render(React.createElement(Banner))
  expect(await screen.findByText('API reachable')).toBeVisible()
  expect(fetch).toHaveBeenCalledWith(base + '/health/live', expect.objectContaining({ credentials: 'omit' }))
  expect(fetch.mock.calls[0][1].headers).toBeUndefined()
  expect(screen.queryByText('Isolated Instance')).toBeNull()
})

test('dedicated tenant keeps its normal health endpoint', async () => {
  useTenantApi.mockReturnValue({ apiUrl: 'https://other.example.invalid', hasDedicatedInstance: true })
  fetch.mockResolvedValue(json({ status: 'healthy' }))
  render(React.createElement(Banner))
  expect(await screen.findByText('Connected')).toBeVisible()
  expect(fetch.mock.calls[0][0]).toBe('https://other.example.invalid/health')
  expect(fetch.mock.calls[0][1].headers).toBeUndefined()
})

test('unconfigured Keycloak blocks unusable RBAC actions and a retry loads real data', async () => {
  fetch.mockResolvedValueOnce(json({ keycloak: 'not_configured' }))
  render(React.createElement(Admin))
  expect(await screen.findByRole('alert')).toHaveTextContent(/Keycloak admin gateway/)
  expect(fetch).toHaveBeenCalledTimes(1)
  expect(fetch).toHaveBeenCalledWith(base + '/v1/admin/health', expect.objectContaining({
    credentials: 'omit', headers: { Authorization: 'Bearer fixture' },
  }))
  expect(screen.queryByText('Sync Roles')).toBeNull()
  expect(screen.queryByText('No users found.')).toBeNull()
  fetch.mockResolvedValueOnce(json({ keycloak: 'healthy' }))
    .mockResolvedValueOnce(json({ realm_name: 'test-realm', opa_roles: [], missing_in_keycloak: [] }))
    .mockResolvedValueOnce(json({ users: [] }))
  fireEvent.click(screen.getByRole('button', { name: 'Retry' }))
  expect(await screen.findByText('test-realm')).toBeVisible()
  expect(fetch.mock.calls.slice(2).map(([url]) => url)).toEqual([
    base + '/v1/admin/rbac/roles', base + '/v1/admin/rbac/users?limit=200',
  ])
})

test('an expired admin session stops before loading role data', async () => {
  fetch.mockResolvedValue(json({}, 401))
  render(React.createElement(Admin))
  await screen.findByRole('heading', { name: /User Management/ })
  expect(signOut).toHaveBeenCalled()
  expect(fetch).toHaveBeenCalledTimes(1)
})

test('a role catalog outage never enables edits or looks like an empty directory', async () => {
  fetch.mockResolvedValueOnce(json({ keycloak: 'healthy' }))
    .mockResolvedValueOnce(json({ detail: 'rbac_catalog_unavailable' }, 503))
    .mockResolvedValueOnce(json({ users: [] }))
  render(React.createElement(Admin))
  expect(await screen.findByRole('alert')).toHaveTextContent('rbac_catalog_unavailable')
  expect(screen.queryByText('Sync Roles')).toBeNull()
  expect(screen.queryByText('No users found.')).toBeNull()
})

test('workspace reconnect uses the current local credential, preserves tenant scope and stops on denial', async () => {
  jest.useFakeTimers()
  const controller = new AbortController()
  try {
    localStorage.setItem('a2a_token', 'first')
    fetch.mockResolvedValueOnce(json({}, 503)).mockResolvedValueOnce(json({}, 403))
    const stream = watchWorkspaceEvents({
      apiUrl: base, workspaceId: 'ws', tenantId: 'tenant', signal: controller.signal,
      onConnection: jest.fn(), onEvent: jest.fn(),
    })
    await jest.advanceTimersByTimeAsync(0)
    localStorage.setItem('a2a_token', 'renewed')
    await jest.advanceTimersByTimeAsync(3000)
    await stream
    expect(fetch).toHaveBeenCalledTimes(2)
    expect(fetch.mock.calls[1][1].headers).toEqual({
      Accept: 'text/event-stream', Authorization: 'Bearer renewed', 'X-Tenant-ID': 'tenant',
    })
  } finally {
    controller.abort()
    localStorage.removeItem('a2a_token')
    jest.useRealTimers()
  }
})

test('output reads authenticated workspace events without URL credentials and aborts on unmount', async () => {
  global.TextDecoder = TextDecoder
  HTMLElement.prototype.scrollIntoView = jest.fn()
  const body = new ReadableStream({ start(controller) {
    controller.enqueue(new TextEncoder().encode('event: status\ndata: {"status":"running"}\n\ndata: plain output\n\n'))
  } })
  fetch.mockResolvedValue({ ok: true, headers: { get: () => 'text/event-stream' }, body })
  const view = render(React.createElement(Output))
  await screen.findByRole('option', { name: 'one two' })
  fireEvent.change(screen.getByRole('combobox'), { target: { value: 'one two' } })
  expect(await screen.findByText('running')).toBeVisible()
  expect(screen.getByText('plain output')).toBeVisible()
  expect(fetch).toHaveBeenCalledWith(base + '/v1/agent/workspaces/one%20two/events', expect.objectContaining({
    credentials: 'omit', headers: { Authorization: 'Bearer fixture', Accept: 'text/event-stream' },
  }))
  view.unmount()
  expect(fetch.mock.calls[0][1].signal.aborted).toBe(true)
})
