'use client'

import { useEffect, useRef, useState, type ReactNode } from 'react'
import { useSession, signOut } from 'next-auth/react'
import { useRouter } from 'next/navigation'
import Link from 'next/link'
import { TenantSessionControl } from './TenantSessionControl'
import { OperationalStatus } from './OperationalStatus'
import {
    ArrowDown,
    ArrowUp,
    ArrowUpDown,
    ChevronLeft,
    ChevronRight,
    ChevronsLeft,
    ChevronsRight,
} from 'lucide-react'
import {
    getAdminDashboardV1AdminDashboardGet,
    getSystemAlertsV1AdminAlertsGet,
    listTenantsV1AdminTenantsGet,
    listUsersV1AdminUsersGet,
    listK8sInstancesV1AdminInstancesGet,
    suspendInstanceV1AdminInstancesNamespaceSuspendPost,
    resumeInstanceV1AdminInstancesNamespaceResumePost,
    deleteInstanceV1AdminInstancesNamespaceDelete,
} from '@/lib/api'

interface UserStats {
    total_users: number
    active_users: number
    users_last_24h: number
    users_last_7d: number
    users_last_30d: number
    pending_verification: number
    suspended: number
}

interface TenantStats {
    total_tenants: number
    tenants_by_plan: Record<string, number>
    tenants_with_k8s: number
    tenants_last_24h: number
    tenants_last_7d: number
}

interface SubscriptionStats {
    total_subscriptions: number
    active_subscriptions: number
    mrr_estimate: number
    subscriptions_by_tier: Record<string, number>
    past_due: number
    canceled_last_30d: number
}

interface K8sClusterStats {
    total_namespaces: number
    running_instances: number
    suspended_instances: number
    total_pods: number
    healthy_pods: number
    unhealthy_pods: number
}

interface DashboardData {
    users: UserStats
    tenants: TenantStats
    subscriptions: SubscriptionStats
    k8s_cluster: K8sClusterStats | null
    recent_signups: any[]
}

interface User {
    id: string
    email: string
    name: string | null
    created_at: string
    last_login: string | null
    tenant_id: string | null
    tenant_name: string | null
}

interface Tenant {
    id: string
    realm_name: string
    display_name: string | null
    plan: string
    created_at: string
    user_count: number
    k8s_namespace: string | null
    k8s_external_url: string | null
}

interface Instance {
    tenant_id: string
    tenant_name: string
    namespace: string
    status: string
    tier: string
    external_url: string | null
    created_at: string
}

interface Alert {
    level: string
    message: string
    tenant_id?: string
    details?: string
}

function ShieldIcon(props: React.ComponentPropsWithoutRef<'svg'>) {
    return (
        <svg fill="none" viewBox="0 0 24 24" stroke="currentColor" {...props}>
            <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M9 12l2 2 4-4m5.618-4.016A11.955 11.955 0 0112 2.944a11.955 11.955 0 01-8.618 3.04A12.02 12.02 0 003 9c0 5.591 3.824 10.29 9 11.622 5.176-1.332 9-6.03 9-11.622 0-1.042-.133-2.052-.382-3.016z" />
        </svg>
    )
}

function UsersIcon(props: React.ComponentPropsWithoutRef<'svg'>) {
    return (
        <svg fill="none" viewBox="0 0 24 24" stroke="currentColor" {...props}>
            <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M12 4.354a4 4 0 110 5.292M15 21H3v-1a6 6 0 0112 0v1zm0 0h6v-1a6 6 0 00-9-5.197M13 7a4 4 0 11-8 0 4 4 0 018 0z" />
        </svg>
    )
}

function ServerIcon(props: React.ComponentPropsWithoutRef<'svg'>) {
    return (
        <svg fill="none" viewBox="0 0 24 24" stroke="currentColor" {...props}>
            <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M5 12h14M5 12a2 2 0 01-2-2V6a2 2 0 012-2h14a2 2 0 012 2v4a2 2 0 01-2 2M5 12a2 2 0 00-2 2v4a2 2 0 002 2h14a2 2 0 002-2v-4a2 2 0 00-2-2m-2-4h.01M17 16h.01" />
        </svg>
    )
}

function CurrencyIcon(props: React.ComponentPropsWithoutRef<'svg'>) {
    return (
        <svg fill="none" viewBox="0 0 24 24" stroke="currentColor" {...props}>
            <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M12 8c-1.657 0-3 .895-3 2s1.343 2 3 2 3 .895 3 2-1.343 2-3 2m0-8c1.11 0 2.08.402 2.599 1M12 8V7m0 1v8m0 0v1m0-1c-1.11 0-2.08-.402-2.599-1M21 12a9 9 0 11-18 0 9 9 0 0118 0z" />
        </svg>
    )
}

function RefreshIcon(props: React.ComponentPropsWithoutRef<'svg'>) {
    return (
        <svg fill="none" viewBox="0 0 24 24" stroke="currentColor" {...props}>
            <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M4 4v5h.582m15.356 2A8.001 8.001 0 004.582 9m0 0H9m11 11v-5h-.581m0 0a8.003 8.003 0 01-15.357-2m15.357 2H15" />
        </svg>
    )
}

function AlertIcon(props: React.ComponentPropsWithoutRef<'svg'>) {
    return (
        <svg fill="none" viewBox="0 0 24 24" stroke="currentColor" {...props}>
            <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={2} d="M12 9v2m0 4h.01m-6.938 4h13.856c1.54 0 2.502-1.667 1.732-3L13.732 4c-.77-1.333-2.694-1.333-3.464 0L3.34 16c-.77 1.333.192 3 1.732 3z" />
        </svg>
    )
}

