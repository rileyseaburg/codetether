export const heroMetrics = [
  { value: '60+', label: 'built-in tools' },
  { value: 'OPA', label: 'policy-gated calls' },
  { value: 'SPIFFE', label: 'worker identity' },
]

export const heroTrustSignals = [
  'Rust-native control plane',
  'Forgejo & GitHub PR sync',
  'Live Kanban & SSE board',
  'Isolated worker workspaces',
  'Keycloak SSO + RBAC',
  'MCP + A2A protocols',
]

export const heroPipeline = [
  {
    step: '01',
    title: 'Objective',
    detail: 'Capture the outcome, owner, constraints, and success metric.',
  },
  {
    step: '02',
    title: 'PRD',
    detail:
      'Generate stories, acceptance criteria, dependencies, and quality gates.',
  },
  {
    step: '03',
    title: 'Ralph',
    detail: 'Iterate in fresh contexts, edit real files, test, and commit.',
  },
  {
    step: '04',
    title: 'Control',
    detail: 'Stream events, enforce policy, audit tools, and route workers.',
  },
]

export const ctaOutcomes = [
  'Generate PRDs from rough objectives',
  'Run Ralph loops against real repos',
  'Spawn focused reviewer/tester/doc swarms',
  'Govern tools with OPA and audit trails',
]
