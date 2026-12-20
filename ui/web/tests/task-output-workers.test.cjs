const React = require('react')
const { render, screen, fireEvent, waitFor, act, cleanup } = require('@testing-library/react')
jest.mock('next-auth/react', () => ({ useSession: jest.fn() }))
jest.mock('@/hooks/useTenantApi', () => ({ useTenantApi: jest.fn() }))
jest.mock('@/components/ModelSelector', () => ({ ModelSelector: () => null }))
jest.mock('@/lib/task-output-stream', () => ({ watchTaskOutput: jest.fn() }))
const { useSession } = require('next-auth/react')
const { useTenantApi } = require('@/hooks/useTenantApi')
const { watchTaskOutput } = require('@/lib/task-output-stream')
const Workers = require('@/app/(dashboard)/dashboard/workers/page').default
let stream, finish, api
beforeEach(() => {
  jest.clearAllMocks()
  useSession.mockReturnValue({ data: { accessToken: 'first-token' } })
  api = jest.fn(async (path, init) => {
    if (init?.method === 'POST') return { data: { id: 'task-one' } }
    if (path === '/v1/agent/tasks/task-one') return { data: { status: 'completed', result: 'final' } }
    if (path.includes('/workspaces/')) return { data: [] }
    if (path === '/v1/worker/connected') return { data: { workers: [{ worker_id: 'worker-one' }] } }
    return { data: [{ worker_id: 'worker-one', name: 'Test worker', status: 'online',
      last_seen: new Date().toISOString(), registered_at: new Date().toISOString(),
      codebases: [], models: [], capabilities: [] }] }
  })
  useTenantApi.mockReturnValue({ apiUrl: '/api/a2a', tenantFetch: api })
  watchTaskOutput.mockImplementation((options) => {
    stream = options
    return new Promise(resolve => { finish = resolve; options.signal.addEventListener('abort', resolve) })
  })
})
afterEach(cleanup)
async function start() {
  const view = render(React.createElement(Workers))
  fireEvent.click(await screen.findByRole('button', { name: 'Chat via SSE' }))
  fireEvent.change(screen.getByPlaceholderText('Message this worker...'), { target: { value: 'hello' } })
  fireEvent.click(screen.getByRole('button', { name: 'Send' }))
  await waitFor(() => expect(watchTaskOutput).toHaveBeenCalled())
  return view
}
test('uses current bearer headers, retains whitespace, and requires done before completion', async () => {
  const view = await start()
  expect(stream.apiUrl).toBe('/api/a2a')
  expect(stream.getHeaders()).toEqual({ Authorization: 'Bearer first-token' })
  useSession.mockReturnValue({ data: { accessToken: 'renewed-token' } })
  view.rerender(React.createElement(Workers))
  expect(stream.getHeaders()).toEqual({ Authorization: 'Bearer renewed-token' })
  act(() => { stream.onOutput({ cursor: 1, output: 'one' }); stream.onOutput({ cursor: 2, output: ' ' }); stream.onOutput({ cursor: 3, output: 'two' }) })
  expect(screen.getByText('one two')).toBeInTheDocument()
  await act(async () => { stream.onError('Task output unavailable (HTTP 403).'); finish() })
  expect(screen.getByText(/• error/)).toBeInTheDocument()
  expect(api.mock.calls.some(([path]) => path === '/v1/agent/tasks/task-one')).toBe(false)
})
test('verified terminal event fetches final result', async () => {
  await start()
  await act(async () => { stream.onDone('completed'); finish() })
  expect(await screen.findByText('final')).toBeInTheDocument()
})
test('unmount aborts active stream', async () => {
  const view = await start()
  view.unmount()
  expect(stream.signal.aborted).toBe(true)
})
test('identity changes abort the stream and ignore late output', async () => {
  const view = await start()
  const previous = stream
  useSession.mockReturnValue({ data: { accessToken: 'other-token', tenantId: 'other-tenant' } })
  view.rerender(React.createElement(Workers))
  expect(previous.signal.aborted).toBe(true)
  act(() => previous.onOutput({ cursor: 1, output: 'late output' }))
  expect(screen.queryByText('late output')).not.toBeInTheDocument()
})
test('closing chat releases pending state and aborts the watcher', async () => {
  await start()
  fireEvent.click(screen.getByRole('button', { name: 'Close' }))
  expect(stream.signal.aborted).toBe(true)
  fireEvent.click(screen.getByRole('button', { name: 'Chat via SSE' }))
  expect(screen.getByPlaceholderText('Message this worker...')).not.toBeDisabled()
})
test('terminal lookup uses refreshed authenticated API callback', async () => {
  const view = await start()
  const renewedApi = jest.fn(async (path, init) => path === '/v1/agent/tasks/task-one'
    ? { data: { result: 'fresh final' } } : api(path, init))
  useTenantApi.mockReturnValue({ apiUrl: '/api/a2a', tenantFetch: renewedApi })
  useSession.mockReturnValue({ data: { accessToken: 'renewed-token' } })
  view.rerender(React.createElement(Workers))
  await act(async () => { stream.onDone('completed'); finish() })
  expect(await screen.findByText('fresh final')).toBeInTheDocument()
  expect(renewedApi).toHaveBeenCalledWith('/v1/agent/tasks/task-one')
})