// The Users, Tenants, and Instances tables reuse the TaskGrid layout: a block
// table whose sticky header and rows share one responsive grid template,
// header buttons that sort, a status pill, and a pager. Only presentation
// changes here; the data and actions still come from the admin endpoints.

type SortDirection = 'ascending' | 'descending'
type SortKind = 'text' | 'number' | 'date'
type CellValue = string | number | null | undefined

type Column<Row, Key extends string> = {
    key: Key
    label: string
    // Visibility classes shared by the header and body cell, e.g. 'hidden sm:block'.
    // The matching grid track is left out of the layout at those breakpoints.
    hidden?: string
    className?: string
    // Columns without a sort kind render a plain header.
    sort?: SortKind
    value?: (row: Row) => CellValue
}

type SortState<Key extends string> = { key: Key; direction: SortDirection }

const tableCard =
    'min-w-0 overflow-hidden rounded-xl border border-gray-200 bg-white shadow-sm dark:border-gray-800 dark:bg-gray-900'
const pageButton =
    'inline-flex size-8 items-center justify-center rounded-md text-sm hover:bg-gray-100 focus-visible:outline-cyan-600 disabled:pointer-events-none disabled:opacity-35 dark:hover:bg-gray-800'

function dateLabel(value: string | null | undefined) {
    if (!value) return '-'
    const date = new Date(value)
    return Number.isNaN(date.getTime()) ? '-' : date.toLocaleDateString()
}

function compareValues(a: CellValue, b: CellValue, sort: SortKind) {
    if (sort === 'number') {
        return (typeof a === 'number' ? a : -1) - (typeof b === 'number' ? b : -1)
    }
    if (sort === 'date') {
        const time = (value: CellValue) => {
            const parsed = typeof value === 'string' ? Date.parse(value) : NaN
            return Number.isNaN(parsed) ? 0 : parsed
        }
        return time(a) - time(b)
    }
    return String(a ?? '').localeCompare(String(b ?? ''), undefined, { numeric: true })
}

function useGrid<Key extends string>() {
    const [sort, setSort] = useState<SortState<Key>>()
    const [page, setPage] = useState(1)
    const [size, setSize] = useState(10)
    return {
        sort,
        page,
        size,
        // Same cycle as TaskGrid: ascending, descending, then unsorted.
        toggleSort(key: Key) {
            setSort((current) =>
                current?.key !== key
                    ? { key, direction: 'ascending' }
                    : current.direction === 'ascending'
                        ? { key, direction: 'descending' }
                        : undefined,
            )
        },
        showPage: setPage,
        showSize(next: number) {
            setSize(next)
            setPage(1)
        },
    }
}

// Admin lists arrive whole, so sorting orders the full result before paging.
function sliceRows<Row, Key extends string>(
    rows: Row[],
    columns: readonly Column<Row, Key>[],
    { sort, page, size }: { sort?: SortState<Key>; page: number; size: number },
) {
    const sorted = [...rows]
    if (sort) {
        const column = columns.find(({ key }) => key === sort.key)
        const value = column?.value
        if (column && value) {
            const kind = column.sort ?? 'text'
            sorted.sort((a, b) => {
                const diff = compareValues(value(a), value(b), kind)
                return sort.direction === 'ascending' ? diff : -diff
            })
        }
    }
    const total = sorted.length
    const last = Math.max(1, Math.ceil(total / size))
    const current = Math.min(Math.max(1, page), last)
    return {
        rows: sorted.slice((current - 1) * size, current * size),
        total,
        page: current,
    }
}

function Pill({ tone, children }: { tone: string; children: ReactNode }) {
    return (
        <span
            className={`inline-flex max-w-full items-center gap-1.5 rounded-full px-2 py-1 text-xs font-medium capitalize ${tone}`}
        >
            <span className="size-1.5 shrink-0 rounded-full bg-current" />
            <span className="truncate">{children}</span>
        </span>
    )
}

const grayPill = 'bg-gray-100 text-gray-800 dark:bg-gray-700 dark:text-gray-300'
const planTone = (plan: string) =>
    plan === 'enterprise'
        ? 'bg-cyan-100 text-cyan-800 dark:bg-cyan-900/50 dark:text-cyan-300'
        : plan === 'pro'
            ? 'bg-green-100 text-green-800 dark:bg-green-900/50 dark:text-green-300'
            : grayPill
const statusTone = (status: string) =>
    status === 'running'
        ? 'bg-green-100 text-green-800 dark:bg-green-900/50 dark:text-green-300'
        : status === 'suspended'
            ? 'bg-yellow-100 text-yellow-800 dark:bg-yellow-900/50 dark:text-yellow-300'
            : grayPill

