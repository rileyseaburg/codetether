'use client';

import { useEffect, useMemo, useRef, useState } from 'react';
import Link from 'next/link';
import {
  ArrowDown,
  ArrowUp,
  ArrowUpDown,
  Calendar,
  ChevronLeft,
  ChevronRight,
  ChevronsLeft,
  ChevronsRight,
  Clock,
  Edit,
  Pause,
  Play,
  Plus,
  RefreshCw,
  Search,
  Trash2,
} from 'lucide-react';
import { useTenantApi } from '@/hooks/useTenantApi';

interface Cronjob {
  id: string;
  name: string;
  description: string | null;
  cron_expression: string;
  enabled: boolean;
  last_run_at: string | null;
  next_run_at: string | null;
  run_count: number;
  error_count: number;
  created_at: string;
}

type Pager = {
  page: number;
  size: number;
};

// Sortable columns. `style` hides a header at the widths where the row layout
// drops that column, the same way dashboard/tasks/TaskGrid.tsx does.
const columns = [
  { label: 'Name', key: 'name', style: '' },
  { label: 'Schedule', key: 'cron_expression', style: 'hidden sm:block' },
  { label: 'Status', key: 'status', style: '' },
  { label: 'Last run', key: 'last_run_at', style: 'hidden md:block' },
  { label: 'Next run', key: 'next_run_at', style: 'hidden xl:block' },
  { label: 'Runs', key: 'run_count', style: 'hidden 2xl:block' },
] as const;

type SortKey = (typeof columns)[number]['key'];

type Sort = {
  key: SortKey;
  direction: 'ascending' | 'descending';
};

// Status pill colours mirror dashboard/tasks/TaskGrid.tsx.
const statusColors: Record<string, string> = {
  enabled:
    'bg-emerald-50 text-emerald-800 dark:bg-emerald-950 dark:text-emerald-300',
  disabled:
    'bg-gray-100 text-gray-700 dark:bg-gray-800 dark:text-gray-300',
};

const errorColors =
  'bg-red-50 text-red-800 dark:bg-red-950 dark:text-red-300';

// Hidden columns stay out of the layout. Name and Status are always shown;
// Schedule joins at sm, Last run at md, Next run at xl and Runs at 2xl.
// Below lg the actions cell spans the full row so every action stays reachable.
const rowLayout =
  'grid items-center grid-cols-[1fr_8rem] sm:grid-cols-[1fr_11rem_8rem] md:grid-cols-[1fr_11rem_8rem_11rem] lg:grid-cols-[1fr_15%_8rem_16%_16rem] xl:grid-cols-[1fr_13%_8rem_14%_14%_16rem] 2xl:grid-cols-[1fr_12%_8rem_13%_13%_7rem_16rem] [&>*]:min-w-0';

