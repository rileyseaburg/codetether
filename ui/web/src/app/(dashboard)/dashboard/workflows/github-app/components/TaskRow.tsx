import Link from 'next/link'
import type { Ref } from 'react'
import { ChevronDown, ChevronRight } from 'lucide-react'
import { Badge } from './Badge'
import {
  dateLabel,
  runnerDetail,
  runnerLabel,
  statusCopy,
  taskRowLayout,
} from './taskHelpers'
import type { WorkflowRun, WorkflowTask } from '../types'

export const taskDetailsId = 'github-app-task-details'

// Same tones as the status pill in dashboard/tasks/TaskGrid.tsx.
const statusColors: Record<string, string> = {
  completed:
    'bg-emerald-50 text-emerald-800 dark:bg-emerald-950 dark:text-emerald-300',
  running: 'bg-blue-50 text-blue-800 dark:bg-blue-950 dark:text-blue-300',
  pending: 'bg-amber-50 text-amber-800 dark:bg-amber-950 dark:text-amber-300',
  failed: 'bg-red-50 text-red-800 dark:bg-red-950 dark:text-red-300',
  assigned:
    'bg-violet-50 text-violet-800 dark:bg-violet-950 dark:text-violet-300',
  queued:
    'bg-violet-50 text-violet-800 dark:bg-violet-950 dark:text-violet-300',
}

function StatusPill({
  status,
  description,
}: {
  status: string
  description?: string
}) {
  return (
    <span
      title={description}
      className={`inline-flex max-w-full items-center gap-1.5 rounded-full px-2 py-1 text-xs font-medium capitalize ${
        statusColors[status] ??
        'bg-gray-100 text-gray-700 dark:bg-gray-800 dark:text-gray-300'
      }`}
    >
      <span className="size-1.5 shrink-0 rounded-full bg-current" />
      <span className="truncate">{status || 'unknown'}</span>
    </span>
  )
}

export function TaskRow({
  task,
  runs,
  open,
  onToggle,
  activeRowRef,
}: {
  task: WorkflowTask
  runs: WorkflowRun[]
  open: boolean
  onToggle: (task: WorkflowTask) => void
  activeRowRef: Ref<HTMLTableRowElement>
}) {
  const Chevron = open ? ChevronDown : ChevronRight
  const title = task.title || 'Untitled task'
  const context = `${task.repo || '—'} #${task.issue_pr || '-'} · ${task.agent_type || '—'}`
  const errorClass =
    task.error_class && task.error_class !== 'none'
      ? task.error_class
      : undefined
  // Columns hidden on narrow screens reappear as a third line under the title.
  const narrowContext = [
    task.route_state,
    runnerLabel(task),
    errorClass,
    dateLabel(task.updated_at, true),
  ]
    .filter(Boolean)
    .join(' · ')
  return (
    <>
      <tr
        ref={open ? activeRowRef : undefined}
        data-task-id={task.id}
        className={`${taskRowLayout} border-b border-gray-100 dark:border-gray-800 [&>td]:px-3 ${
          open
            ? 'bg-cyan-50 dark:bg-cyan-950/50'
            : task.status === 'running'
              ? 'bg-sky-50/40 hover:bg-sky-50 dark:bg-sky-950/20'
              : 'hover:bg-gray-50 dark:hover:bg-gray-800/60'
        }`}
      >
        <td>
          <button
            type="button"
            aria-pressed={open}
            aria-expanded={open}
            aria-controls={open ? taskDetailsId : undefined}
            onClick={() => onToggle(task)}
            className="flex w-full items-center gap-2 py-2.5 text-left focus-visible:outline-cyan-600"
          >
            <Chevron
              aria-hidden
              className="size-4 shrink-0 text-cyan-700 dark:text-cyan-400"
            />
            <span className="min-w-0">
              <span
                title={title}
                className="line-clamp-2 font-medium break-words text-gray-950 dark:text-white"
              >
                {title}
              </span>
              <span
                title={context}
                className="block truncate text-xs text-gray-500 dark:text-gray-400"
              >
                {context}
              </span>
              <span className="block truncate text-xs text-gray-500 sm:hidden dark:text-gray-400">
                {narrowContext}
              </span>
            </span>
          </button>
        </td>
        <td>
          <StatusPill
            status={task.status}
            description={statusCopy(task.status)}
          />
        </td>
        <td className="hidden sm:block">
          <span className="block max-w-full truncate" title={task.route_state}>
            <Badge value={task.route_state} />
          </span>
        </td>
        <td className="hidden md:block">
          <span className="block truncate" title={runnerLabel(task)}>
            {runnerLabel(task)}
          </span>
          <span
            className="block truncate text-xs text-gray-500 dark:text-gray-400"
            title={runnerDetail(task)}
          >
            {runnerDetail(task)}
          </span>
        </td>
        <td
          className="hidden text-xs tabular-nums xl:block"
          title={dateLabel(task.updated_at)}
        >
          {dateLabel(task.updated_at, true)}
        </td>
        <td className="hidden lg:block">
          {errorClass ? (
            <span className="block max-w-full truncate" title={errorClass}>
              <Badge value={errorClass} />
            </span>
          ) : (
            <span className="text-gray-500 dark:text-gray-400">—</span>
          )}
          {task.error ? (
            <div
              className="mt-2 max-w-sm truncate text-xs text-gray-500 dark:text-gray-400"
              title={task.error}
            >
              {task.error}
            </div>
          ) : null}
        </td>
      </tr>
      {open && (
        <tr className="block">
          <td
            colSpan={6}
            className="block border-b border-l-2 border-b-gray-200 border-l-cyan-600 bg-gray-50 p-3 sm:p-4 dark:border-b-gray-700 dark:bg-gray-950"
          >
            <TaskDetails task={task} runs={runs} />
          </td>
        </tr>
      )}
    </>
  )
}

