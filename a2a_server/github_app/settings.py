"""Legacy environment settings still consumed by Python Forgejo routing."""
import os


APP_SLUG = (
    os.environ.get('GITHUB_APP_SLUG', 'codetether').strip() or 'codetether'
)

DEFAULT_MODEL_REF = 'openai-codex/gpt-5.6-luna-fast:max'

MODEL_REF = (
    os.environ.get('GITHUB_APP_MODEL_REF', DEFAULT_MODEL_REF).strip()
    or DEFAULT_MODEL_REF
)

TASK_PRIORITY = int(os.environ.get('GITHUB_APP_TASK_PRIORITY', '100'))

TARGET_AGENT = os.environ.get('GITHUB_APP_TARGET_AGENT', '').strip()

TARGET_WORKER_ID = os.environ.get('GITHUB_APP_TARGET_WORKER_ID', '').strip()

PREFERRED_AGENTS = tuple(
    part.strip()
    for part in os.environ.get(
        'GITHUB_APP_PREFERRED_AGENTS',
        'harvester,knative-worker',
    ).split(',')
    if part.strip()
)

TARGET_CAPABILITIES = tuple(
    part.strip()
    for part in os.environ.get(
        'GITHUB_APP_TARGET_CAPABILITIES',
        os.environ.get(
            'GITHUB_APP_REQUIRED_CAPABILITIES',
            'persistent-workspace',
        ),
    ).split(',')
    if part.strip()
)
