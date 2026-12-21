const React = require('react')
const { fireEvent, render, screen, within } = require('@testing-library/react')
const {
  TableBacklogView,
} = require('../src/app/(dashboard)/dashboard/boards/[boardKey]/components/TableBacklogView')

const h = React.createElement
const board = {
  id: 'board-1',
  name: 'Platform',
  columns: [
    { id: 'col-open', name: 'To do', category: 'backlog' },
    { id: 'col-doing', name: 'In progress', category: 'in_progress' },
  ],
}

function makeTicket(number, overrides = {}) {
  return {
    id: `ticket-${number}`,
    board_id: 'board-1',
    column_id: 'col-open',
    ticket_key: `ENG-${number}`,
    ticket_type: 'task',
    title: `Ticket ${number}`,
    priority: number,
    forgejo_links: [],
    ...overrides,
  }
}

const pullRequests = (count) =>
  Array.from({ length: count }, (_, index) => ({ id: `pr-${index}`, link_type: 'pull_request' }))

const labels = [
  'Key',
  'Title',
  'Type',
  'Priority',
  'Column / category',
  'Assigned / claimed agent',
  'Forgejo PRs',
]
// A column leaves the grid until its breakpoint, so header and body cells must hide in step with the tracks.
const hiding = ['', '', 'hidden md:block', 'hidden sm:block', 'hidden lg:block', 'hidden xl:block', 'hidden 2xl:block']
const breakpoints = ['', 'sm', 'md', 'lg', 'xl', '2xl']

function trackCount(layout, breakpoint) {
  const prefix = breakpoint ? `${breakpoint}:` : ''
  const match = layout.match(new RegExp(`(?:^| )${prefix}grid-cols-\\[([^\\]]+)\\]`))
  if (!match) throw new Error(`Missing ${breakpoint || 'base'} grid template in: ${layout}`)
  return match[1].split('_').length
}

// Tailwind breakpoints cascade: `hidden sm:block` is visible from sm upward, not only at sm.
function visibleColumns(breakpoint) {
  const rank = breakpoints.indexOf(breakpoint)
  return hiding.filter((style) => {
    if (!style.includes('hidden')) return true
    const show = style.split(' ').find((className) => className.endsWith(':block'))
    return show ? breakpoints.indexOf(show.slice(0, -':block'.length)) <= rank : false
  }).length
}

function expectClasses(element, classes) {
  const actual = element.className.split(' ')
  for (const className of classes.split(' ').filter(Boolean)) expect(actual).toContain(className)
}

const rowKeys = (container) =>
  [...container.querySelectorAll('tbody tr > th[scope="row"]')].map((cell) => cell.textContent)

const noSelect = () => {}

function renderView(tickets, extra = {}) {
  return render(h(TableBacklogView, { board, tickets, onSelect: noSelect, ...extra }))
}

function sortButton(label) {
  return within(screen.getByRole('columnheader', { name: label })).getByRole('button', {
    name: label,
  })
}

describe('TableBacklogView grid layout', () => {
  it('renders a sticky header over block table sections whose rows share one responsive grid layout', () => {
    const { container } = renderView([makeTicket(1), makeTicket(2)])
    const table = screen.getByRole('table', { name: 'Platform ticket backlog' })
    expectClasses(table.querySelector('thead'), 'sticky top-0 z-10 block')
    expectClasses(table, 'block w-full text-left text-sm')
    expectClasses(table.querySelector('tbody'), 'block')
    const headerRow = table.querySelector('thead tr')
    const rows = container.querySelectorAll('tbody tr')
    expect(rows).toHaveLength(2)
    for (const row of rows) expect(row.className).toContain(headerRow.className)
  })

  it('keeps all seven columns in order and hides header and body cells in step with the grid tracks', () => {
    const { container } = renderView([makeTicket(1), makeTicket(2)])
    const table = screen.getByRole('table')
    const headers = within(table).getAllByRole('columnheader')
    expect(headers.map((header) => header.textContent)).toEqual(labels)
    const layout = table.querySelector('thead tr').className
    for (const breakpoint of breakpoints) {
      expect(trackCount(layout, breakpoint)).toBe(visibleColumns(breakpoint))
    }
    headers.forEach((header, index) => expectClasses(header, hiding[index]))
    for (const row of container.querySelectorAll('tbody tr')) {
      const cells = [...row.children]
      expect(cells.map((cell) => cell.tagName)).toEqual(['TH', 'TD', 'TD', 'TD', 'TD', 'TD', 'TD'])
      cells.forEach((cell, index) => expectClasses(cell, hiding[index]))
    }
  })
})

