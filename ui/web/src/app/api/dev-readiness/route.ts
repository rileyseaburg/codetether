// Report the local probe result as dashboard data. The API's /health/ready
// remains a deployment probe and must continue to return 503 during cutover.
export async function GET() {
  const origin = process.env.CODETETHER_DEV_API_URL
  if (process.env.NODE_ENV !== 'development' || !origin) {
    return new Response(null, { status: 404 })
  }
  const report = (status: string, reason?: string) =>
    Response.json({ status, reason }, { headers: { 'Cache-Control': 'no-store' } })
  try {
    const probe = await fetch(new URL('/health/ready', origin), {
      cache: 'no-store', redirect: 'error', signal: AbortSignal.timeout(5000),
    })
    if (probe.status === 200) return report('ready')
    if (probe.status === 503) {
      const body = await probe.json().catch(() => null)
      return report('not_ready', body?.reason === 'application_cutover_incomplete'
        ? 'application_cutover_incomplete' : undefined)
    }
  } catch {
    // Never expose the backend address or transport error to the browser.
  }
  return report('unavailable')
}
