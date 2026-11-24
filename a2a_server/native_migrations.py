"""Temporary Python bridge to the authoritative Rust schema migrator."""

import asyncio
import json
import os
from pathlib import Path

_REPORT_LIMIT = 65536
_TIMEOUT = 180


def _executable() -> str:
    configured = os.environ.get('CODETETHER_MIGRATE_BIN')
    if configured:
        return configured
    local = Path(__file__).resolve().parent.parent / 'rust-api/target/debug/codetether-migrate'
    return str(local) if local.is_file() else 'codetether-migrate'


def _report(raw: bytes) -> dict:
    try:
        report = json.loads(raw)
        if not isinstance(report, dict) or set(report) != {'applied', 'skipped', 'failed'}:
            raise ValueError
        if report['failed'] != []:
            raise ValueError
        names = []
        for field in ('applied', 'skipped'):
            values = report[field]
            if not isinstance(values, list):
                raise ValueError
            for value in values:
                if not isinstance(value, str) or not 1 <= len(value) <= 256 or any(ord(c) < 32 for c in value):
                    raise ValueError
            names.extend(values)
        if len(names) != len(set(names)):
            raise ValueError
        return report
    except (ValueError, TypeError, UnicodeError):
        raise RuntimeError('Native migrator returned an invalid report') from None


async def run(database_url: str, *, enable_rls: bool = False) -> dict:
    """Run without a shell, keep credentials out of arguments, and reap on failure."""
    args = ['--json'] + (['--enable-rls'] if enable_rls else [])
    try:
        process = await asyncio.create_subprocess_exec(
            _executable(), *args,
            env={**os.environ, 'DATABASE_URL': database_url},
            stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.DEVNULL,
        )
    except OSError:
        raise RuntimeError('Cannot start codetether-migrate; build it or set CODETETHER_MIGRATE_BIN') from None

    async def collect():
        raw = bytearray()
        while chunk := await process.stdout.read(min(4096, _REPORT_LIMIT + 1 - len(raw))):
            raw.extend(chunk)
            if len(raw) > _REPORT_LIMIT:
                raise RuntimeError('Native migration report exceeded its size limit')
        if await process.wait() != 0:
            raise RuntimeError('Native database migration failed; inspect with codetether-migrate')
        return _report(raw)

    try:
        return await asyncio.wait_for(collect(), timeout=_TIMEOUT)
    except TimeoutError:
        raise RuntimeError('Native database migration timed out') from None
    finally:
        if process.returncode is None:
            try:
                process.kill()
            except ProcessLookupError:
                pass
            await process.wait()