describe('TableBacklogView sorting', () => {
  it('cycles each column through ascending, descending and unsorted like the task grid', () => {
    const tickets = [
      makeTicket(10, { priority: 3 }),
      makeTicket(2, { priority: 1 }),
      makeTicket(1, { priority: 2 }),
    ]
    const { container } = renderView(tickets)
    const header = screen.getByRole('columnheader', { name: 'Priority' })
    const button = sortButton('Priority')
    expect(button).toHaveAttribute('title', 'Sort this page by Priority')
    expect(button.querySelector('svg')).toHaveAttribute('aria-hidden', 'true')
    expect(header).not.toHaveAttribute('aria-sort')
    expect(rowKeys(container)).toEqual(['ENG-10', 'ENG-2', 'ENG-1'])

    fireEvent.click(button)
    expect(header).toHaveAttribute('aria-sort', 'ascending')
    expect(rowKeys(container)).toEqual(['ENG-2', 'ENG-1', 'ENG-10'])

    fireEvent.click(button)
    expect(header).toHaveAttribute('aria-sort', 'descending')
    expect(rowKeys(container)).toEqual(['ENG-10', 'ENG-1', 'ENG-2'])

    fireEvent.click(button)
    expect(header).not.toHaveAttribute('aria-sort')
    expect(rowKeys(container)).toEqual(['ENG-10', 'ENG-2', 'ENG-1'])
  })

  it('compares keys with numeric collation, PR counts numerically and columns by their label', () => {
    const tickets = [
      makeTicket(1, {
        priority: 0,
        forgejo_links: [...pullRequests(2), { id: 'issue-1', link_type: 'issue' }],
      }),
      makeTicket(10, { priority: 0, column_id: 'col-doing', forgejo_links: [] }),
      makeTicket(2, { priority: 0, forgejo_links: pullRequests(1) }),
    ]
    const { container } = renderView(tickets)

    fireEvent.click(sortButton('Key'))
    expect(rowKeys(container)).toEqual(['ENG-1', 'ENG-2', 'ENG-10'])

    fireEvent.click(sortButton('Forgejo PRs'))
    expect(rowKeys(container)).toEqual(['ENG-10', 'ENG-2', 'ENG-1'])

    fireEvent.click(sortButton('Column / category'))
    expect(rowKeys(container)).toEqual(['ENG-10', 'ENG-1', 'ENG-2'])
  })
})

describe('TableBacklogView selection', () => {
  it('selects through the key button and through the row, each exactly once', () => {
    const onSelect = jest.fn()
    render(
      h(TableBacklogView, {
        board,
        tickets: [makeTicket(1), makeTicket(2)],
        onSelect,
      }),
    )
    const key = screen.getByRole('button', { name: 'ENG-1' })
    expect(key).toHaveAttribute('type', 'button')
    fireEvent.click(key)
    expect(onSelect).toHaveBeenCalledTimes(1)
    expect(onSelect.mock.calls[0][0]).toMatchObject({ id: 'ticket-1' })
    fireEvent.click(screen.getByText('Ticket 2'))
    expect(onSelect).toHaveBeenCalledTimes(2)
    expect(onSelect.mock.calls[1][0]).toMatchObject({ id: 'ticket-2' })
  })

  it('shows the empty state without a pager', () => {
    renderView([])
    expect(screen.getByText('No tickets in this backlog.')).toBeInTheDocument()
    expect(screen.queryByRole('navigation')).toBeNull()
  })
})