function AdminGrid<Row, Key extends string>({
    label,
    columns,
    layout,
    rows,
    rowKey,
    sort,
    onSort,
    page,
    empty,
    children,
}: {
    label: string
    columns: readonly Column<Row, Key>[]
    layout: string
    rows: Row[]
    rowKey: (row: Row) => string
    sort?: SortState<Key>
    onSort: (key: Key) => void
    page: number
    empty: string
    children: (row: Row, key: Key) => ReactNode
}) {
    const scroller = useRef<HTMLDivElement>(null)
    useEffect(() => {
        if (scroller.current) scroller.current.scrollTop = 0
    }, [page, sort])
    return (
        <div
            ref={scroller}
            className="relative max-h-[max(24rem,65dvh)] overflow-auto scroll-pt-12 lg:max-h-[max(23rem,calc(100dvh-21rem))]"
        >
            <table
                aria-label={label}
                className="block w-full text-left text-sm text-gray-700 dark:text-gray-200"
            >
                <thead className="sticky top-0 z-10 block bg-gray-50 dark:bg-gray-800">
                    <tr className={layout}>
                        {columns.map(({ key, label: text, hidden, sort: kind }) => {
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
                                    className={`border-b border-gray-200 px-3 py-2 first:pl-5 dark:border-gray-700 ${hidden ?? ''}`}
                                >
                                    {kind ? (
                                        <button
                                            type="button"
                                            title={`Sort by ${text}`}
                                            className="inline-flex items-center gap-1.5 py-1 text-xs font-semibold hover:text-cyan-700 dark:hover:text-cyan-300"
                                            onClick={() => onSort(key)}
                                        >
                                            {text}
                                            <Icon
                                                aria-hidden
                                                className={`size-3.5 ${direction ? 'text-cyan-600' : 'text-gray-400'}`}
                                            />
                                        </button>
                                    ) : (
                                        <span className="inline-flex py-1 text-xs font-semibold">{text}</span>
                                    )}
                                </th>
                            )
                        })}
                    </tr>
                </thead>
                <tbody className="block">
                    {rows.map((row) => (
                        <tr
                            key={rowKey(row)}
                            className={`${layout} border-b border-gray-100 hover:bg-gray-50 [&>td]:px-3 [&>td]:py-2.5 [&>td:first-child]:pl-5 dark:border-gray-800 dark:hover:bg-gray-800/60`}
                        >
                            {columns.map(({ key, hidden, className }) => (
                                <td key={key} className={`${hidden ?? ''} ${className ?? ''}`}>
                                    {children(row, key)}
                                </td>
                            ))}
                        </tr>
                    ))}
                    {rows.length === 0 && (
                        <tr className="block">
                            <td
                                colSpan={columns.length}
                                className="block px-5 py-8 text-center text-gray-500 dark:text-gray-400"
                            >
                                {empty}
                            </td>
                        </tr>
                    )}
                </tbody>
            </table>
        </div>
    )
}

function AdminPager({
    label,
    page,
    size,
    count,
    total,
    onPage,
    onSize,
}: {
    label: string
    page: number
    size: number
    count: number
    total: number
    onPage: (page: number) => void
    onSize: (size: number) => void
}) {
    const offset = (page - 1) * size
    const last = Math.max(1, Math.ceil(total / size))
    const end = Math.min(last, Math.max(5, page + 2))
    const pages = Array.from(
        { length: Math.min(5, end) },
        (_, i) => Math.max(1, end - 4) + i,
    )
    return (
        <nav
            aria-label={`${label} pagination`}
            className="flex flex-wrap items-center justify-between gap-3 border-t border-gray-200 bg-white px-4 py-3 text-xs text-gray-600 tabular-nums dark:border-gray-700 dark:bg-gray-900 dark:text-gray-300"
        >
            <label className="flex items-center gap-2">
                Rows per page
                <select
                    value={size}
                    onChange={(event) => onSize(Number(event.target.value))}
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
                    onClick={() => onPage(1)}
                >
                    <ChevronsLeft className="size-4" />
                </button>
                <button
                    type="button"
                    className={pageButton}
                    aria-label="Previous page"
                    disabled={page === 1}
                    onClick={() => onPage(page - 1)}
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
                            if (page !== n) onPage(n)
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
                    onClick={() => onPage(page + 1)}
                >
                    <ChevronRight className="size-4" />
                </button>
                <button
                    type="button"
                    className={pageButton}
                    aria-label="Last page"
                    disabled={page === last}
                    onClick={() => onPage(last)}
                >
                    <ChevronsRight className="size-4" />
                </button>
            </div>
        </nav>
    )
}

type UserKey = 'user' | 'tenant' | 'created' | 'login'
const userColumns: readonly Column<User, UserKey>[] = [
    { key: 'user', label: 'User', sort: 'text', value: (user) => user.name || user.email },
    { key: 'tenant', label: 'Tenant', hidden: 'hidden sm:block', sort: 'text', value: (user) => user.tenant_name },
    { key: 'created', label: 'Created', hidden: 'hidden md:block', sort: 'date', value: (user) => user.created_at, className: 'text-xs tabular-nums' },
    { key: 'login', label: 'Last Login', hidden: 'hidden lg:block', sort: 'date', value: (user) => user.last_login, className: 'text-xs tabular-nums' },
]
const userLayout =
    'grid items-center grid-cols-[minmax(0,1fr)] sm:grid-cols-[minmax(0,1fr)_9rem] md:grid-cols-[minmax(0,1fr)_9rem_7rem] lg:grid-cols-[minmax(0,1fr)_9rem_7rem_7rem] [&>*]:min-w-0'

function UsersTable({ users }: { users: User[] }) {
    const grid = useGrid<UserKey>()
    const view = sliceRows(users, userColumns, grid)
    return (
        <div className={tableCard}>
            <AdminGrid
                label="Users"
                columns={userColumns}
                layout={userLayout}
                rows={view.rows}
                rowKey={(user) => user.id}
                sort={grid.sort}
                onSort={grid.toggleSort}
                page={view.page}
                empty="No users yet"
            >
                {(user, key) => {
                    switch (key) {
                        case 'user':
                            return (
                                <div className="min-w-0">
                                    <div className="truncate font-medium text-gray-900 dark:text-white">{user.name || '-'}</div>
                                    <div className="truncate text-sm text-gray-500 dark:text-gray-400" title={user.email}>{user.email}</div>
                                    <div className="truncate text-xs text-gray-500 sm:hidden dark:text-gray-400">
                                        {user.tenant_name || '-'} · {dateLabel(user.created_at)}
                                    </div>
                                </div>
                            )
                        case 'tenant':
                            return (
                                <span className="block truncate" title={user.tenant_name ?? undefined}>
                                    {user.tenant_name || '-'}
                                </span>
                            )
                        case 'created':
                            return dateLabel(user.created_at)
                        case 'login':
                            return dateLabel(user.last_login)
                    }
                }}
            </AdminGrid>
            {view.total > 0 && (
                <AdminPager
                    label="Users"
                    page={view.page}
                    size={grid.size}
                    count={view.rows.length}
                    total={view.total}
                    onPage={grid.showPage}
                    onSize={grid.showSize}
                />
            )}
        </div>
    )
}

