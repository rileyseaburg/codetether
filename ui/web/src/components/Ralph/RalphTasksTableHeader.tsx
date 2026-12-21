'use client'

import { ArrowDown, ArrowUp, ArrowUpDown } from 'lucide-react'
import { columns, rowLayout, type Sort } from './ralphTasksTableModel'

// Sort cycle, aria-sort and icons mirror TaskGrid's column headers.
export function RalphTasksTableHeader({
  sort,
  onSort,
}: {
  sort: Sort | undefined
  onSort: (sort: Sort | undefined) => void
}) {
  return (
    <thead className="sticky top-0 z-10 block bg-gray-50 dark:bg-gray-800">
      <tr className={rowLayout}>
        {columns.map(({ key, label, style }) => {
          const direction = sort?.key === key ? sort.direction : undefined
          const Icon =
            direction === 'ascending'
              ? ArrowUp
              : direction
                ? ArrowDown
                : ArrowUpDown
          return (
            <th
              key={key}
              scope="col"
              aria-sort={direction}
              className={`border-b border-gray-200 px-3 py-2 first:pl-5 dark:border-gray-700 ${style}`}
            >
              <button
                type="button"
                title={`Sort tasks by ${label}`}
                className="inline-flex items-center gap-1.5 py-1 text-xs font-semibold hover:text-cyan-700 dark:hover:text-cyan-300"
                onClick={() =>
                  onSort(
                    direction === 'descending'
                      ? undefined
                      : {
                          key,
                          direction:
                            direction === 'ascending'
                              ? 'descending'
                              : 'ascending',
                        },
                  )
                }
              >
                {label}
                <Icon
                  aria-hidden
                  className={`size-3.5 ${direction ? 'text-cyan-600' : 'text-gray-400'}`}
                />
              </button>
            </th>
          )
        })}
      </tr>
    </thead>
  )
}
