'use client'

import { useEffect, useRef } from 'react'

export function isPageVisible(): boolean {
  return typeof document === 'undefined' || document.visibilityState !== 'hidden'
}

/**
 * Runs a polling callback on an interval while the browser tab is visible.
 * Skips ticks while the tab is hidden and runs a single catch-up tick when
 * the tab returns to the foreground.
 */
export function useVisibilityInterval(
  callback: () => void,
  delayMs: number | null,
) {
  const callbackRef = useRef(callback)

  useEffect(() => {
    callbackRef.current = callback
  }, [callback])

  useEffect(() => {
    if (delayMs === null || delayMs <= 0) return

    let skippedWhileHidden = false

    const tick = () => {
      if (isPageVisible()) {
        skippedWhileHidden = false
        callbackRef.current()
      } else {
        skippedWhileHidden = true
      }
    }

    const onVisibilityChange = () => {
      if (isPageVisible() && skippedWhileHidden) {
        skippedWhileHidden = false
        callbackRef.current()
      }
    }

    const interval = setInterval(tick, delayMs)
    if (typeof document !== 'undefined') {
      document.addEventListener('visibilitychange', onVisibilityChange)
    }

    return () => {
      clearInterval(interval)
      if (typeof document !== 'undefined') {
        document.removeEventListener('visibilitychange', onVisibilityChange)
      }
    }
  }, [delayMs])
}
