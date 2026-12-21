const React = require('react')
const { render, screen, fireEvent, cleanup, within } = require('@testing-library/react')
jest.mock('next/link', () => ({
  __esModule: true,
  default: React.forwardRef(function MockLink(props, ref) {
    return React.createElement('a', {
      ...props,
      ref,
      onClick: (event) => {
        props.onClick?.(event)
        event.preventDefault()
      },
    })
  }),
}))
const mockContext = {
  data: null,
  error: null,
  loading: false,
  repos: '',
  autoRefresh: false,
  setRepos: jest.fn(),
  setAutoRefresh: jest.fn(),
  load: jest.fn(),
}
jest.mock('@/app/(dashboard)/dashboard/workflows/github-app/GithubAppWorkflowsContext', () => ({
  useGithubAppWorkflows: () => mockContext,
}))
// TaskGrid.tsx (imported for TaskPager) loads the generated API client.
jest.mock('@/lib/api', () => ({ getWorkerV1AgentWorkersWorkerIdGet: jest.fn() }))
const { TasksTable } = require('@/app/(dashboard)/dashboard/workflows/github-app/components/TasksTable')

const fullError = 'remote branch develop not found in origin\nsecond line'
const tasks = [
  {
    id: 't-1',
    status: 'running',
    title: 'Fix login redirect',
    agent_type: 'build',
    updated_at: '2026-01-02T03:04:00Z',
    repo: 'acme/web',
    issue_pr: '12',
    route_state: 'claimed',
    error: '',
    error_class: 'none',
    worker_id: 'w-1',
    worker_name: 'forgejo-worker-1',
    worker_status: 'online',
    worker_last_seen: '2026-01-02T03:03:00Z',
    session_id: 's-1',
    pr_url: 'https://github.com/acme/web/pull/13',
    evidence_url: 'https://example.test/evidence/1',
    commit_sha: 'abc123',
  },
  {
    id: 't-2',
    status: 'failed',
    title: 'Retry flaky suite',
    agent_type: 'test',
    updated_at: '2026-01-03T03:04:00Z',
    repo: 'acme/api',
    issue_pr: '7',
    route_state: 'pending',
    error: fullError,
    error_class: 'missing_branch',
    target_agent_name: 'ci-agent',
    target_worker_id: 'w-2',
  },
  {
    id: 't-3',
    status: 'completed',
    title: '',
    agent_type: 'review',
    updated_at: '2026-01-01T03:04:00Z',
    repo: 'acme/docs',
    issue_pr: '',
    route_state: 'done',
    error: '',
    error_class: 'none',
  },
]
const runs = [
  {
    run_id: 'r-1',
    task_id: 't-1',
    status: 'running',
    lease_owner: 'forgejo-worker-1',
    lease_expires_at: '2026-01-02T03:14:00Z',
    error_class: 'none',
  },
  {
    run_id: 'r-2',
    task_id: 't-2',
    status: 'failed',
    lease_owner: 'ci-agent',
    completed_at: '2026-01-03T03:04:00Z',
    last_error: 'remote branch develop not found in origin',
    error_class: 'missing_branch',
  },
]

function response(overrides = {}) {
  return {
    generated_at: '2026-01-03T00:00:00Z',
    totals: {},
    route_states: {},
    failure_classes: {},
    workflows: [],
    tasks,
    runs,
    ...overrides,
  }
}

function renderTable(overrides = {}) {
  mockContext.data = response(overrides)
  return render(React.createElement(TasksTable))
}

const table = () => screen.getByRole('table', { name: 'GitHub App agent tasks' })
const tbody = () => table().querySelector('tbody')
const row = (id) => tbody().querySelector(`[data-task-id="${id}"]`)
const rowIds = () => within(tbody()).getAllByRole('row').map((tr) => tr.getAttribute('data-task-id'))
const pager = () => screen.getByRole('navigation', { name: 'Task pagination' })
const toggle = (id) => within(row(id)).getByRole('button')
const details = () => document.getElementById('github-app-task-details')
const manyTasks = () =>
  Array.from({ length: 12 }, (_, index) => ({
    id: `p-${index + 1}`,
    status: 'pending',
    title: `Task ${index + 1}`,
    route_state: 'queued',
    error_class: 'none',
    updated_at: '2026-01-01T00:00:00Z',
  }))

