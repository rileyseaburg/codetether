import { test, expect } from '@playwright/test'
import { execFileSync, spawn } from 'node:child_process'

test.use({ ignoreHTTPSErrors: true, trace: 'off', video: 'off', screenshot: 'off' })
const baseURL = process.env.BOARD_E2E_BASE_URL, apiURL = process.env.BOARD_E2E_API_URL
const boardKey = process.env.BOARD_E2E_BOARD_KEY || 'SAMPLE', workspaceId = process.env.BOARD_E2E_WORKSPACE_ID || 'ws-a2a-server-mcp'
const workspacePath = process.env.BOARD_E2E_WORKSPACE_PATH || process.cwd().replace(/\/web$/, '')
const sleep = (ms: number) => new Promise(r => setTimeout(r, ms))
async function getUserToken() {
  if (process.env.BOARD_E2E_TOKEN) return process.env.BOARD_E2E_TOKEN
  const issuer = process.env.KEYCLOAK_ISSUER!, body = new URLSearchParams({ grant_type: 'client_credentials', client_id: process.env.KEYCLOAK_CLIENT_ID!, client_secret: process.env.KEYCLOAK_CLIENT_SECRET! })
  const res = await fetch(`${issuer}/protocol/openid-connect/token`, { method: 'POST', body, headers: { 'Content-Type': 'application/x-www-form-urlencoded', 'User-Agent': 'curl/8.5.0' } }); expect(res.ok).toBeTruthy(); return (await res.json()).access_token as string
}

function getWorkerToken() {
  if (process.env.BOARD_E2E_WORKER_TOKEN) return process.env.BOARD_E2E_WORKER_TOKEN
  const output = execFileSync(process.env.SPIRE_AGENT_BIN || '/home/riley/.local/share/spotlessbinco/spire/1.15.3/bin/spire-agent', ['api', 'fetch', 'jwt', '-socketPath', process.env.SPIRE_AGENT_SOCKET || '/home/riley/.local/state/codetether/spire-federated/agent.sock', '-audience', process.env.SPIFFE_AUDIENCE || 'codetether-api', '-output', 'json'], { encoding: 'utf8' })
  const data = JSON.parse(output), svids = (Array.isArray(data) ? data : [data]).flatMap((x: any) => x.svids || []), expected = process.env.SPIFFE_EXPECTED_ID || 'spiffe://codetether.io/dev/hosts/ubuntu-dev/codetether-agent'
  return (svids.find((s: any) => s.spiffe_id === expected) || svids[0]).svid as string
}

async function execute(workerName: string, headers: Record<string, string>, request: any, create: () => Promise<{ ticketKey: string, taskId?: string }>) {
  const workerId = process.env.BOARD_E2E_WORKER_ID || 'wrk-dev-ubuntu-codetether', workerToken = getWorkerToken()
  const child = spawn('codetether', ['worker', '--server', apiURL!, '--token', workerToken, '--name', workerName, '--workspaces', workspacePath, '--no-http-server', '--auto-approve', 'safe', '--print-logs'], { env: { ...process.env, CODETETHER_WORKER_ID: workerId }, stdio: ['ignore', 'pipe', 'pipe'] })
  let logs = ''; child.stdout.on('data', d => logs += d); child.stderr.on('data', d => logs += d)
  try {
    let registered = false
    for (let i = 0; i < 30; i++) { const r = await request.get(`${apiURL}/v1/agent/workers`, { headers }); if (r.ok()) { const text = JSON.stringify(await r.json()); if (text.includes(workerId) || text.includes(workerName)) { registered = true; break } } await sleep(1000) }
    expect(registered, `Worker did not register: ${logs}`).toBeTruthy()
    const { ticketKey, taskId } = await create(); expect(ticketKey, 'Task creation did not return a ticket key').toBeTruthy()
    let result: any, link: any
    for (let i = 0; i < 60; i++) { const r = await request.get(`${apiURL}/v1/tickets/${ticketKey}`, { headers }); if (r.ok()) { result = await r.json(); link = result.task_links?.find((x: any) => x.task_id === taskId) || result.task_links?.[0]; if (['completed', 'failed', 'cancelled'].includes(link?.status)) break } await sleep(3000) }
    expect(link?.status, `Task failed or timed out: ${logs}`).toBe('completed'); expect(['in_review', 'done'].includes(result?.status) || Boolean(link?.completed_at)).toBeTruthy()
  } finally { child.kill('SIGTERM') }
}

test('spawns a board task via API and executes it with a real worker', async ({ request }) => {
  test.skip(!baseURL || !apiURL, 'Set BOARD_E2E_BASE_URL and BOARD_E2E_API_URL to run live E2E')
  test.setTimeout(240_000)
  const token = await getUserToken(), headers = { Authorization: `Bearer ${token}`, 'X-Tenant-ID': process.env.BOARD_E2E_TENANT_ID || 'tenant-quantum-forge', 'Content-Type': 'application/json' }
  const workerId = process.env.BOARD_E2E_WORKER_ID || 'wrk-dev-ubuntu-codetether', agentName = process.env.BOARD_E2E_AGENT_NAME || 'coder'
  const workerName = process.env.BOARD_E2E_AGENT_NAME || 'coder', prompt = '[E2E] Reply with the single word PONG and make no file changes.'
  await execute(workerName, headers, request, async () => { const r = await request.post(`${apiURL}/v1/boards/${boardKey}/prompt`, { headers, data: { title: '[E2E] Worker smoke test', prompt, workspace_id: workspaceId, target_agent_name: agentName, target_worker_id: workerId } }); expect(r.status(), `Prompt failed: ${await r.text()}`).toBe(201); const data = await r.json(); return { ticketKey: data.ticket_key, taskId: data.task_id } })
})

test('spawns a board task via UI and executes it with a real worker', async ({ page, request }) => {
  test.skip(!baseURL || !apiURL || !process.env.KEYCLOAK_E2E_USERNAME || !process.env.KEYCLOAK_E2E_PASSWORD, 'Set board URLs and Keycloak E2E credentials')
  test.setTimeout(240_000)
  const token = await getUserToken(), headers = { Authorization: `Bearer ${token}`, 'X-Tenant-ID': process.env.BOARD_E2E_TENANT_ID || 'tenant-quantum-forge', 'Content-Type': 'application/json' }, workerId = process.env.BOARD_E2E_WORKER_ID || 'wrk-dev-ubuntu-codetether', workerName = process.env.BOARD_E2E_AGENT_NAME || 'coder'
  await execute(workerName, headers, request, async () => {
    const origin = new URL(baseURL!).origin, prompt = '[E2E] Reply with the single word PONG and make no file changes.'
    await page.goto(`${origin}/login`); await page.getByRole('button', { name: /keycloak|single sign|SSO/i }).click(); await page.locator('#username').fill(process.env.KEYCLOAK_E2E_USERNAME!); await page.locator('#password').fill(process.env.KEYCLOAK_E2E_PASSWORD!); await page.locator('#kc-login').click({ noWaitAfter: true })
    await page.waitForURL(u => u.origin === origin, { timeout: 120_000 }); await page.goto(`${origin}/dashboard/boards/${boardKey}`); await page.locator('section[aria-label="Start SDLC task"] textarea').fill(prompt)
    const selects = page.locator('section[aria-label="Start SDLC task"] select'); await selects.nth(1).selectOption(workspaceId); await selects.nth(2).selectOption(workerId); await page.getByRole('button', { name: /Kick Off Task → PR/i }).click()
    return { ticketKey: ((await page.getByRole('status').innerText()).match(/[A-Z][A-Z0-9]+-\d+/) || [])[0] || '' }
  })
})