// Expanded row: the full error, runner facts, evidence links and this task's runs.
function TaskDetails({
  task,
  runs,
}: {
  task: WorkflowTask
  runs: WorkflowRun[]
}) {
  const links = evidenceForTask(task)
  const runner = runnerLabel(task)
  const runnerNotes = runnerDetail(task)
  return (
    <div
      id={taskDetailsId}
      className="min-w-0 space-y-4 text-xs leading-5 text-gray-800 dark:text-gray-200"
    >
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="min-w-0">
          <h3 className="text-sm font-semibold break-words text-gray-950 dark:text-white">
            {task.title || 'Untitled task'}
          </h3>
          <Link
            href={`/dashboard/tasks?taskId=${task.id}`}
            className="font-mono break-all text-cyan-700 hover:underline dark:text-cyan-300"
          >
            {task.id}
          </Link>
        </div>
        {links.length ? (
          <ul className="flex flex-wrap gap-2">
            {links.map((link) => (
              <li key={link.label}>
                <a
                  href={link.href}
                  target="_blank"
                  rel="noreferrer"
                  className="rounded-full bg-cyan-50 px-2.5 py-1 text-[11px] font-semibold text-cyan-700 ring-1 ring-cyan-100 hover:bg-cyan-100 dark:bg-cyan-950 dark:text-cyan-300 dark:ring-cyan-900"
                >
                  {link.label}
                </a>
              </li>
            ))}
          </ul>
        ) : null}
      </div>
      {task.error ? (
        <section
          role="alert"
          className="rounded-lg border border-red-200 bg-red-50 p-3 dark:border-red-900 dark:bg-red-950/30"
        >
          <h4 className="text-sm font-semibold text-red-800 dark:text-red-200">
            Task needs attention
            {task.error_class && task.error_class !== 'none' ? (
              <span className="ml-2 font-mono text-xs font-normal">
                {task.error_class}
              </span>
            ) : null}
          </h4>
          <p className="mt-1 break-words whitespace-pre-wrap text-red-700 dark:text-red-300">
            {task.error}
          </p>
        </section>
      ) : null}
      <div className="grid gap-4 lg:grid-cols-2">
        <section aria-labelledby={`${taskDetailsId}-facts`}>
          <h4
            id={`${taskDetailsId}-facts`}
            className="mb-2 text-sm font-semibold text-gray-950 dark:text-white"
          >
            Task
          </h4>
          <dl className="space-y-2">
            <Fact label="Status" value={statusCopy(task.status)} />
            <Fact label="Route" value={task.route_state} />
            <Fact
              label="Repository"
              value={
                task.repo ? `${task.repo} #${task.issue_pr || '-'}` : undefined
              }
            />
            <Fact label="Agent type" value={task.agent_type} />
            <Fact label="Runner" value={runner !== '-' ? runner : undefined} />
            <Fact
              label="Runner detail"
              value={runnerNotes !== '-' ? runnerNotes : undefined}
            />
            <Fact label="Worker ID" value={task.worker_id} />
            <Fact label="Target agent" value={task.target_agent_name} />
            <Fact label="Target worker" value={task.target_worker_id} />
            <Fact label="Commit" value={task.commit_sha} />
            <Fact
              label="Updated"
              value={task.updated_at ? dateLabel(task.updated_at) : undefined}
            />
          </dl>
        </section>
        <section aria-labelledby={`${taskDetailsId}-runs`}>
          <h4
            id={`${taskDetailsId}-runs`}
            className="mb-2 text-sm font-semibold text-gray-950 dark:text-white"
          >
            Runs{runs.length ? ` (${runs.length})` : ''}
          </h4>
          {runs.length ? (
            <ul className="space-y-2">
              {runs.map((run) => (
                <li
                  key={run.run_id}
                  className="rounded-lg border border-gray-200 bg-white p-3 dark:border-gray-800 dark:bg-gray-900"
                >
                  <div className="flex flex-wrap items-center gap-2">
                    <StatusPill status={run.status} />
                    <span className="font-mono text-xs font-semibold break-all text-gray-700 dark:text-gray-200">
                      {run.run_id}
                    </span>
                  </div>
                  <dl className="mt-2 space-y-1">
                    <Fact label="Lease owner" value={run.lease_owner} />
                    <Fact
                      label="Lease expires"
                      value={
                        run.lease_expires_at
                          ? dateLabel(run.lease_expires_at)
                          : undefined
                      }
                    />
                    <Fact
                      label="Completed"
                      value={
                        run.completed_at
                          ? dateLabel(run.completed_at)
                          : undefined
                      }
                    />
                  </dl>
                  {run.last_error ? (
                    <p className="mt-2 rounded bg-rose-50 p-2 break-words whitespace-pre-wrap text-rose-700 dark:bg-rose-950/30 dark:text-rose-300">
                      {run.last_error}
                    </p>
                  ) : null}
                </li>
              ))}
            </ul>
          ) : (
            <p className="text-gray-500 dark:text-gray-400">
              No task_run rows recorded for this task.
            </p>
          )}
        </section>
      </div>
    </div>
  )
}

function Fact({ label, value }: { label: string; value?: string }) {
  if (!value?.trim()) return null
  return (
    <div className="grid grid-cols-[7rem_minmax(0,1fr)] gap-2">
      <dt className="text-gray-500 dark:text-gray-400">{label}</dt>
      <dd className="break-words">{value}</dd>
    </div>
  )
}

function evidenceForTask(task: WorkflowTask) {
  const links: Array<{ label: string; href: string }> = []
  const githubUrl = task.pr_url || task.url
  if (githubUrl) links.push({ label: 'Open PR', href: githubUrl })
  if (task.evidence_url)
    links.push({ label: 'Evidence', href: task.evidence_url })
  if (task.session_id) {
    links.push({
      label: 'Agent session',
      href: `/dashboard/tasks?sessionId=${task.session_id}`,
    })
  }
  return links
}