type TenantKey = 'tenant' | 'plan' | 'users' | 'created' | 'url'
const tenantColumns: readonly Column<Tenant, TenantKey>[] = [
    { key: 'tenant', label: 'Tenant', sort: 'text', value: (tenant) => tenant.display_name || tenant.realm_name },
    { key: 'plan', label: 'Plan', sort: 'text', value: (tenant) => tenant.plan || 'free' },
    { key: 'users', label: 'Users', hidden: 'hidden sm:block', sort: 'number', value: (tenant) => tenant.user_count, className: 'tabular-nums' },
    { key: 'created', label: 'Created', hidden: 'hidden md:block', sort: 'date', value: (tenant) => tenant.created_at, className: 'text-xs tabular-nums' },
    { key: 'url', label: 'K8s URL', hidden: 'hidden lg:block', sort: 'text', value: (tenant) => tenant.k8s_external_url },
]
const tenantLayout =
    'grid items-center grid-cols-[minmax(0,1fr)_6.5rem] sm:grid-cols-[minmax(0,1fr)_6.5rem_4rem] md:grid-cols-[minmax(0,1fr)_6.5rem_4rem_7rem] lg:grid-cols-[minmax(0,1fr)_6.5rem_4rem_7rem_minmax(0,12rem)] [&>*]:min-w-0'

function TenantsTable({ tenants }: { tenants: Tenant[] }) {
    const grid = useGrid<TenantKey>()
    const view = sliceRows(tenants, tenantColumns, grid)
    return (
        <div className={tableCard}>
            <AdminGrid
                label="Tenants"
                columns={tenantColumns}
                layout={tenantLayout}
                rows={view.rows}
                rowKey={(tenant) => tenant.id}
                sort={grid.sort}
                onSort={grid.toggleSort}
                page={view.page}
                empty="No tenants yet"
            >
                {(tenant, key) => {
                    switch (key) {
                        case 'tenant':
                            return (
                                <div className="min-w-0">
                                    <div className="truncate font-medium text-gray-900 dark:text-white">{tenant.display_name || 'Unnamed'}</div>
                                    <div className="truncate text-sm text-gray-500 dark:text-gray-400">{tenant.realm_name}</div>
                                    <div className="truncate text-xs text-gray-500 sm:hidden dark:text-gray-400">
                                        {tenant.user_count} users · {dateLabel(tenant.created_at)}
                                    </div>
                                </div>
                            )
                        case 'plan':
                            return <Pill tone={planTone(tenant.plan || 'free')}>{tenant.plan || 'free'}</Pill>
                        case 'users':
                            return tenant.user_count
                        case 'created':
                            return dateLabel(tenant.created_at)
                        case 'url':
                            return tenant.k8s_external_url ? (
                                <a
                                    href={tenant.k8s_external_url}
                                    target="_blank"
                                    rel="noopener noreferrer"
                                    title={tenant.k8s_external_url}
                                    className="block truncate text-cyan-600 hover:underline dark:text-cyan-400"
                                >
                                    {tenant.k8s_external_url}
                                </a>
                            ) : (
                                '-'
                            )
                    }
                }}
            </AdminGrid>
            {view.total > 0 && (
                <AdminPager
                    label="Tenants"
                    page={view.page}
                    size={grid.size}
                    count={view.rows.length}
                    total={view.total}
                    onPage={grid.showPage}
                    onSize={grid.showSize}
                />
            )}
        </div>
    )
}

type InstanceKey = 'instance' | 'namespace' | 'status' | 'tier' | 'actions'
const instanceColumns: readonly Column<Instance, InstanceKey>[] = [
    { key: 'instance', label: 'Instance', sort: 'text', value: (instance) => instance.tenant_name },
    { key: 'namespace', label: 'Namespace', hidden: 'hidden md:block', sort: 'text', value: (instance) => instance.namespace },
    { key: 'status', label: 'Status', hidden: 'hidden sm:block', sort: 'text', value: (instance) => instance.status },
    { key: 'tier', label: 'Tier', hidden: 'hidden lg:block', sort: 'text', value: (instance) => instance.tier },
    { key: 'actions', label: 'Actions', className: 'whitespace-nowrap' },
]
// Visible cells per breakpoint: instance+actions, +status (sm), +namespace (md), +tier (lg).
const instanceLayout =
    'grid items-center grid-cols-[minmax(0,1fr)_auto] sm:grid-cols-[minmax(0,1fr)_6.5rem_auto] md:grid-cols-[minmax(0,1fr)_8rem_6.5rem_auto] lg:grid-cols-[minmax(0,1fr)_8rem_6.5rem_5rem_auto] [&>*]:min-w-0'

