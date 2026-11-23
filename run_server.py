#!/usr/bin/env python3
"""
Legacy Python application runner.

Use scripts/run-api for the native A2A/MCP API. This runner only hosts
remaining Python application routes during migration.
"""

import asyncio
import logging
import sys
import argparse
import os

from a2a_server.config import load_config, create_agent_config
from a2a_server.agent_card import create_agent_card
from a2a_server.task_manager import PersistentTaskManager
from a2a_server.redis_task_manager import RedisTaskManager
from a2a_server.message_broker import MessageBroker, InMemoryMessageBroker
from a2a_server.server import A2AServer


def setup_logging(level: str = 'INFO'):
    """Setup logging configuration."""
    logging.basicConfig(
        level=getattr(logging, level.upper()),
        format='%(asctime)s - %(name)s - %(levelname)s - %(message)s',
    )


# Get logger after setup
logger = logging.getLogger(__name__)


async def create_server(
    agent_name: str,
    agent_description: str,
    port: int,
    use_redis: bool = False,
) -> A2AServer:
    """Create the remaining Python application."""
    # Create agent configuration
    agent_config = create_agent_config(
        name=agent_name, description=agent_description, port=port
    )

    # Load config and auto-detect Redis availability
    config = load_config()

    # Auto-detect Redis: try to connect, fall back to in-memory if unavailable
    redis_available = False
    if config.redis_url:
        try:
            # Test if Redis is available
            from a2a_server.redis_task_manager import (
                RedisTaskManager,
                REDIS_AVAILABLE,
            )

            if REDIS_AVAILABLE:
                test_manager = RedisTaskManager(config.redis_url)
                await test_manager.connect()
                await test_manager.disconnect()
                redis_available = True
                print(f'✓ Redis detected and available at {config.redis_url}')
        except Exception as e:
            print(f'⚠ Redis not available ({e}), using PostgreSQL task storage')
            redis_available = False

    # Create components with Redis if available
    if redis_available:
        task_manager = RedisTaskManager(config.redis_url)
        await task_manager.connect()
        message_broker = MessageBroker(config.redis_url)
        print('✓ Using Redis for task persistence and message broker')
    else:
        task_manager = PersistentTaskManager(config.database_url)
        message_broker = InMemoryMessageBroker()
        print('✓ Using PostgreSQL task manager and in-memory message broker')

    # Create authentication callback if needed
    auth_callback = None
    if config.auth_enabled and config.auth_tokens:

        def auth_callback(token: str) -> bool:
            return token in config.auth_tokens.values()

    # The remaining Python app mounts webhook and worker routes only.
    agent_card = create_agent_card(
        name=agent_config.name,
        description=agent_config.description,
        url=agent_config.base_url or f'http://localhost:{port}',
        organization=agent_config.organization,
        organization_url=agent_config.organization_url,
    ).build()
    return A2AServer(
        agent_card=agent_card,
        task_manager=task_manager,
        message_broker=message_broker,
        auth_callback=auth_callback,
    )


async def run_server(args):
    """Run the remaining legacy Python server; native MCP runs in Rust."""
    setup_logging(args.log_level)

    # Handle RLS and migrations if requested
    if hasattr(args, 'run_migrations') and args.run_migrations:
        print('Running database migrations...')
        from a2a_server.database import db_run_migrations

        results = await db_run_migrations()
        if results['applied']:
            print(f'✓ Applied migrations: {", ".join(results["applied"])}')
        if results['skipped']:
            print(
                f'  Skipped (already applied): {", ".join(results["skipped"])}'
            )
        if results['failed']:
            for fail in results['failed']:
                print(f'✗ Failed: {fail["name"]} - {fail["error"]}')

    if hasattr(args, 'enable_rls') and args.enable_rls:
        print('Enabling PostgreSQL Row-Level Security...')
        from a2a_server.database import db_enable_rls, init_rls_config

        result = await db_enable_rls()
        if result['status'] == 'success':
            print(f'✓ {result["message"]}')
            # Enable RLS in the application
            os.environ['RLS_ENABLED'] = 'true'
            init_rls_config()
        else:
            print(f'✗ Failed to enable RLS: {result["message"]}')
            print('  Continuing without RLS...')

    server = await create_server(
        agent_name=args.name,
        agent_description=args.description,
        port=args.port,
        use_redis=args.redis,
    )

    print(f"Starting legacy Python application '{args.name}' on port {args.port}")
    print('A2A and MCP requests must use the native Rust API.')

    # Start the remaining Python application.
    a2a_task = asyncio.create_task(server.start(host=args.host, port=args.port))

    print('Press Ctrl+C to stop')

    try:
        await a2a_task
    except KeyboardInterrupt:
        print('\nShutting down...')
        await server.stop()
        a2a_task.cancel()


def main():
    parser = argparse.ArgumentParser(description='Legacy Python application routes (no A2A/MCP transport)')
    subparsers = parser.add_subparsers(
        dest='command', help='Available commands'
    )

    # Single server command
    single_parser = subparsers.add_parser('run', help='Run remaining Python routes')
    single_parser.add_argument(
        '--name', default='A2A Coordination Hub', help='Agent name'
    )
    single_parser.add_argument(
        '--description',
        default='Agent-to-Agent communication and task coordination server',
        help='Agent description',
    )
    single_parser.add_argument(
        '--host', default='0.0.0.0', help='Host to bind to'
    )
    single_parser.add_argument(
        '--port', type=int, default=8000, help='Port to bind to'
    )
    single_parser.add_argument(
        '--redis', action='store_true', help='Use Redis message broker'
    )
    single_parser.add_argument(
        '--log-level',
        default='INFO',
        choices=['DEBUG', 'INFO', 'WARNING', 'ERROR'],
    )
    single_parser.add_argument(
        '--enable-rls',
        dest='enable_rls',
        action='store_true',
        default=False,
        help='Enable PostgreSQL Row-Level Security for multi-tenant isolation',
    )
    single_parser.add_argument(
        '--run-migrations',
        dest='run_migrations',
        action='store_true',
        default=False,
        help='Run database migrations on startup',
    )

    # Example configurations
    examples_parser = subparsers.add_parser(
        'examples', help='Show example configurations'
    )

    args = parser.parse_args()

    if args.command == 'run':
        asyncio.run(run_server(args))
    elif args.command == 'examples':
        print('Example configurations:')
        print()
        print('1. Run remaining Python application routes:')
        print("   python run_server.py run --name 'My Agent' --port 8000")
        print()
        print('2. Run with Redis message broker:')
        print('   python run_server.py run --redis')
        print()
        print('3. Run with Row-Level Security enabled:')
        print('   python run_server.py run --enable-rls')
        print()
        print('4. Run database migrations:')
        print('   python run_server.py run --run-migrations')
        print()
        print('5. Environment variables:')
        print('   A2A_HOST=0.0.0.0')
        print('   A2A_PORT=8000')
        print('   A2A_REDIS_URL=redis://localhost:6379')
        print('   A2A_AUTH_ENABLED=true')
        print('   A2A_AUTH_TOKENS=agent1:token123,agent2:token456')
        print('   A2A_LOG_LEVEL=INFO')
        print('   RLS_ENABLED=true           # Enable Row-Level Security')
        print(
            '   RLS_STRICT_MODE=false      # Require tenant context for all queries'
        )
    else:
        parser.print_help()


if __name__ == '__main__':
    main()