describe('TableBacklogView pagination', () => {
  const tickets = [1, 2, 3, 4, 5].map((number) => makeTicket(number))

  it('is opt-in: without a pagination prop every ticket renders and no pager exists', () => {
    const { container } = renderView(tickets)
    expect(rowKeys(container)).toEqual(['ENG-1', 'ENG-2', 'ENG-3', 'ENG-4', 'ENG-5'])
    expect(screen.queryByRole('navigation')).toBeNull()
  })

  it('pages the local backlog, reports page and size changes, and disables exhausted controls', () => {
    const onChange = jest.fn()
    const { container, rerender } = renderView(tickets, {
      pagination: { page: 1, size: 2, onChange },
    })
    expect(rowKeys(container)).toEqual(['ENG-1', 'ENG-2'])
    let nav = screen.getByRole('navigation', { name: 'Ticket pagination' })
    expect(within(nav).getByText(/1–2 of 5/)).toBeInTheDocument()
    expect(within(nav).getByRole('button', { name: 'First page' })).toBeDisabled()
    expect(within(nav).getByRole('button', { name: 'Previous page' })).toBeDisabled()
    expect(within(nav).getByRole('button', { name: 'Page 1' })).toHaveAttribute('aria-current', 'page')
    expect(within(nav).getByRole('button', { name: 'Next page' })).toBeEnabled()
    expect(within(nav).getByRole('button', { name: 'Last page' })).toBeEnabled()

    fireEvent.click(within(nav).getByRole('button', { name: 'Next page' }))
    expect(onChange).toHaveBeenLastCalledWith({ page: 2 })

    const select = within(nav).getByRole('combobox')
    expect([...select.options].map((option) => option.textContent)).toEqual(
      expect.arrayContaining(['10', '25', '50', '100']),
    )
    fireEvent.change(select, { target: { value: '25' } })
    expect(onChange).toHaveBeenLastCalledWith({ size: 25 })

    rerender(
      h(TableBacklogView, {
        board,
        tickets,
        onSelect: noSelect,
        pagination: { page: 3, size: 2, onChange },
      }),
    )
    expect(rowKeys(container)).toEqual(['ENG-5'])
    nav = screen.getByRole('navigation', { name: 'Ticket pagination' })
    expect(within(nav).getByText(/5–5 of 5/)).toBeInTheDocument()
    expect(within(nav).getByRole('button', { name: 'Next page' })).toBeDisabled()
    expect(within(nav).getByRole('button', { name: 'Last page' })).toBeDisabled()
    expect(within(nav).getByRole('button', { name: 'First page' })).toBeEnabled()
  })

  it('applies the active sort before paging', () => {
    const { container } = renderView(tickets, {
      pagination: { page: 1, size: 2, onChange: jest.fn() },
    })
    fireEvent.click(sortButton('Priority'))
    fireEvent.click(sortButton('Priority'))
    expect(rowKeys(container)).toEqual(['ENG-5', 'ENG-4'])
  })

  it('resets the scroller to the top when the page or the sort changes', () => {
    const onChange = jest.fn()
    const pagination = { page: 1, size: 2, onChange }
    const { container, rerender } = renderView(tickets, { pagination })
    const scroller = () => container.querySelector('div.overflow-auto')
    expect(scroller()).not.toBeNull()

    scroller().scrollTop = 50
    expect(scroller().scrollTop).toBe(50)
    rerender(
      h(TableBacklogView, {
        board,
        tickets,
        onSelect: noSelect,
        pagination: { ...pagination, page: 2 },
      }),
    )
    expect(scroller().scrollTop).toBe(0)

    scroller().scrollTop = 50
    expect(scroller().scrollTop).toBe(50)
    fireEvent.click(sortButton('Priority'))
    expect(scroller().scrollTop).toBe(0)
  })

  it('clamps to the last page when the backlog shrinks beneath the current page', () => {
    const pagination = { page: 3, size: 2, onChange: jest.fn() }
    const { container, rerender } = renderView(tickets, { pagination })
    expect(rowKeys(container)).toEqual(['ENG-5'])
    rerender(
      h(TableBacklogView, {
        board,
        tickets: tickets.slice(0, 2),
        onSelect: noSelect,
        pagination,
      }),
    )
    expect(rowKeys(container)).toEqual(['ENG-1', 'ENG-2'])
    expect(within(screen.getByRole('navigation')).getByText(/1–2 of 2/)).toBeInTheDocument()
  })

  it('renders server-paged tickets as-is when a total is supplied', () => {
    const onChange = jest.fn()
    const { container } = renderView(tickets.slice(0, 2), {
      pagination: { page: 1, size: 2, total: 40, onChange },
    })
    expect(rowKeys(container)).toEqual(['ENG-1', 'ENG-2'])
    const nav = screen.getByRole('navigation', { name: 'Ticket pagination' })
    expect(within(nav).getByText(/1–2 of 40/)).toBeInTheDocument()
    expect(within(nav).getByRole('button', { name: 'Last page' })).toBeEnabled()
    fireEvent.click(within(nav).getByRole('button', { name: 'Last page' }))
    expect(onChange).toHaveBeenLastCalledWith({ page: 20 })
  })
})