function InstancesTable({
    instances,
    actionLoading,
    onAction,
}: {
    instances: Instance[]
    actionLoading: string | null
    onAction: (tenantId: string, action: 'suspend' | 'resume' | 'delete') => void
}) {
    const grid = useGrid<InstanceKey>()
    const view = sliceRows(instances, instanceColumns, grid)
    return (
        <div className={tableCard}>
            <AdminGrid
                label="K8s instances"
                columns={instanceColumns}
                layout={instanceLayout}
                rows={view.rows}
                rowKey={(instance) => instance.tenant_id}
                sort={grid.sort}
                onSort={grid.toggleSort}
                page={view.page}
                empty="No K8s instances provisioned yet"
            >
                {(instance, key) => {
                    switch (key) {
                        case 'instance':
                            return (
                                <div className="min-w-0">
                                    <div className="truncate font-medium text-gray-900 dark:text-white">{instance.tenant_name}</div>
                                    <div className="truncate text-xs text-gray-500 sm:hidden dark:text-gray-400">
                                        {instance.namespace} · {instance.status}
                                    </div>
                                </div>
                            )
                        case 'namespace':
                            return (
                                <span className="block truncate" title={instance.namespace}>
                                    {instance.namespace}
                                </span>
                            )
                        case 'status':
                            return <Pill tone={statusTone(instance.status)}>{instance.status}</Pill>
                        case 'tier':
                            return instance.tier
                        case 'actions':
                            return (
                                <div className="flex gap-2">
                                    {instance.status === 'running' ? (
                                        <button
                                            onClick={() => onAction(instance.tenant_id, 'suspend')}
                                            disabled={actionLoading === `${instance.tenant_id}-suspend`}
                                            className="px-3 py-1 text-xs bg-yellow-100 text-yellow-800 rounded hover:bg-yellow-200 disabled:opacity-50"
                                        >
                                            {actionLoading === `${instance.tenant_id}-suspend` ? '...' : 'Suspend'}
                                        </button>
                                    ) : (
                                        <button
                                            onClick={() => onAction(instance.tenant_id, 'resume')}
                                            disabled={actionLoading === `${instance.tenant_id}-resume`}
                                            className="px-3 py-1 text-xs bg-green-100 text-green-800 rounded hover:bg-green-200 disabled:opacity-50"
                                        >
                                            {actionLoading === `${instance.tenant_id}-resume` ? '...' : 'Resume'}
                                        </button>
                                    )}
                                    <button
                                        onClick={() => {
                                            if (confirm('Are you sure you want to delete this instance? This cannot be undone.')) {
                                                onAction(instance.tenant_id, 'delete')
                                            }
                                        }}
                                        disabled={actionLoading === `${instance.tenant_id}-delete`}
                                        className="px-3 py-1 text-xs bg-red-100 text-red-800 rounded hover:bg-red-200 disabled:opacity-50"
                                    >
                                        {actionLoading === `${instance.tenant_id}-delete` ? '...' : 'Delete'}
                                    </button>
                                </div>
                            )
                    }
                }}
            </AdminGrid>
            {view.total > 0 && (
                <AdminPager
                    label="K8s instances"
                    page={view.page}
                    size={grid.size}
                    count={view.rows.length}
                    total={view.total}
                    onPage={grid.showPage}
                    onSize={grid.showSize}
                />
            )}
        </div>
    )
}

