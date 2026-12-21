import type { ReactNode } from 'react'
import { ChevronLeft, ChevronRight, ChevronsLeft, ChevronsRight } from 'lucide-react'
import type { BacklogPage } from './tableBacklogModel'

const pageButton =
  'inline-flex size-8 items-center justify-center rounded-md text-sm hover:bg-gray-100 focus-visible:outline-cyan-600 disabled:pointer-events-none disabled:opacity-35 dark:hover:bg-gray-800'
const activeButton = `${pageButton} aria-[current=page]:bg-cyan-700 aria-[current=page]:font-semibold aria-[current=page]:text-white`

type PageButtonProps = { label: string; disabled?: boolean; current?: boolean; onClick: () => void; children: ReactNode }

function PageButton({ label, disabled = false, current = false, onClick, children }: PageButtonProps) {
  return (
    <button type="button" aria-label={label} aria-current={current ? 'page' : undefined} disabled={disabled} onClick={onClick} className={current ? activeButton : pageButton}>
      {children}
    </button>
  )
}

type PagerProps = { page: number; size: number; count: number; total: number; onChange: (change: Partial<BacklogPage>) => void }

/** Mirrors the task grid pager; the parent owns `page` and `size`. */
export function TableBacklogPager({ page, size, count, total, onChange }: PagerProps) {
  const offset = (page - 1) * size
  const last = Math.ceil(total / size)
  const end = Math.min(last, Math.max(5, page + 2))
  const pages = Array.from({ length: Math.min(5, end) }, (_, index) => Math.max(1, end - 4) + index)
  const sizes = [...new Set([10, 25, 50, 100, size])].sort((a, b) => a - b)
  return (
    <nav aria-label="Ticket pagination" className="flex flex-wrap items-center justify-between gap-3 border-t border-gray-200 bg-white px-4 py-3 text-xs text-gray-600 tabular-nums dark:border-gray-700 dark:bg-gray-900 dark:text-gray-300">
      <label className="flex items-center gap-2">
        Rows per page
        <select
          value={size}
          onChange={(event) => onChange({ size: Number(event.target.value) })}
          className="rounded-md border border-gray-200 bg-transparent py-1 pr-7 pl-2 text-sm dark:border-gray-700 dark:bg-gray-900"
        >
          {sizes.map((n) => (
            <option key={n}>{n}</option>
          ))}
        </select>
      </label>
      <span aria-live="polite">
        {count ? `${offset + 1}–${offset + count}` : '0'} of {total}
      </span>
      <div className="flex max-w-full items-center gap-1">
        <PageButton label="First page" disabled={page === 1} onClick={() => onChange({ page: 1 })}>
          <ChevronsLeft className="size-4" />
        </PageButton>
        <PageButton label="Previous page" disabled={page === 1} onClick={() => onChange({ page: page - 1 })}>
          <ChevronLeft className="size-4" />
        </PageButton>
        {pages.map((n) => (
          <PageButton key={n} label={`Page ${n}`} current={page === n} onClick={() => { if (page !== n) onChange({ page: n }) }}>
            {n}
          </PageButton>
        ))}
        <PageButton label="Next page" disabled={page === last} onClick={() => onChange({ page: page + 1 })}>
          <ChevronRight className="size-4" />
        </PageButton>
        <PageButton label="Last page" disabled={page === last} onClick={() => onChange({ page: last })}>
          <ChevronsRight className="size-4" />
        </PageButton>
      </div>
    </nav>
  )
}
