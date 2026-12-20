const { watchMonitor } = require('../src/lib/monitor-stream')
const event = (id, value, name = 'message') => `id: ${id}\r\nevent: ${name}\r\ndata: ${JSON.stringify(value)}\r\n\r\n`
function stream(text) {
  return new Response(new ReadableStream({ start(controller) {
    for (const byte of new TextEncoder().encode(text)) controller.enqueue(Uint8Array.of(byte))
    controller.close()
  }}), { headers: { 'Content-Type': 'text/event-stream' } })
}
const originalFetch = global.fetch
let controller, options
beforeEach(() => {
  controller = new AbortController()
  global.fetch = jest.fn()
  options = {
    apiUrl: '/api/dev-backend', signal: controller.signal, retryMs: 0,
    getHeaders: () => ({ Authorization: 'Bearer test-secret' }),
    onMessage: jest.fn(), onConnection: jest.fn(), onError: jest.fn(),
  }
})
afterEach(() => { controller.abort(); global.fetch = originalFetch })
test('uses header credentials and resumes exact large cursors without duplicate delivery', async () => {
  const first = '9007199254740993', next = '9007199254740994'
  fetch.mockResolvedValueOnce(stream(event(first, { type: 'connected' }) + event(next, { type: 'agent', content: 'héllo' })))
    .mockResolvedValueOnce(stream(event(next, { type: 'connected' }) + event(next, { type: 'agent', content: 'duplicate' })))
    .mockResolvedValueOnce(new Response('', { status: 403 }))
  await watchMonitor(options)
  expect(options.onMessage.mock.calls).toEqual([[{ type: 'agent', content: 'héllo' }]])
  expect(fetch.mock.calls[1][1].headers['Last-Event-ID']).toBe(next)
  for (const [url, init] of fetch.mock.calls) {
    expect(url).toBe('/api/dev-backend/v1/monitor/stream')
    expect(init.headers.Authorization).toBe('Bearer test-secret')
  }
  expect(options.onConnection).toHaveBeenLastCalledWith(false)
})
test('forbidden or non-stream responses stop without retry', async () => {
  for (const response of [new Response('', { status: 401 }), new Response('<html/>')]) {
    fetch.mockReset().mockResolvedValueOnce(response)
    await watchMonitor(options)
    expect(fetch).toHaveBeenCalledTimes(1)
    expect(options.onError).toHaveBeenCalled()
  }
})
test('abort cancels an open reader', async () => {
  const cancel = jest.fn()
  fetch.mockResolvedValueOnce(new Response(new ReadableStream({ start(c) {
    c.enqueue(new TextEncoder().encode(event('1', { type: 'connected' })))
  }, cancel }), { headers: { 'Content-Type': 'text/event-stream' } }))
  options.onConnection = (connected) => { if (connected) controller.abort() }
  await watchMonitor(options)
  expect(cancel).toHaveBeenCalledTimes(1)
  expect(fetch).toHaveBeenCalledTimes(1)
})