export default function AdminDashboard() {
    const { data: session, status } = useSession()
    const router = useRouter()
    const [activeTab, setActiveTab] = useState<'overview' | 'users' | 'tenants' | 'instances'>('overview')
    const [dashboardData, setDashboardData] = useState<DashboardData | null>(null)
    const [users, setUsers] = useState<User[]>([])
    const [tenants, setTenants] = useState<Tenant[]>([])
    const [instances, setInstances] = useState<Instance[]>([])
    const [alerts, setAlerts] = useState<Alert[]>([])
    const [loading, setLoading] = useState(true)
    const [error, setError] = useState<string | null>(null)
    const [actionLoading, setActionLoading] = useState<string | null>(null)

    const API_BASE = process.env.NEXT_PUBLIC_API_URL || 'http://localhost:8000'

    // Check if user has admin role
    const isAdmin = (session?.user as any)?.roles?.includes('admin') ||
        (session?.user as any)?.roles?.includes('a2a-admin') ||
        (session?.user as any)?.role === 'admin'

    useEffect(() => {
        if (status === 'loading') return
        if (!session) {
            router.push('/login')
            return
        }

        // Check if token refresh failed - force re-login
        if ((session as any)?.error === 'RefreshAccessTokenError') {
            console.error('Token refresh failed, signing out...')
            signOut({ callbackUrl: '/login?error=session_expired' })
            return
        }

        if (!isAdmin) {
            router.push('/dashboard')
            return
        }
        fetchDashboardData()
    }, [session, status, isAdmin])

    const fetchDashboardData = async () => {
        setLoading(true)
        setError(null)
        try {
            // accessToken is on the session object directly, not session.user
            const token = (session as any)?.accessToken

            if (!token) {
                throw new Error('No access token available')
            }

            const headers = {
                'Authorization': `Bearer ${token}`,
                'Content-Type': 'application/json'
            }

            const [dashboardRes, alertsRes, tenantsRes] = await Promise.all([
                fetch(`${API_BASE}/v1/admin/dashboard`, { headers, credentials: 'omit' }),
                fetch(`${API_BASE}/v1/admin/alerts`, { headers, credentials: 'omit' }),
                fetch(`${API_BASE}/v1/admin/tenants?limit=50`, { headers, credentials: 'omit' })
            ])

            if (!dashboardRes.ok) {
                // Handle 401 - token expired or invalid
                if (dashboardRes.status === 401) {
                    console.error('API returned 401, signing out...')
                    signOut({ callbackUrl: '/login?error=session_expired' })
                    return
                }
                throw new Error(`Failed to fetch dashboard: ${dashboardRes.status}`)
            }

            const data = await dashboardRes.json()
            setDashboardData(data)
            // Map recent_signups to users format for overview
            setUsers((data.recent_signups || []).map((u: any) => ({
                id: u.id,
                email: u.email,
                name: u.name,
                created_at: u.created_at,
                last_login: null,
                tenant_id: null,
                tenant_name: u.tenant
            })))

            if (alertsRes.ok) {
                const alertsData = await alertsRes.json()
                setAlerts(alertsData.alerts || [])
            }

            if (tenantsRes.ok) {
                const tenantsData = await tenantsRes.json()
                setTenants(tenantsData.tenants || [])
            }
        } catch (err) {
            setError(err instanceof Error ? err.message : 'Failed to load dashboard')
        } finally {
            setLoading(false)
        }
    }

    const fetchUsers = async () => {
        try {
            const token = (session as any)?.accessToken
            const res = await fetch(`${API_BASE}/v1/admin/users?limit=50`, {
                headers: { 'Authorization': `Bearer ${token}` },
                credentials: 'omit'
            })
            if (res.ok) {
                const data = await res.json()
                setUsers(data.users || [])
            }
        } catch (err) {
            console.error('Failed to fetch users:', err)
        }
    }

    const fetchTenants = async () => {
        try {
            const token = (session as any)?.accessToken
            const res = await fetch(`${API_BASE}/v1/admin/tenants?limit=50`, {
                headers: { 'Authorization': `Bearer ${token}` },
                credentials: 'omit'
            })
            if (res.ok) {
                const data = await res.json()
                setTenants(data.tenants || [])
            }
        } catch (err) {
            console.error('Failed to fetch tenants:', err)
        }
    }

    const fetchInstances = async () => {
        try {
            const token = (session as any)?.accessToken
            const res = await fetch(`${API_BASE}/v1/admin/instances`, {
                headers: { 'Authorization': `Bearer ${token}` },
                credentials: 'omit'
            })
            if (res.ok) {
                const data = await res.json()
                setInstances(data.instances || [])
            }
        } catch (err) {
            console.error('Failed to fetch instances:', err)
        }
    }

    const handleInstanceAction = async (tenantId: string, action: 'suspend' | 'resume' | 'delete') => {
        setActionLoading(`${tenantId}-${action}`)
        try {
            const token = (session as any)?.accessToken
            const res = await fetch(`${API_BASE}/v1/admin/instances/${tenantId}/${action}`, {
                method: 'POST',
                headers: { 'Authorization': `Bearer ${token}` },
                credentials: 'omit'
            })
            if (res.ok) {
                fetchInstances()
            } else {
                const data = await res.json()
                alert(data.detail || `Failed to ${action} instance`)
            }
        } catch (err) {
            alert(`Failed to ${action} instance`)
        } finally {
            setActionLoading(null)
        }
    }

    useEffect(() => {
        if (activeTab === 'users') fetchUsers()
        if (activeTab === 'tenants') fetchTenants()
        if (activeTab === 'instances') fetchInstances()
    }, [activeTab])

    if (status === 'loading') {
        return (
            <div className="flex items-center justify-center h-full">
                <div className="animate-spin rounded-full h-12 w-12 border-b-2 border-cyan-600"></div>
            </div>
        )
    }

    if (!isAdmin) {
        return (
            <div className="flex items-center justify-center h-full">
                <div className="text-center">
                    <ShieldIcon className="h-16 w-16 text-red-500 mx-auto mb-4" />
                    <h2 className="text-xl font-semibold text-gray-900 dark:text-white">Access Denied</h2>
                    <p className="text-gray-600 dark:text-gray-400 mt-2">You do not have admin privileges.</p>
                </div>
            </div>
        )
    }

    const token = (session as { accessToken?: string } | null)?.accessToken
    // Preserve in-flight switch requests when dashboard metrics finish or refresh.
    const sessionControl = token && <TenantSessionControl key="session-control" apiBase={API_BASE} token={token} />
    const operationalStatus = token && <OperationalStatus apiBase={API_BASE} token={token} />

    if (loading) {
        return (
            <div className="flex h-full flex-col overflow-auto">
                {sessionControl}
                <p role="status" className="text-center text-sm text-gray-500 dark:text-gray-400">Loading dashboard…</p>
            </div>
        )
    }

    if (error) {
        return (
            <div className="flex h-full flex-col overflow-auto">
                {sessionControl}
                {operationalStatus}
                <div className="text-center">
                    <AlertIcon className="h-16 w-16 text-red-500 mx-auto mb-4" />
                    <h2 className="text-xl font-semibold text-gray-900 dark:text-white">Error Loading Dashboard</h2>
                    <p className="text-gray-600 dark:text-gray-400 mt-2">{error}</p>
                    <button
                        onClick={fetchDashboardData}
                        className="mt-4 px-4 py-2 bg-cyan-600 text-white rounded-lg hover:bg-cyan-700"
                    >
                        Retry
                    </button>
                </div>
            </div>
        )
    }

    return (
        <div className="h-full flex flex-col overflow-auto">
            {/* Header */}
            <div className="flex flex-wrap items-center justify-between gap-3 mb-6">
                <div className="flex items-center gap-3">
                    <ShieldIcon className="h-8 w-8 text-cyan-600" />
                    <h1 className="text-2xl font-bold text-gray-900 dark:text-white">Admin Dashboard</h1>
                </div>
                <div className="flex flex-wrap items-center gap-2">
                    <Link
                        href="/dashboard/admin/users"
                        className="flex items-center gap-2 px-4 py-2 text-sm font-medium text-emerald-700 dark:text-emerald-300 bg-emerald-50 dark:bg-emerald-900/30 border border-emerald-200 dark:border-emerald-800 rounded-lg hover:bg-emerald-100 dark:hover:bg-emerald-900/50"
                    >
                        User Management
                    </Link>
                    <Link
                        href="/dashboard/admin/policies"
                        className="flex items-center gap-2 px-4 py-2 text-sm font-medium text-cyan-700 dark:text-cyan-300 bg-cyan-50 dark:bg-cyan-900/30 border border-cyan-200 dark:border-cyan-800 rounded-lg hover:bg-cyan-100 dark:hover:bg-cyan-900/50"
                    >
                        OPA Policy Editor
                    </Link>
                    <button
                        onClick={fetchDashboardData}
                        className="flex items-center gap-2 px-4 py-2 text-sm font-medium text-gray-700 dark:text-gray-300 bg-white dark:bg-gray-800 border border-gray-300 dark:border-gray-600 rounded-lg hover:bg-gray-50 dark:hover:bg-gray-700"
                    >
                        <RefreshIcon className="h-4 w-4" />
                        Refresh
                    </button>
                </div>
            </div>

            {sessionControl}
            {operationalStatus}

            {/* Alerts */}
            {alerts.length > 0 && (
                <div className="mb-6 space-y-2">
                    {alerts.map((alert, idx) => (
                        <div
                            key={idx}
                            className={`p-4 rounded-lg flex items-start gap-3 ${alert.level === 'critical' ? 'bg-red-100 dark:bg-red-900/30 text-red-800 dark:text-red-200' :
                                    alert.level === 'warning' ? 'bg-yellow-100 dark:bg-yellow-900/30 text-yellow-800 dark:text-yellow-200' :
                                        'bg-blue-100 dark:bg-blue-900/30 text-blue-800 dark:text-blue-200'
                                }`}
                        >
                            <AlertIcon className="h-5 w-5 flex-shrink-0 mt-0.5" />
                            <div>
                                <p className="font-medium">{alert.message}</p>
                                {alert.details && <p className="text-sm mt-1 opacity-80">{alert.details}</p>}
                            </div>
                        </div>
                    ))}
                </div>
            )}

            {/* Stats Cards */}
            <div className="grid grid-cols-1 md:grid-cols-2 lg:grid-cols-4 gap-4 mb-6">
                <div className="bg-white dark:bg-gray-800 rounded-xl p-6 shadow-sm border border-gray-200 dark:border-gray-700">
                    <div className="flex items-center gap-4">
                        <div className="p-3 bg-cyan-100 dark:bg-cyan-900/50 rounded-lg">
                            <UsersIcon className="h-6 w-6 text-cyan-600 dark:text-cyan-400" />
                        </div>
                        <div>
                            <p className="text-sm text-gray-600 dark:text-gray-400">Total Users</p>
                            <p className="text-2xl font-bold text-gray-900 dark:text-white">{dashboardData?.users?.total_users || 0}</p>
                            <p className="text-xs text-gray-500 dark:text-gray-500">{dashboardData?.users?.users_last_24h || 0} new (24h)</p>
                        </div>
                    </div>
                </div>

                <div className="bg-white dark:bg-gray-800 rounded-xl p-6 shadow-sm border border-gray-200 dark:border-gray-700">
                    <div className="flex items-center gap-4">
                        <div className="p-3 bg-green-100 dark:bg-green-900/50 rounded-lg">
                            <ServerIcon className="h-6 w-6 text-green-600 dark:text-green-400" />
                        </div>
                        <div>
                            <p className="text-sm text-gray-600 dark:text-gray-400">Total Tenants</p>
                            <p className="text-2xl font-bold text-gray-900 dark:text-white">{dashboardData?.tenants?.total_tenants || 0}</p>
                            <p className="text-xs text-gray-500 dark:text-gray-500">{dashboardData?.tenants?.tenants_with_k8s || 0} with K8s</p>
                        </div>
                    </div>
                </div>

                <div className="bg-white dark:bg-gray-800 rounded-xl p-6 shadow-sm border border-gray-200 dark:border-gray-700">
                    <div className="flex items-center gap-4">
                        <div className="p-3 bg-cyan-100 dark:bg-cyan-900/50 rounded-lg">
                            <ServerIcon className="h-6 w-6 text-cyan-600 dark:text-cyan-400" />
                        </div>
                        <div>
                            <p className="text-sm text-gray-600 dark:text-gray-400">K8s Instances</p>
                            <p className="text-2xl font-bold text-gray-900 dark:text-white">{dashboardData?.k8s_cluster?.total_namespaces || 0}</p>
                            <p className="text-xs text-gray-500 dark:text-gray-500">{dashboardData?.k8s_cluster?.running_instances || 0} running</p>
                        </div>
                    </div>
                </div>

                <div className="bg-white dark:bg-gray-800 rounded-xl p-6 shadow-sm border border-gray-200 dark:border-gray-700">
                    <div className="flex items-center gap-4">
                        <div className="p-3 bg-yellow-100 dark:bg-yellow-900/50 rounded-lg">
                            <CurrencyIcon className="h-6 w-6 text-yellow-600 dark:text-yellow-400" />
                        </div>
                        <div>
                            <p className="text-sm text-gray-600 dark:text-gray-400">Estimated MRR</p>
                            <p className="text-2xl font-bold text-gray-900 dark:text-white">
                                ${dashboardData?.subscriptions?.mrr_estimate?.toLocaleString() || 0}
                            </p>
                            <p className="text-xs text-gray-500 dark:text-gray-500">{dashboardData?.subscriptions?.active_subscriptions || 0} active subs</p>
                        </div>
                    </div>
                </div>
            </div>

            {/* Tier Distribution */}
            {dashboardData?.subscriptions?.subscriptions_by_tier && Object.keys(dashboardData.subscriptions.subscriptions_by_tier).length > 0 && (
                <div className="bg-white dark:bg-gray-800 rounded-xl p-6 shadow-sm border border-gray-200 dark:border-gray-700 mb-6">
                    <h3 className="text-lg font-semibold text-gray-900 dark:text-white mb-4">Tier Distribution</h3>
                    <div className="flex flex-wrap gap-4">
                        {Object.entries(dashboardData.subscriptions.subscriptions_by_tier).map(([tier, count]) => (
                            <div key={tier} className="flex items-center gap-2">
                                <span className={`px-3 py-1 rounded-full text-sm font-medium ${tier === 'enterprise' ? 'bg-cyan-100 text-cyan-800 dark:bg-cyan-900/50 dark:text-cyan-300' :
                                        tier === 'enterprise' ? 'bg-blue-100 text-blue-800 dark:bg-blue-900/50 dark:text-blue-300' :
                                            tier === 'pro' ? 'bg-green-100 text-green-800 dark:bg-green-900/50 dark:text-green-300' :
                                                'bg-gray-100 text-gray-800 dark:bg-gray-700 dark:text-gray-300'
                                    }`}>
                                    {tier}: {count}
                                </span>
                            </div>
                        ))}
                    </div>
                </div>
            )}

            {/* Tabs */}
            <div className="border-b border-gray-200 dark:border-gray-700 mb-6">
                <nav className="flex gap-4">
                    {(['overview', 'users', 'tenants', 'instances'] as const).map((tab) => (
                        <button
                            key={tab}
                            onClick={() => setActiveTab(tab)}
                            className={`py-2 px-4 text-sm font-medium border-b-2 -mb-px transition-colors ${activeTab === tab
                                    ? 'border-cyan-600 text-cyan-600 dark:border-cyan-400 dark:text-cyan-400'
                                    : 'border-transparent text-gray-600 dark:text-gray-400 hover:text-gray-900 dark:hover:text-white'
                                }`}
                        >
                            {tab.charAt(0).toUpperCase() + tab.slice(1)}
                        </button>
                    ))}
                </nav>
            </div>

            {/* Tab Content */}
            <div className="flex-1 overflow-auto">
                {activeTab === 'overview' && (
                    <div className="grid grid-cols-1 lg:grid-cols-2 gap-6">
                        {/* Recent Users */}
                        <div className="self-start bg-white dark:bg-gray-800 rounded-xl shadow-sm border border-gray-200 dark:border-gray-700">
                            <div className="px-4 py-3 border-b border-gray-200 dark:border-gray-700">
                                <h3 className="text-base font-semibold text-gray-900 dark:text-white">Recent Users</h3>
                            </div>
                            <div className="divide-y divide-gray-200 dark:divide-gray-700">
                                {users.slice(0, 5).map((user) => (
                                    <div key={user.id} className="px-4 py-2.5 flex items-center justify-between gap-3">
                                        <div className="min-w-0">
                                            <p className="truncate font-medium text-gray-900 dark:text-white">{user.name || user.email}</p>
                                            <p className="truncate text-sm text-gray-500 dark:text-gray-400">{user.email}</p>
                                        </div>
                                        <span className="shrink-0 text-xs text-gray-400 tabular-nums">
                                            {new Date(user.created_at).toLocaleDateString()}
                                        </span>
                                    </div>
                                ))}
                                {users.length === 0 && (
                                    <p className="px-4 py-3 text-sm text-gray-500 dark:text-gray-400 text-center">No users yet</p>
                                )}
                            </div>
                        </div>

                        {/* Recent Tenants */}
                        <div className="self-start bg-white dark:bg-gray-800 rounded-xl shadow-sm border border-gray-200 dark:border-gray-700">
                            <div className="px-4 py-3 border-b border-gray-200 dark:border-gray-700">
                                <h3 className="text-base font-semibold text-gray-900 dark:text-white">Recent Tenants</h3>
                            </div>
                            <div className="divide-y divide-gray-200 dark:divide-gray-700">
                                {tenants.slice(0, 5).map((tenant) => (
                                    <div key={tenant.id} className="px-4 py-2.5 flex items-center justify-between gap-3">
                                        <div className="min-w-0">
                                            <p className="truncate font-medium text-gray-900 dark:text-white">{tenant.display_name || 'Unnamed'}</p>
                                            <p className="truncate text-sm text-gray-500 dark:text-gray-400">{tenant.realm_name}</p>
                                        </div>
                                        <span className={`shrink-0 px-2 py-0.5 text-xs rounded-full ${tenant.plan === 'enterprise' ? 'bg-cyan-100 text-cyan-800 dark:bg-cyan-900/50 dark:text-cyan-300' :
                                                tenant.plan === 'pro' ? 'bg-green-100 text-green-800 dark:bg-green-900/50 dark:text-green-300' :
                                                    'bg-gray-100 text-gray-800 dark:bg-gray-700 dark:text-gray-300'
                                            }`}>
                                            {tenant.plan || 'free'}
                                        </span>
                                    </div>
                                ))}
                                {tenants.length === 0 && (
                                    <p className="px-4 py-3 text-sm text-gray-500 dark:text-gray-400 text-center">No tenants yet</p>
                                )}
                            </div>
                        </div>
                    </div>
                )}

                {activeTab === 'users' && <UsersTable users={users} />}
                {activeTab === 'tenants' && <TenantsTable tenants={tenants} />}
                {activeTab === 'instances' && (
                    <InstancesTable
                        instances={instances}
                        actionLoading={actionLoading}
                        onAction={handleInstanceAction}
                    />
                )}
            </div>
        </div>
    )
}
