'use client'

import Link from 'next/link'
import { useEffect, useState, type FormEvent } from 'react'
import { AuthLayout } from '@/components/AuthLayout'
import { Button } from '@/components/Button'
import { TextField } from '@/components/Fields'

export default function ResetPasswordForm() {
  const [token, setToken] = useState<string | null>(null)
  const [ready, setReady] = useState(false)
  const [busy, setBusy] = useState(false)
  const [message, setMessage] = useState('')
  const [error, setError] = useState('')

  useEffect(() => {
    const url = new URL(window.location.href)
    const values = url.searchParams.getAll('token')
    if (values.length) {
      url.searchParams.delete('token')
      window.history.replaceState(window.history.state, '', url.pathname + url.search + url.hash)
      if (values.length === 1 && /^[0-9a-f]{64}$/.test(values[0])) {
        setToken(values[0])
      } else {
        setError('This reset link is invalid. Request a new link below.')
      }
    }
    setReady(true)
  }, [])

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (busy || !ready) return
    const form = event.currentTarget
    const data = new FormData(form)
    const password = String(data.get('password') || '')
    if (token && (Array.from(password).length < 8 || new TextEncoder().encode(password).length > 72 || password.includes('\0'))) {
      setError('Use at least 8 characters and at most 72 bytes for your password.')
      return
    }
    if (token && password !== data.get('confirm_password')) {
      setError('The passwords do not match.')
      return
    }
    setBusy(true)
    setError('')
    try {
      const base = (process.env.NEXT_PUBLIC_API_URL || 'https://api.codetether.run').replace(/\/$/, '')
      const response = await fetch(`${base}/v1/users/password-reset/${token ? 'confirm' : 'request'}`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        credentials: 'omit',
        cache: 'no-store',
        referrerPolicy: 'no-referrer',
        body: JSON.stringify(token
          ? { token, new_password: password }
          : { email: String(data.get('email') || '').trim() }),
      })
      if (!response.ok) {
        setError(response.status === 429
          ? 'Too many requests. Wait a minute and try again.'
          : token && response.status === 400
            ? 'This reset link has expired or was already used. Request a new link.'
            : 'Password reset is unavailable right now. Please try again later.')
        return
      }
      form.reset()
      setMessage(token
        ? 'Your password has been updated. You can now sign in.'
        : 'If that email matches an account, a reset link will be sent. Check your inbox.')
      setToken(null)
    } catch {
      setError('Could not connect. Please check your connection and try again.')
    } finally {
      setBusy(false)
    }
  }

  return (
    <AuthLayout title="Reset your password" subtitle="Get back into your CodeTether account.">
      {error && <p role="alert" className="mb-6 text-sm text-red-700">{error}</p>}
      {message ? <p role="status" className="mb-6 text-sm text-gray-700">{message}</p> : !ready ? (
        <p role="status">Loading reset form…</p>
      ) : (
        <form onSubmit={submit} className="space-y-6">
          {token ? <>
            <TextField label="New password" name="password" type="password" autoComplete="new-password" required />
            <TextField label="Confirm new password" name="confirm_password" type="password" autoComplete="new-password" required />
          </> : <TextField label="Email address" name="email" type="email" autoComplete="email" required />}
          <Button type="submit" color="cyan" className="w-full" disabled={busy}>
            {busy ? 'Please wait…' : token ? 'Update password' : 'Send reset link'}
          </Button>
        </form>
      )}
      <div className="mt-6 flex justify-between text-sm text-cyan-700">
        <Link href="/login">Back to sign in</Link>
        {(token || message) && <a href="/reset-password">Request a new link</a>}
      </div>
    </AuthLayout>
  )
}