afterEach(cleanup)

test('renders a sticky-header grid with Task, Status, Route, Runner, Updated and Error columns', () => {
  renderTable()
  expect(
    within(table()).getAllByRole('columnheader').map((th) => th.textContent.trim()),
  ).toEqual(['Task', 'Status', 'Route', 'Runner', 'Updated', 'Error'])
  expect(table().querySelector('thead')).toHaveClass('sticky', 'top-0')
  const headerRow = table().querySelector('thead tr')
  expect(headerRow.className).toMatch(/\bgrid\b/)
  expect(headerRow.className).toMatch(/grid-cols-\[/)
  expect(rowIds()).toEqual(['t-1', 't-2', 't-3'])
  // Header and body rows share the responsive grid template.
  for (const tr of within(tbody()).getAllByRole('row')) {
    expect(tr.tagName).toBe('TR')
    for (const className of headerRow.classList) expect(tr.classList).toContain(className)
  }

  const running = within(row('t-1'))
  expect(running.getByText('Fix login redirect')).toBeInTheDocument()
  expect(running.getByText('acme/web #12 · build')).toBeInTheDocument()
  const pill = running.getByText('running')
  expect(pill.parentElement).toHaveAttribute('title', 'Agent is actively working')
  expect(pill.parentElement.className).toMatch(/\bcapitalize\b/)
  expect(pill.parentElement.className).toMatch(/\brounded-full\b/)
  expect(running.getByText('claimed')).toBeInTheDocument()
  expect(running.getByText('forgejo-worker-1', { selector: 'span.block.truncate' })).toBeInTheDocument()
  expect(running.getByText(/^online · seen /)).toBeInTheDocument()
  expect(running.getByTitle(new Date('2026-01-02T03:04:00Z').toLocaleString())).toBeInTheDocument()
  expect(running.getByText('—')).toBeInTheDocument()
  // Columns hidden below sm reappear as a narrow-only third line (no 'none' error class).
  const narrow = running.getByText(/^claimed · forgejo-worker-1 · /)
  expect(narrow).toHaveClass('sm:hidden')
  expect(narrow.textContent).not.toContain('none')

  const failed = within(row('t-2'))
  expect(failed.getByText('missing_branch')).toBeInTheDocument()
  expect(failed.getByText('remote branch develop not found in origin second line')).toHaveAttribute(
    'title',
    fullError,
  )
  expect(failed.getByText(/^pending · ci-agent · missing_branch · /)).toHaveClass(
    'sm:hidden',
  )
  expect(within(row('t-3')).getByText('Untitled task')).toBeInTheDocument()
  expect(screen.queryByText('No recent GitHub App task rows found.')).toBeNull()
})

test('shows an empty row and no pager when there are no tasks', () => {
  renderTable({ tasks: [], runs: [] })
  const body = tbody()
  expect(within(body).getAllByRole('row')).toHaveLength(1)
  expect(body).toHaveTextContent('No recent GitHub App task rows found.')
  expect(screen.queryByRole('navigation', { name: 'Task pagination' })).toBeNull()
})

test('sorts from the header and cycles ascending, descending, then unsorted', () => {
  renderTable()
  const header = screen.getByRole('columnheader', { name: 'Status' })
  expect(header).not.toHaveAttribute('aria-sort')
  const button = within(header).getByRole('button', { name: 'Status' })
  expect(button).toHaveAttribute('title', 'Sort tasks by Status')

  fireEvent.click(button)
  expect(header).toHaveAttribute('aria-sort', 'ascending')
  expect(rowIds()).toEqual(['t-3', 't-2', 't-1'])
  fireEvent.click(button)
  expect(header).toHaveAttribute('aria-sort', 'descending')
  expect(rowIds()).toEqual(['t-1', 't-2', 't-3'])
  fireEvent.click(button)
  expect(header).not.toHaveAttribute('aria-sort')
  expect(rowIds()).toEqual(['t-1', 't-2', 't-3'])

  fireEvent.click(screen.getByRole('button', { name: 'Updated' }))
  expect(screen.getByRole('columnheader', { name: 'Updated' })).toHaveAttribute('aria-sort', 'ascending')
  expect(rowIds()).toEqual(['t-3', 't-1', 't-2'])

  // Runner without a worker ('-') sorts before named runners.
  fireEvent.click(screen.getByRole('button', { name: 'Runner' }))
  expect(rowIds()).toEqual(['t-3', 't-2', 't-1'])
})

test('sorts tasks with a missing or invalid updated_at first', () => {
  renderTable({
    tasks: [
      { id: 'd-1', status: 'pending', route_state: 'routed', error_class: 'none' },
      {
        id: 'd-2',
        status: 'pending',
        route_state: 'routed',
        error_class: 'none',
        updated_at: '2026-01-02T03:04:00Z',
      },
      {
        id: 'd-3',
        status: 'pending',
        route_state: 'routed',
        error_class: 'none',
        updated_at: 'not a date',
      },
    ],
    runs: [],
  })
  fireEvent.click(screen.getByRole('button', { name: 'Updated' }))
  expect(rowIds()).toEqual(['d-1', 'd-3', 'd-2'])
})

test('expands a row to show the full error, runner facts, evidence links and only its own runs', () => {
  renderTable()
  expect(toggle('t-2')).toHaveAttribute('aria-expanded', 'false')
  expect(details()).toBeNull()

  fireEvent.click(toggle('t-2'))
  expect(toggle('t-2')).toHaveAttribute('aria-expanded', 'true')
  expect(toggle('t-2')).toHaveAttribute('aria-controls', 'github-app-task-details')
  expect(details()).toBeInTheDocument()
  // The detail row follows the open row directly.
  expect(row('t-2').nextElementSibling).toContainElement(details())
  expect(within(details()).getByRole('alert')).toHaveTextContent(
    'remote branch develop not found in origin second line',
  )
  expect(within(details()).getByRole('link', { name: 't-2' })).toHaveAttribute(
    'href',
    '/dashboard/tasks?taskId=t-2',
  )
  expect(details()).toHaveTextContent('ci-agent')
  expect(details()).toHaveTextContent('w-2')
  expect(details()).toHaveTextContent('r-2')
  expect(details()).not.toHaveTextContent('r-1')
  expect(details()).not.toHaveTextContent('forgejo-worker-1')
  expect(details()).toHaveTextContent(
    'Retry flaky suite',
    'Needs retry or triage',
    'Lease owner',
  )

  fireEvent.click(toggle('t-2'))
  expect(details()).toBeNull()

  fireEvent.click(toggle('t-1'))
  expect(within(details()).getByRole('link', { name: 'Open PR' })).toHaveAttribute(
    'href',
    'https://github.com/acme/web/pull/13',
  )
  expect(within(details()).getByRole('link', { name: 'Evidence' })).toHaveAttribute(
    'href',
    'https://example.test/evidence/1',
  )
  expect(within(details()).getByRole('link', { name: 'Agent session' })).toHaveAttribute(
    'href',
    '/dashboard/tasks?sessionId=s-1',
  )
  expect(details()).toHaveTextContent('r-1')
  expect(details()).not.toHaveTextContent('r-2')
  expect(details()).toHaveTextContent(
    'acme/web #12',
    'w-1',
    'abc123',
    'claimed',
    'Agent is actively working',
    'online · seen ',
  )
  // Only one row is expanded at a time.
  expect(row('t-2').nextElementSibling).not.toContainElement(details())

  fireEvent.click(toggle('t-3'))
  expect(details()).toHaveTextContent('No task_run rows recorded for this task.')
})

test('does not re-expand a task that left and rejoined the refreshed data', () => {
  const view = renderTable()
  fireEvent.click(toggle('t-2'))
  expect(details()).toBeInTheDocument()

  mockContext.data = response({ tasks: tasks.filter((task) => task.id !== 't-2') })
  view.rerender(React.createElement(TasksTable))
  expect(row('t-2')).toBeNull()

  mockContext.data = response()
  view.rerender(React.createElement(TasksTable))
  expect(row('t-2')).toBeInTheDocument()
  expect(details()).toBeNull()
})

test('uses the neutral pill for unmapped or empty statuses and colors queued', () => {
  renderTable({
    tasks: [
      { id: 'c-1', status: 'cancelled', route_state: 'routed', error_class: 'none' },
      { id: 'c-2', status: '', route_state: 'routed', error_class: 'none' },
      { id: 'c-3', status: 'queued', route_state: 'routed', error_class: 'none' },
    ],
    runs: [],
  })
  const cancelled = within(row('c-1')).getByText('cancelled').parentElement
  expect(cancelled.className).toMatch(/\bbg-gray-100\b/)
  expect(cancelled).toHaveAttribute('title', 'cancelled')
  const unknown = within(row('c-2')).getByText('unknown').parentElement
  expect(unknown.className).toMatch(/\bbg-gray-100\b/)
  expect(unknown).toHaveAttribute('title', 'Unknown state')
  expect(within(row('c-3')).getByText('queued').parentElement.className).toMatch(
    /\bbg-violet-50\b/,
  )
})

test('pages rows with TaskPager and returns to the first page when sorting', () => {
  const many = manyTasks()
  renderTable({ tasks: many, runs: [] })
  expect(pager()).toHaveTextContent('1–10 of 12')
  expect(rowIds()).toEqual(many.slice(0, 10).map((task) => task.id))

  fireEvent.click(toggle('p-1'))
  expect(details()).toBeInTheDocument()
  fireEvent.click(within(pager()).getByRole('button', { name: 'Page 2' }))
  expect(rowIds()).toEqual(['p-11', 'p-12'])
  expect(pager()).toHaveTextContent('11–12 of 12')
  expect(within(pager()).getByRole('button', { name: 'Page 2' })).toHaveAttribute('aria-current', 'page')
  expect(details()).toBeNull()

  fireEvent.click(screen.getByRole('button', { name: 'Task' }))
  expect(screen.getByRole('columnheader', { name: 'Task' })).toHaveAttribute('aria-sort', 'ascending')
  // Numeric collation keeps Task 2 before Task 10.
  expect(rowIds()).toEqual(many.map((task) => task.id).slice(0, 10))

  // Changing the sort also collapses an open row.
  fireEvent.click(toggle('p-3'))
  expect(details()).toBeInTheDocument()
  fireEvent.click(screen.getByRole('button', { name: 'Status' }))
  expect(details()).toBeNull()
  expect(within(pager()).getByRole('button', { name: 'Page 1' })).toHaveAttribute(
    'aria-current',
    'page',
  )

  fireEvent.change(screen.getByLabelText('Rows per page'), { target: { value: '25' } })
  expect(rowIds()).toHaveLength(12)
  expect(pager()).toHaveTextContent('1–12 of 12')
})

test('clamps to the last page when refreshed data shrinks', () => {
  const many = manyTasks()
  const view = renderTable({ tasks: many, runs: [] })
  fireEvent.click(within(pager()).getByRole('button', { name: 'Page 2' }))
  expect(within(pager()).getByRole('button', { name: 'Page 2' })).toHaveAttribute('aria-current', 'page')

  mockContext.data = response({ tasks: many.slice(0, 5), runs: [] })
  view.rerender(React.createElement(TasksTable))
  expect(rowIds()).toEqual(['p-1', 'p-2', 'p-3', 'p-4', 'p-5'])
  expect(pager()).toHaveTextContent('1–5 of 5')
  expect(within(pager()).getByRole('button', { name: 'Page 1' })).toHaveAttribute('aria-current', 'page')
  expect(within(pager()).getByRole('button', { name: 'Next page' })).toBeDisabled()
})
