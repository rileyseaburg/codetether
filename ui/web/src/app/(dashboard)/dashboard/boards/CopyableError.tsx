'use client'
import { useState } from 'react'

/** Error banner with a one-click copy button. @example <CopyableError message={error} /> */
export function CopyableError({ message, className = '', onDismiss }: { message: string; className?: string; onDismiss?: () => void }) {
  const [copied, setCopied] = useState(false)
  const copy = () => {
    void navigator.clipboard?.writeText(message)
    setCopied(true)
    window.setTimeout(() => setCopied(false), 1500)
  }
  return (
    <div
      role="alert"
      className={`flex items-start justify-between gap-3 rounded border border-red-200 bg-red-50 p-3 text-sm text-red-800 dark:border-red-900/60 dark:bg-red-950/40 dark:text-red-300 ${className}`}
    >
      <span className="min-w-0 break-words whitespace-pre-wrap">{message}</span>
      <div className="flex shrink-0 items-center gap-2">
        <button
          type="button"
          onClick={copy}
          className="rounded border border-red-300 bg-white px-2 py-0.5 text-xs font-medium text-red-800 hover:bg-red-100 dark:border-red-800 dark:bg-red-950 dark:text-red-200 dark:hover:bg-red-900"
        >
          {copied ? 'Copied!' : 'Copy'}
        </button>
        {onDismiss && (
          <button
            type="button"
            aria-label="Dismiss board error"
            onClick={onDismiss}
            className="rounded px-2 py-0.5 text-xs hover:bg-red-200 dark:hover:bg-red-900"
          >
            Dismiss
          </button>
        )}
      </div>
    </div>
  )
}
