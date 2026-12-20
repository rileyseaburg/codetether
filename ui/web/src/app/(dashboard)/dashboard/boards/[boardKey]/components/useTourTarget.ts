'use client'
import { useEffect, useState } from 'react'

/** Track and listen to a live tour target. @example useTourTarget('button', 'click', done) */
export function useTourTarget(selector: string, eventName: string, onAction: () => void) {
  const [rect, setRect] = useState<DOMRect | null>(null), [mouse, setMouse] = useState<{ x: number; y: number } | null>(null)
  const [near, setNear] = useState(false)
  useEffect(() => {
    let frame = 0, el: Element | null = null
    const update = () => { el = document.querySelector(selector); const r = el?.getBoundingClientRect() ?? null; setRect(r); frame = requestAnimationFrame(update) }
    const action = () => onAction()
    el = document.querySelector(selector); el?.scrollIntoView({ behavior: 'smooth', block: 'center' })
    el?.addEventListener(eventName, action, { passive: ['input', 'change', 'click', 'pointerenter'].includes(eventName) })
    const pointer = (e: PointerEvent) => { const p = { x: e.clientX, y: e.clientY }; setMouse(p); const r = document.querySelector(selector)?.getBoundingClientRect(); setNear(!!r && p.x >= r.left - 24 && p.x <= r.right + 24 && p.y >= r.top - 24 && p.y <= r.bottom + 24) }
    window.addEventListener('pointermove', pointer); window.addEventListener('resize', update); window.addEventListener('scroll', update, true); update()
    return () => { cancelAnimationFrame(frame); el?.removeEventListener(eventName, action); window.removeEventListener('pointermove', pointer); window.removeEventListener('resize', update); window.removeEventListener('scroll', update, true) }
  }, [selector, eventName, onAction])
  return { rect, mouse, near }
}