export default function CronjobsPage() {
  const { tenantFetch } = useTenantApi();
  const [jobs, setJobs] = useState<Cronjob[]>([]);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [activeAction, setActiveAction] = useState<string | null>(null);
  const [query, setQuery] = useState('');
  const [statusFilter, setStatusFilter] = useState<'all' | 'enabled' | 'disabled' | 'attention'>('all');
  const [sort, setSort] = useState<Sort>();
  const [pager, setPager] = useState<Pager>({ page: 1, size: 10 });

  useEffect(() => {
    void fetchJobs(true);
  }, []);

  async function fetchJobs(showSpinner = false) {
    if (showSpinner) {
      setRefreshing(true);
    }

    try {
      const { data, error } = await tenantFetch<{ items?: Cronjob[] }>('/v1/cronjobs');
      if (error) throw new Error(error);
      setJobs(data?.items || []);
      setError(null);
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to load cronjobs');
    } finally {
      setLoading(false);
      if (showSpinner) {
        setRefreshing(false);
      }
    }
  }

  async function toggleJob(id: string) {
    setActiveAction(`toggle:${id}`);
    setActionError(null);

    try {
      const { error } = await tenantFetch(`/v1/cronjobs/${id}/toggle`, {
        method: 'POST',
      });
      if (error) throw new Error(error);
      await fetchJobs();
    } catch (err) {
      setActionError(err instanceof Error ? err.message : 'Failed to toggle');
    } finally {
      setActiveAction(null);
    }
  }

  async function triggerJob(id: string) {
    setActiveAction(`trigger:${id}`);
    setActionError(null);

    try {
      const { error } = await tenantFetch(`/v1/cronjobs/${id}/trigger`, {
        method: 'POST',
      });
      if (error) throw new Error(error);
      await fetchJobs();
    } catch (err) {
      setActionError(err instanceof Error ? err.message : 'Failed to trigger');
    } finally {
      setActiveAction(null);
    }
  }

  async function deleteJob(id: string, name: string) {
    if (!confirm(`Delete "${name}"? This cannot be undone.`)) return;

    setActiveAction(`delete:${id}`);
    setActionError(null);

    try {
      const { error } = await tenantFetch(`/v1/cronjobs/${id}`, {
        method: 'DELETE',
      });
      if (error) throw new Error(error);
      await fetchJobs();
    } catch (err) {
      setActionError(err instanceof Error ? err.message : 'Failed to delete');
    } finally {
      setActiveAction(null);
    }
  }

  function formatCronExpression(expr: string): string {
    const parts = expr.split(' ');
    if (parts.length !== 5) return expr;

    const [min, hour, day, month, weekday] = parts;

    if (min === '0' && hour === '0' && day === '*' && month === '*' && weekday === '*') {
      return 'Daily at midnight';
    }
    if (min === '0' && hour === '*' && day === '*' && month === '*' && weekday === '*') {
      return 'Every hour';
    }
    if (min === '*/5' && hour === '*' && day === '*' && month === '*' && weekday === '*') {
      return 'Every 5 minutes';
    }
    
    return expr;
  }

  function formatDateTime(date: string | null): string {
    if (!date) return 'Never';
    return new Date(date).toLocaleString();
  }

  function formatRelative(date: string | null): string {
    if (!date) return '-';
    const time = new Date(date).getTime();
    const delta = time - Date.now();
    const abs = Math.abs(delta);
    const minutes = Math.round(abs / 60000);
    const hours = Math.round(abs / 3600000);
    const days = Math.round(abs / 86400000);

    if (minutes < 1) return 'now';
    if (minutes < 60) return delta >= 0 ? `in ${minutes}m` : `${minutes}m ago`;
    if (hours < 24) return delta >= 0 ? `in ${hours}h` : `${hours}h ago`;
    return delta >= 0 ? `in ${days}d` : `${days}d ago`;
  }

  const filteredJobs = useMemo(() => {
    const queryValue = query.trim().toLowerCase();
    return jobs.filter((job) => {
      const matchesQuery =
        !queryValue ||
        job.name.toLowerCase().includes(queryValue) ||
        (job.description || '').toLowerCase().includes(queryValue) ||
        job.cron_expression.toLowerCase().includes(queryValue);

      const matchesStatus =
        statusFilter === 'all' ||
        (statusFilter === 'enabled' && job.enabled) ||
        (statusFilter === 'disabled' && !job.enabled) ||
        (statusFilter === 'attention' && job.error_count > 0);

      return matchesQuery && matchesStatus;
    });
  }, [jobs, query, statusFilter]);

  const sortedJobs = useMemo(() => {
    if (!sort) return filteredJobs;
    const { key, direction } = sort;
    return [...filteredJobs].sort(
      (a, b) => (direction === 'ascending' ? 1 : -1) * compareJobs(a, b, key),
    );
  }, [filteredJobs, sort]);

  // The API returns every job, so paging happens here over the filtered list.
  const { page: requestedPage, size } = pager;
  const lastPage = Math.max(1, Math.ceil(sortedJobs.length / size));
  const page = Math.min(requestedPage, lastPage);
  const offset = (page - 1) * size;
  const pageJobs = sortedJobs.slice(offset, offset + size);

  // Like TaskGrid: a new page or sort order starts at the top of the list.
  const scroller = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (scroller.current) scroller.current.scrollTop = 0;
  }, [page, sort]);

  function changePager(change: Partial<Pager>) {
    setPager((current) => ({ ...current, page: 1, ...change }));
  }

  const enabledCount = jobs.filter((job) => job.enabled).length;
  const attentionCount = jobs.filter((job) => job.error_count > 0).length;

  if (loading) {
    return (
      <div className="flex items-center justify-center h-64">
        <div className="animate-spin rounded-full h-8 w-8 border-b-2 border-indigo-600"></div>
      </div>
    );
  }

  if (error) {
    return (
      <div className="p-6">
        <div className="bg-red-50 dark:bg-red-950/40 border border-red-200 dark:border-red-900 text-red-700 dark:text-red-300 px-4 py-3 rounded">
          Error: {error}
        </div>
      </div>
    );
  }

  return (
    <div className="p-6 max-w-7xl mx-auto text-gray-900 dark:text-gray-100">
      <div className="flex justify-between items-center mb-6">
        <div>
          <h1 className="text-2xl font-bold text-gray-900 dark:text-gray-100">Cronjobs</h1>
          <p className="text-gray-600 dark:text-gray-400 mt-1">Schedule and manage automated tasks</p>
        </div>
        <Link
          href="/cronjobs/new/edit"
          className="inline-flex items-center px-4 py-2 bg-indigo-600 text-white rounded-lg hover:bg-indigo-700 transition-colors"
        >
          <Plus className="w-5 h-5 mr-2" />
          Create Cronjob
        </Link>
      </div>

      <div className="grid grid-cols-1 md:grid-cols-3 gap-3 mb-4">
        <div className="bg-white dark:bg-gray-900 border border-gray-200 dark:border-gray-700 rounded-lg px-4 py-3">
          <p className="text-xs text-gray-500 dark:text-gray-400 uppercase tracking-wide">Total jobs</p>
          <p className="text-xl font-semibold text-gray-900 dark:text-gray-100">{jobs.length}</p>
        </div>
        <div className="bg-white dark:bg-gray-900 border border-gray-200 dark:border-gray-700 rounded-lg px-4 py-3">
          <p className="text-xs text-gray-500 dark:text-gray-400 uppercase tracking-wide">Enabled</p>
          <p className="text-xl font-semibold text-green-700 dark:text-green-300">{enabledCount}</p>
        </div>
        <div className="bg-white dark:bg-gray-900 border border-gray-200 dark:border-gray-700 rounded-lg px-4 py-3">
          <p className="text-xs text-gray-500 dark:text-gray-400 uppercase tracking-wide">Needs attention</p>
          <p className="text-xl font-semibold text-red-700 dark:text-red-300">{attentionCount}</p>
        </div>
      </div>

      <div className="bg-blue-50 dark:bg-blue-950/40 border border-blue-200 dark:border-blue-900 rounded-lg px-4 py-3 mb-4 text-sm text-blue-900 dark:text-blue-200">
        A job runs only when it is <strong>Enabled</strong>. Use <strong>Run now</strong> for manual execution,
        and check <strong>Next run</strong> to confirm scheduling.
      </div>

      <div className="bg-white dark:bg-gray-900 border border-gray-200 dark:border-gray-700 rounded-lg p-3 mb-4">
        <div className="flex flex-col md:flex-row md:items-center gap-3">
          <div className="relative flex-1">
            <Search className="w-4 h-4 text-gray-400 dark:text-gray-500 absolute left-3 top-1/2 -translate-y-1/2" />
            <input
              type="text"
              placeholder="Search by name, description, or cron expression"
              value={query}
              onChange={(event) => {
                setQuery(event.target.value);
                setPager((current) => ({ ...current, page: 1 }));
              }}
              className="w-full border border-gray-300 dark:border-gray-600 rounded-md pl-9 pr-3 py-2 text-sm text-gray-900 dark:text-gray-100 bg-white dark:bg-gray-800 placeholder:text-gray-400 dark:placeholder:text-gray-500 focus:outline-none focus:ring-2 focus:ring-indigo-500"
            />
          </div>
          <select
            value={statusFilter}
            onChange={(event) => {
              setStatusFilter(event.target.value as typeof statusFilter);
              setPager((current) => ({ ...current, page: 1 }));
            }}
            className="border border-gray-300 dark:border-gray-600 rounded-md px-3 py-2 text-sm text-gray-900 dark:text-gray-100 bg-white dark:bg-gray-800 focus:outline-none focus:ring-2 focus:ring-indigo-500"
          >
            <option value="all">All statuses</option>
            <option value="enabled">Enabled</option>
            <option value="disabled">Disabled</option>
            <option value="attention">Needs attention</option>
          </select>
          <button
            onClick={() => void fetchJobs(true)}
            className="inline-flex items-center justify-center px-3 py-2 border border-gray-300 dark:border-gray-600 rounded-md text-sm text-gray-700 dark:text-gray-300 hover:bg-gray-50 dark:hover:bg-gray-800"
            disabled={refreshing}
          >
            <RefreshCw className={`w-4 h-4 mr-2 ${refreshing ? 'animate-spin' : ''}`} />
            Refresh
          </button>
        </div>
      </div>

      {actionError && (
        <div className="mb-4 bg-red-50 dark:bg-red-950/40 border border-red-200 dark:border-red-900 text-red-700 dark:text-red-300 px-4 py-3 rounded">
          {actionError}
        </div>
      )}

      {jobs.length === 0 ? (
        <div className="text-center py-12 bg-gray-50 dark:bg-gray-800 rounded-lg">
          <Clock className="w-12 h-12 text-gray-400 dark:text-gray-500 mx-auto mb-4" />
          <h3 className="text-lg font-medium text-gray-900 dark:text-gray-100 mb-2">No cronjobs yet</h3>
          <p className="text-gray-600 dark:text-gray-400 mb-4">Create your first scheduled task to get started</p>
          <Link
            href="/cronjobs/new/edit"
            className="inline-flex items-center px-4 py-2 bg-indigo-600 text-white rounded-lg hover:bg-indigo-700"
          >
            <Plus className="w-5 h-5 mr-2" />
            Create Cronjob
          </Link>
        </div>
      ) : filteredJobs.length === 0 ? (
        <div className="text-center py-12 bg-gray-50 dark:bg-gray-800 rounded-lg">
          <h3 className="text-lg font-medium text-gray-900 dark:text-gray-100 mb-2">No matching cronjobs</h3>
          <p className="text-gray-600 dark:text-gray-400 mb-4">Try clearing filters or search terms.</p>
          <button
            onClick={() => {
              setQuery('');
              setStatusFilter('all');
              setPager((current) => ({ ...current, page: 1 }));
            }}
            className="inline-flex items-center px-4 py-2 border border-gray-300 dark:border-gray-600 rounded-lg text-gray-700 dark:text-gray-300 hover:bg-gray-100 dark:hover:bg-gray-700"
          >
            Reset Filters
          </button>
        </div>
      ) : (
        <section
          aria-label="Cronjob list"
          aria-busy={refreshing}
          className="min-w-0 overflow-hidden rounded-xl border border-gray-200 bg-white shadow-sm dark:border-gray-800 dark:bg-gray-900"
        >
          <div
            ref={scroller}
            className="relative max-h-[max(24rem,calc(100dvh-27rem))] overflow-auto scroll-pt-12"
          >
            <table
              aria-label="Cronjobs"
              className="block w-full text-left text-sm text-gray-700 dark:text-gray-200"
            >
              <thead className="sticky top-0 z-10 block bg-gray-50 dark:bg-gray-800">
                <tr className={rowLayout}>
                  {columns.map(({ key, label, style }) => {
                    const direction = sort?.key === key ? sort.direction : undefined;
                    const Icon =
                      direction === 'ascending'
                        ? ArrowUp
                        : direction
                          ? ArrowDown
                          : ArrowUpDown;
                    return (
                      <th
                        key={key}
                        scope="col"
                        aria-sort={direction}
                        className={`border-b border-gray-200 px-3 py-2 first:pl-5 dark:border-gray-700 ${style}`}
                      >
                        <button
                          type="button"
                          title={`Sort by ${label}`}
                          className="inline-flex items-center gap-1.5 py-1 text-xs font-semibold hover:text-cyan-700 dark:hover:text-cyan-300"
                          onClick={() =>
                            setSort(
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
                    );
                  })}
                  <th
                    scope="col"
                    className="hidden border-b border-gray-200 px-3 py-2 text-xs font-semibold text-gray-500 dark:border-gray-700 lg:block"
                  >
                    <span className="inline-flex py-1">Actions</span>
                  </th>
                </tr>
              </thead>
              <tbody className="block">
              {pageJobs.map((job) => (
                <tr
                  key={job.id}
                  className={`${rowLayout} border-b border-gray-100 [&>td]:px-3 [&>td:first-child]:pl-5 hover:bg-gray-50 dark:border-gray-800 dark:hover:bg-gray-800/60`}
                >
                  <td className="py-2.5">
                    <Link
                      href={`/cronjobs/${job.id}`}
                      title={job.name}
                      className="line-clamp-2 font-medium break-words text-indigo-600 hover:text-indigo-900 dark:text-indigo-400 dark:hover:text-indigo-300"
                    >
                      {job.name}
                    </Link>
                    {job.description && (
                      <p
                        title={job.description}
                        className="truncate text-xs text-gray-500 dark:text-gray-400"
                      >
                        {job.description}
                      </p>
                    )}
                    <span className="block truncate text-xs text-gray-500 sm:hidden dark:text-gray-400">
                      {job.cron_expression} ·{' '}
                      {job.last_run_at
                        ? formatRelative(job.last_run_at)
                        : 'never run'}
                    </span>
                  </td>
                  <td className="hidden sm:block">
                    <span
                      title={job.cron_expression}
                      className="flex items-center text-gray-900 dark:text-gray-100"
                    >
                      <Calendar className="mr-2 h-4 w-4 shrink-0 text-gray-400 dark:text-gray-500" />
                      <code className="min-w-0 truncate rounded bg-gray-100 px-2 py-1 text-xs dark:bg-gray-700">
                        {job.cron_expression}
                      </code>
                    </span>
                    <p className="mt-1 truncate text-xs text-gray-500 dark:text-gray-400">
                      {formatCronExpression(job.cron_expression)}
                    </p>
                  </td>
                  <td className="py-2">
                    <div className="flex flex-wrap gap-1.5">
                      <span
                        className={`inline-flex max-w-full items-center gap-1.5 rounded-full px-2 py-1 text-xs font-medium capitalize ${statusColors[jobStatus(job)] ?? statusColors.disabled}`}
                      >
                        <span className="size-1.5 shrink-0 rounded-full bg-current" />
                        <span className="truncate">{jobStatus(job)}</span>
                      </span>
                      {job.error_count > 0 && (
                        <span
                          className={`inline-flex max-w-full items-center gap-1.5 rounded-full px-2 py-1 text-xs font-medium ${errorColors}`}
                        >
                          <span className="size-1.5 shrink-0 rounded-full bg-current" />
                          <span className="truncate">
                            {job.error_count} errors
                          </span>
                        </span>
                      )}
                    </div>
                  </td>
                  <td className="hidden py-2 text-xs tabular-nums md:block">
                    <p
                      title={formatDateTime(job.last_run_at)}
                      className="truncate text-gray-700 dark:text-gray-200"
                    >
                      {formatDateTime(job.last_run_at)}
                    </p>
                    {job.last_run_at && (
                      <p className="truncate text-gray-500 dark:text-gray-400">
                        {formatRelative(job.last_run_at)}
                      </p>
                    )}
                  </td>
                  <td className="hidden py-2 text-xs tabular-nums xl:block">
                    <p
                      title={
                        job.next_run_at
                          ? formatDateTime(job.next_run_at)
                          : 'Not scheduled'
                      }
                      className="truncate text-gray-700 dark:text-gray-200"
                    >
                      {job.next_run_at
                        ? formatDateTime(job.next_run_at)
                        : 'Not scheduled'}
                    </p>
                    <p className="truncate text-gray-500 dark:text-gray-400">
                      {job.next_run_at
                        ? formatRelative(job.next_run_at)
                        : job.enabled
                          ? 'Waiting for schedule'
                          : 'Disabled'}
                    </p>
                  </td>
                  <td className="hidden py-2 text-xs tabular-nums 2xl:block">
                    <p className="truncate text-gray-700 dark:text-gray-200">
                      {job.run_count} total runs
                    </p>
                    <p className="truncate text-gray-500 dark:text-gray-400">
                      {job.error_count} errors
                    </p>
                  </td>
                  <td className="col-span-full border-t border-gray-100 py-2 lg:col-span-1 lg:border-t-0 dark:border-gray-800">
                    <div className="flex flex-wrap items-center justify-end gap-2 text-sm font-medium whitespace-nowrap">
                      <button
                        type="button"
                        onClick={() => void triggerJob(job.id)}
                        className="inline-flex items-center px-2.5 py-1.5 border border-indigo-200 text-indigo-700 dark:text-indigo-300 rounded hover:bg-indigo-50 disabled:opacity-50"
                        disabled={activeAction !== null}
                      >
                        <Play className="w-3.5 h-3.5 mr-1" />
                        Run now
                      </button>
                      <button
                        type="button"
                        onClick={() => void toggleJob(job.id)}
                        className="inline-flex items-center px-2.5 py-1.5 border border-gray-300 dark:border-gray-600 text-gray-700 dark:text-gray-300 rounded hover:bg-gray-50 dark:hover:bg-gray-800 disabled:opacity-50"
                        disabled={activeAction !== null}
                      >
                        {job.enabled ? (
                          <>
                            <Pause className="w-3.5 h-3.5 mr-1" />
                            Pause
                          </>
                        ) : (
                          <>
                            <Play className="w-3.5 h-3.5 mr-1" />
                            Enable
                          </>
                        )}
                      </button>
                      <Link
                        href={`/cronjobs/${job.id}/edit`}
                        className="inline-flex items-center px-2.5 py-1.5 border border-gray-300 dark:border-gray-600 text-gray-700 dark:text-gray-300 rounded hover:bg-gray-50 dark:hover:bg-gray-800"
                      >
                        <Edit className="w-3.5 h-3.5 mr-1" />
                        Edit
                      </Link>
                      <button
                        type="button"
                        onClick={() => void deleteJob(job.id, job.name)}
                        className="inline-flex items-center px-2.5 py-1.5 border border-red-200 dark:border-red-900 text-red-700 dark:text-red-300 rounded hover:bg-red-50 dark:bg-red-950/40 disabled:opacity-50"
                        disabled={activeAction !== null}
                      >
                        <Trash2 className="w-3.5 h-3.5 mr-1" />
                        Delete
                      </button>
                    </div>
                  </td>
                </tr>
              ))}
              </tbody>
            </table>
          </div>
          <CronjobPager
            page={page}
            size={size}
            count={pageJobs.length}
            total={sortedJobs.length}
            onChange={changePager}
          />
        </section>
      )}
    </div>
  );
}

function jobStatus(job: Cronjob) {
  return job.enabled ? 'enabled' : 'disabled';
}

// A job that never ran sorts as the oldest value instead of NaN.
function timeValue(value: string | null) {
  if (!value) return 0;
  const time = Date.parse(value);
  return Number.isNaN(time) ? 0 : time;
}

function compareJobs(a: Cronjob, b: Cronjob, key: SortKey) {
  switch (key) {
    case 'status':
      return jobStatus(a).localeCompare(jobStatus(b));
    case 'last_run_at':
    case 'next_run_at':
      return timeValue(a[key]) - timeValue(b[key]);
    case 'run_count':
      return a.run_count - b.run_count;
    default:
      return a[key].localeCompare(b[key], undefined, { numeric: true });
  }
}

const pageButton =
  'inline-flex size-8 items-center justify-center rounded-md text-sm hover:bg-gray-100 focus-visible:outline-cyan-600 disabled:pointer-events-none disabled:opacity-35 dark:hover:bg-gray-800';

// Pagination footer shared with dashboard/tasks/TaskGrid.tsx (TaskPager).
function CronjobPager({
  page,
  size,
  count,
  total,
  onChange,
}: {
  page: number;
  size: number;
  count: number;
  total: number;
  onChange: (change: Partial<Pager>) => void;
}) {
  const offset = (page - 1) * size;
  const last = Math.ceil(total / size);
  const end = Math.min(last, Math.max(5, page + 2));
  const pages = Array.from(
    { length: Math.min(5, end) },
    (_, i) => Math.max(1, end - 4) + i,
  );
  return (
    <nav
      aria-label="Cronjob pagination"
      className="flex flex-wrap items-center justify-between gap-3 border-t border-gray-200 bg-white px-4 py-3 text-xs text-gray-600 tabular-nums dark:border-gray-700 dark:bg-gray-900 dark:text-gray-300"
    >
      <label className="flex items-center gap-2">
        Rows per page
        <select
          value={size}
          onChange={(event) => onChange({ size: Number(event.target.value) })}
          className="rounded-md border border-gray-200 bg-transparent py-1 pr-7 pl-2 text-sm dark:border-gray-700 dark:bg-gray-900"
        >
          {[10, 25, 50, 100].map((n) => (
            <option key={n}>{n}</option>
          ))}
        </select>
      </label>
      <span aria-live="polite">
        {offset + 1}–{offset + count} of {total}
      </span>
      <div className="flex max-w-full items-center gap-1">
        <button
          type="button"
          className={pageButton}
          aria-label="First page"
          disabled={page === 1}
          onClick={() => onChange({ page: 1 })}
        >
          <ChevronsLeft className="size-4" />
        </button>
        <button
          type="button"
          className={pageButton}
          aria-label="Previous page"
          disabled={page === 1}
          onClick={() => onChange({ page: page - 1 })}
        >
          <ChevronLeft className="size-4" />
        </button>
        {pages.map((n) => (
          <button
            type="button"
            key={n}
            aria-label={`Page ${n}`}
            aria-current={page === n ? 'page' : undefined}
            className={`${pageButton} aria-[current=page]:bg-cyan-700 aria-[current=page]:font-semibold aria-[current=page]:text-white`}
            onClick={() => {
              if (page !== n) onChange({ page: n });
            }}
          >
            {n}
          </button>
        ))}
        <button
          type="button"
          className={pageButton}
          aria-label="Next page"
          disabled={page === last}
          onClick={() => onChange({ page: page + 1 })}
        >
          <ChevronRight className="size-4" />
        </button>
        <button
          type="button"
          className={pageButton}
          aria-label="Last page"
          disabled={page === last}
          onClick={() => onChange({ page: last })}
        >
          <ChevronsRight className="size-4" />
        </button>
      </div>
    </nav>
  );
}
