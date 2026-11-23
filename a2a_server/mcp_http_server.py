"""
HTTP/SSE-based MCP Server for external agent connections.

This allows external agents to connect to the MCP server over HTTP
instead of stdio, enabling distributed agent synchronization.

Integrates with the A2A server to expose actual agent capabilities as MCP tools.
"""

import asyncio
import json
import logging
import os
from typing import Any, Dict, List, Optional
from datetime import datetime

from fastapi import FastAPI, HTTPException, Request
from fastapi.responses import StreamingResponse, JSONResponse
from pydantic import BaseModel
import uvicorn

from .monitor_api import (
    monitor_router,
    nextauth_router,
    agent_router,
    voice_router,
    get_agent_bridge,
)
from .worker_sse import (
    worker_sse_router,
)

logger = logging.getLogger(__name__)

# Import marketing tools (disabled by default - these call external Spotless Bin Co APIs)
# Enable with MARKETING_TOOLS_ENABLED=true if running the Spotless backend
MARKETING_TOOLS_ENABLED = (
    os.environ.get('MARKETING_TOOLS_ENABLED', 'false').lower() == 'true'
)

if MARKETING_TOOLS_ENABLED:
    try:
        from .marketing_tools import (
            get_marketing_tools,
            MARKETING_TOOL_HANDLERS,
        )

        MARKETING_TOOLS_AVAILABLE = True
        logger.info('Marketing tools enabled (MARKETING_TOOLS_ENABLED=true)')
    except ImportError:
        MARKETING_TOOLS_AVAILABLE = False
        get_marketing_tools = lambda: []
        MARKETING_TOOL_HANDLERS = {}
        logger.warning('Marketing tools requested but import failed')
else:
    MARKETING_TOOLS_AVAILABLE = False
    get_marketing_tools = lambda: []
    MARKETING_TOOL_HANDLERS = {}

# Import user authentication router for self-service signups
try:
    from .user_auth import router as user_auth_router

    USER_AUTH_AVAILABLE = True
except ImportError:
    USER_AUTH_AVAILABLE = False
    user_auth_router = None

# Import OAuth 2.1 provider for MCP protocol compliance
try:
    from .oauth_provider import router as oauth_router

    OAUTH_AVAILABLE = True
except ImportError:
    OAUTH_AVAILABLE = False
    oauth_router = None


class MCPRequest(BaseModel):
    """MCP JSON-RPC request."""

    jsonrpc: str = '2.0'
    id: Optional[int] = None
    method: str
    params: Optional[Dict[str, Any]] = None


class MCPResponse(BaseModel):
    """MCP JSON-RPC response."""

    jsonrpc: str = '2.0'
    id: Optional[int] = None
    result: Optional[Any] = None
    error: Optional[Dict[str, Any]] = None


class MCPHTTPServer:
    """HTTP-based MCP server that exposes A2A agent capabilities as MCP tools."""

    # Session state storage for active codebase per session
    _session_codebases: Dict[str, str] = {}  # session_id -> codebase_id
    _default_codebase_id: Optional[str] = None  # Global default if no session

    def __init__(
        self, host: str = '0.0.0.0', port: int = 9000, a2a_server=None
    ):
        self.host = host
        self.port = port
        self.a2a_server = a2a_server  # Reference to A2A server
        self.app = FastAPI(title='MCP HTTP Server', version='1.0.0')

        # Include the monitor router for UI and monitoring endpoints
        self.app.include_router(monitor_router)

        # Include agent router for worker task management API (/v1/agent/*)
        self.app.include_router(agent_router)

        # Include voice router for voice session management
        self.app.include_router(voice_router)

        # Include NextAuth compatibility routes for Cypress
        self.app.include_router(nextauth_router)

        # Include Worker SSE router for push-based task distribution
        self.app.include_router(worker_sse_router)

        # Include User Auth router for self-service registration (mid-market)
        if USER_AUTH_AVAILABLE and user_auth_router:
            self.app.include_router(user_auth_router)

        # Include OAuth 2.1 provider for MCP protocol compliance
        if OAUTH_AVAILABLE and oauth_router:
            self.app.include_router(oauth_router)

        self._setup_routes()

    def _get_tools_from_a2a_server(self) -> List[Dict[str, Any]]:
        """Get MCP tools for A2A operations.

        These tools work regardless of whether an A2A server instance is passed -
        they call the A2A REST API (configured via A2A_SERVER_URL env var).
        """
        tools = [
            # Core A2A operations exposed as MCP tools
            {
                'name': 'get_current_codebase',
                'description': "Get the current codebase context. Returns codebase_id, name, and path for the codebase this MCP server is connected to. Use this to get the correct codebase_id for task creation. If no specific codebase is set, returns the default 'global' codebase info.",
                'inputSchema': {'type': 'object', 'properties': {}},
            },
            {
                'name': 'delete_codebase',
                'description': 'Unregister a codebase. This removes it from the system but does not delete any files.',
                'inputSchema': {
                    'type': 'object',
                    'properties': {
                        'codebase_id': {
                            'type': 'string',
                            'description': 'The codebase ID to delete',
                        },
                    },
                    'required': ['codebase_id'],
                },
            },
            {
                'name': 'set_active_codebase',
                'description': 'Set the active/default codebase for this session. Subsequent task operations will use this codebase automatically if no codebase_id is specified.',
                'inputSchema': {
                    'type': 'object',
                    'properties': {
                        'codebase_id': {
                            'type': 'string',
                            'description': 'The codebase ID to set as active (use list_codebases to find IDs)',
                        },
                    },
                    'required': ['codebase_id'],
                },
            },
            {
                'name': 'get_active_codebase',
                'description': 'Get the currently active codebase for this session.',
                'inputSchema': {'type': 'object', 'properties': {}},
            },
        ]

        # Add marketing tools if available
        if MARKETING_TOOLS_AVAILABLE:
            tools.extend(get_marketing_tools())
            logger.info(f'Added {len(get_marketing_tools())} marketing tools')

        return tools

    def _get_fallback_tools(self) -> List[Dict[str, Any]]:
        """Fallback tools when no A2A server is available."""
        fallback = [
            {
                'name': 'echo',
                'description': 'Echo back a message',
                'inputSchema': {
                    'type': 'object',
                    'properties': {
                        'message': {
                            'type': 'string',
                            'description': 'Message to echo',
                        }
                    },
                    'required': ['message'],
                },
            }
        ]

        # Still include marketing tools even without A2A server
        if MARKETING_TOOLS_AVAILABLE:
            fallback.extend(get_marketing_tools())

        return fallback

    def _setup_routes(self):
        """Set up HTTP routes for MCP."""

        @self.app.get('/')
        async def root():
            """Health check endpoint."""
            return {
                'status': 'ok',
                'server': 'MCP HTTP Server',
                'version': '1.0.0',
                'endpoints': {
                    'rpc': '/mcp/v1/rpc',
                    'sse': '/mcp/v1/sse',
                    'message': '/mcp/v1/message',
                    'tools': '/mcp/v1/tools',
                    'health': '/',
                },
            }

        @self.app.get('/mcp/v1/sse')
        async def handle_sse(request: Request):
            """Handle SSE connections for MCP."""

            async def event_generator():
                """Generate SSE events."""
                try:
                    # Send initial connection event with the message endpoint URL
                    # The MCP SDK SSEClientTransport expects the endpoint event data
                    # to be a URL path that it will POST messages to
                    yield f'event: endpoint\ndata: /mcp/v1/message\n\n'

                    # Keep connection alive
                    while True:
                        # Send periodic ping to keep connection alive
                        await asyncio.sleep(30)
                        yield f'event: ping\ndata: {json.dumps({"timestamp": datetime.now().isoformat()})}\n\n'

                except asyncio.CancelledError:
                    logger.info('SSE connection closed')
                    raise
                except Exception as e:
                    logger.error(f'Error in SSE stream: {e}')
                    raise

            return StreamingResponse(
                event_generator(),
                media_type='text/event-stream',
                headers={
                    'Cache-Control': 'no-cache',
                    'Connection': 'keep-alive',
                    'X-Accel-Buffering': 'no',
                },
            )

        @self.app.get('/mcp')
        async def mcp_root(request: Request):
            """MCP SSE endpoint root - redirects to SSE endpoint."""
            # Check if client accepts SSE
            accept = request.headers.get('accept', '')
            if 'text/event-stream' in accept:
                # Forward to SSE handler
                return await handle_sse(request)
            else:
                # Return info about available endpoints
                return {
                    'jsonrpc': '2.0',
                    'protocol': 'mcp',
                    'version': '1.0.0',
                    'capabilities': {'tools': True, 'sse': True},
                    'endpoints': {
                        'sse': '/mcp/v1/sse',
                        'message': '/mcp/v1/message',
                        'rpc': '/mcp/v1/rpc',
                        'tools': '/mcp/v1/tools',
                    },
                }

        @self.app.post('/mcp')
        async def mcp_post(request: Request):
            """Handle POST messages to /mcp for SSE transport."""
            # Forward to the RPC handler
            return await handle_rpc(request)

        @self.app.get('/mcp/v1/tools')
        async def list_tools():
            """List available MCP tools - exposes A2A agents as tools."""
            # Get tools dynamically from connected A2A server
            tools = self._get_tools_from_a2a_server()
            return {'tools': tools}

        @self.app.post('/mcp/v1/message')
        async def handle_message(request: Request):
            """Handle POST messages from SSE clients."""
            # This handles the same requests as RPC but for SSE clients
            return await handle_rpc(request)

        @self.app.post('/mcp/v1/rpc')
        async def handle_rpc(request: Request):
            """Handle MCP JSON-RPC requests with Streamable HTTP support.

            - Accepts JSON-RPC notifications (no id) -> returns 202 Accepted
            - Accepts JSON-RPC requests -> returns JSON or SSE stream depending on Accept header
            - Basic protocol version header and Origin validation
            """
            try:
                # Validate MCP Protocol header if present
                protocol_version = request.headers.get('mcp-protocol-version')
                if protocol_version and protocol_version not in (
                    '2025-06-18',
                    '2024-11-05',
                    '2025-03-26',
                ):
                    return JSONResponse(
                        {'error': 'Unsupported MCP-Protocol-Version'},
                        status_code=400,
                    )

                # Basic Origin check - allow localhost by default
                origin = request.headers.get('origin')
                if origin and origin not in (
                    'http://localhost',
                    'http://127.0.0.1',
                ):
                    logger.warning(
                        f'Received request from unusual Origin: {origin}'
                    )

                # GET requests: return SSE stream (legacy behavior / convenience)
                if request.method == 'GET':
                    return await handle_sse(request)

                # Read request body and parse JSON-RPC payload
                body_bytes = await request.body()
                if not body_bytes:
                    raise HTTPException(
                        status_code=400,
                        detail='Empty request body - expected JSON-RPC payload',
                    )

                try:
                    payload = json.loads(body_bytes.decode('utf-8'))
                except Exception:
                    raise HTTPException(
                        status_code=400, detail='Invalid JSON in request body'
                    )

                # Detect if client mistakenly sent JSON in URL path
                if (
                    '%7B' in request.url.path
                    or '{"jsonrpc"' in request.url.path
                ):
                    return JSONResponse(
                        {
                            'error': 'Invalid request: JSON appears to be URL-encoded in the path. Use POST with JSON body.'
                        },
                        status_code=400,
                    )

                method = payload.get('method')
                request_id = payload.get('id')
                params = payload.get('params', {}) or {}

                # Notification (no id): process in background and return 202 Accepted
                if request_id is None:
                    asyncio.create_task(
                        self._call_tool_from_payload(method, params)
                    )
                    return JSONResponse(status_code=202, content=None)

                # Handle some predefined MCP methods
                if method == 'initialize':
                    # Return initialization result and prefer new protocol version
                    init_result = {
                        'protocolVersion': '2025-06-18',
                        'capabilities': {'tools': {}},
                        'serverInfo': {
                            'name': 'a2a-server',
                            'version': '0.1.0',
                        },
                    }
                    return JSONResponse(
                        content={
                            'jsonrpc': '2.0',
                            'id': request_id,
                            'result': init_result,
                        }
                    )

                if method == 'tools/list':
                    tools_response = await list_tools()
                    return JSONResponse(
                        content={
                            'jsonrpc': '2.0',
                            'id': request_id,
                            'result': tools_response,
                        }
                    )

                # Build JSON-RPC response helper
                # Per JSON-RPC 2.0 spec: response MUST have either result OR error, not both
                def make_response(id_val, result=None, error=None):
                    response = {
                        'jsonrpc': '2.0',
                        'id': id_val,
                    }
                    if error is not None:
                        response['error'] = error
                    else:
                        response['result'] = result
                    return response

                # Per MCP spec: server can choose to respond with JSON or SSE
                # We prefer JSON for simple request/response (more compatible)
                # SSE is only used when client explicitly requests it via query param
                # or when streaming long-running operations
                use_sse = (
                    request.query_params.get('stream', '').lower() == 'true'
                )

                if use_sse:

                    async def event_generator():
                        # Open stream for this request
                        yield f'data: {json.dumps({"type": "connected", "id": request_id})}\n\n'
                        try:
                            if method == 'tools/call':
                                result = await self._call_tool(
                                    params.get('name'),
                                    params.get('arguments', {}),
                                )
                            else:
                                response = make_response(
                                    request_id,
                                    error={
                                        'code': -32601,
                                        'message': f'Method not found: {method}',
                                    },
                                )
                                yield f'data: {json.dumps(response)}\n\n'
                                return
                            response = make_response(request_id, result=result)
                            yield f'data: {json.dumps(response)}\n\n'
                        except Exception as e:
                            response = make_response(
                                request_id,
                                error={'code': -32603, 'message': str(e)},
                            )
                            yield f'data: {json.dumps(response)}\n\n'

                    return StreamingResponse(
                        event_generator(),
                        media_type='text/event-stream',
                        headers={
                            'Cache-Control': 'no-cache',
                            'Connection': 'keep-alive',
                            'X-Accel-Buffering': 'no',
                        },
                    )

                # Default: return single JSON response
                try:
                    if method == 'tools/call':
                        result = await self._call_tool(
                            params.get('name'), params.get('arguments', {})
                        )
                    else:
                        response = make_response(
                            request_id,
                            error={
                                'code': -32601,
                                'message': f'Method not found: {method}',
                            },
                        )
                        return JSONResponse(content=response, status_code=400)
                    response = make_response(request_id, result=result)
                    return JSONResponse(content=response)
                except Exception as e:
                    response = make_response(
                        request_id, error={'code': -32603, 'message': str(e)}
                    )
                    return JSONResponse(content=response, status_code=500)

            except HTTPException:
                raise
            except Exception as e:
                logger.error(f'Error handling RPC: {e}')
                return JSONResponse(
                    {
                        'jsonrpc': '2.0',
                        'error': {'code': -32603, 'message': str(e)},
                    },
                    status_code=500,
                )

    async def _call_tool(
        self, tool_name: str, arguments: Dict[str, Any]
    ) -> Dict[str, Any]:
        """Execute A2A operations based on tool name.

        Tools work by calling the agent bridge or REST APIs directly,
        not requiring an in-process A2A server reference.
        """
        try:
            if tool_name == 'get_current_codebase':
                return await self._get_current_codebase()




            elif tool_name == 'delete_codebase':
                return await self._delete_codebase(arguments)

            elif tool_name == 'set_active_codebase':
                return await self._set_active_codebase(arguments)

            elif tool_name == 'get_active_codebase':
                return await self._get_active_codebase()

            # Check if it's a marketing tool
            elif (
                MARKETING_TOOLS_AVAILABLE
                and tool_name in MARKETING_TOOL_HANDLERS
            ):
                handler = MARKETING_TOOL_HANDLERS[tool_name]
                return await handler(arguments)

            else:
                return {'error': f'Unknown tool: {tool_name}'}

        except Exception as e:
            logger.error(f'Error calling tool {tool_name}: {e}', exc_info=True)
            return {'error': f'Tool execution error: {str(e)}'}

    async def _call_tool_from_payload(
        self, method: str, params: Dict[str, Any]
    ) -> None:
        """Execute a tool call-style request from a JSON-RPC payload (used for notifications)."""
        try:
            if not method:
                return
            if method == 'tools/call':
                tool_name = params.get('name')
                arguments = params.get('arguments', {})
                await self._call_tool(tool_name, arguments)
            else:
                # No-op for other MCP methods at this time
                return
        except Exception as exc:
            logger.error(f'Error processing notification {method}: {exc}')

    async def _get_current_codebase(self) -> Dict[str, Any]:
        """Get the current codebase context from the bridge."""
        bridge = get_agent_bridge()
        if bridge is None:
            return {'error': 'Agent bridge not available'}

        # Get all codebases and find the one we're running in
        codebases = bridge.list_codebases()

        # Try to determine which codebase we're in based on the working directory
        import os

        cwd = os.getcwd()

        # Find the codebase that matches our current working directory
        current_codebase = None
        for cb in codebases:
            if cb.path and cwd.startswith(cb.path):
                # Prefer more specific matches (longer paths)
                if current_codebase is None or len(cb.path) > len(
                    current_codebase.path
                ):
                    current_codebase = cb

        # If no match, look for a codebase named "global" or return the first one
        if current_codebase is None:
            for cb in codebases:
                if cb.name == 'global':
                    current_codebase = cb
                    break

        if current_codebase is None and codebases:
            current_codebase = codebases[0]

        if current_codebase is None:
            return {
                'error': 'No codebase found',
                'hint': 'Register a codebase first or use list_codebases to see available options',
            }

        return {
            'codebase_id': current_codebase.id,
            'name': current_codebase.name,
            'path': current_codebase.path,
            'worker_id': current_codebase.worker_id,
            'status': current_codebase.status,
            'description': current_codebase.description,
        }

    async def _get_codebase(self, args: Dict[str, Any]) -> Dict[str, Any]:
        """Get detailed information about a specific codebase."""
        import aiohttp

        codebase_id = args.get('codebase_id')
        if not codebase_id:
            return {'error': 'codebase_id is required'}

        api_url = f'http://localhost:8001/v1/agent/codebases/{codebase_id}'
        try:
            async with aiohttp.ClientSession() as session:
                async with session.get(api_url) as resp:
                    if resp.status == 200:
                        data = await resp.json()
                        return {
                            'codebase_id': data.get('id')
                            or data.get('codebase_id'),
                            'name': data.get('name'),
                            'path': data.get('path'),
                            'worker_id': data.get('worker_id'),
                            'status': data.get('status'),
                            'description': data.get('description'),
                            'created_at': data.get('created_at'),
                        }
                    elif resp.status == 404:
                        return {'error': f'Codebase not found: {codebase_id}'}
                    else:
                        error_text = await resp.text()
                        return {
                            'error': f'Failed to get codebase: {error_text}'
                        }
        except Exception as e:
            return {'error': f'Failed to call codebase API: {str(e)}'}

    async def _delete_codebase(self, args: Dict[str, Any]) -> Dict[str, Any]:
        """Unregister a codebase."""
        import aiohttp

        codebase_id = args.get('codebase_id')
        if not codebase_id:
            return {'error': 'codebase_id is required'}

        api_url = f'http://localhost:8001/v1/agent/codebases/{codebase_id}'
        try:
            async with aiohttp.ClientSession() as session:
                async with session.delete(api_url) as resp:
                    if resp.status in (200, 204):
                        return {
                            'success': True,
                            'codebase_id': codebase_id,
                            'message': f'Codebase {codebase_id} deleted successfully',
                        }
                    elif resp.status == 404:
                        return {'error': f'Codebase not found: {codebase_id}'}
                    else:
                        error_text = await resp.text()
                        return {
                            'error': f'Failed to delete codebase: {error_text}'
                        }
        except Exception as e:
            return {'error': f'Failed to call codebase API: {str(e)}'}

    async def _set_active_codebase(
        self, args: Dict[str, Any]
    ) -> Dict[str, Any]:
        """Set the active codebase for subsequent operations."""
        codebase_id = args.get('codebase_id')
        if not codebase_id:
            return {'error': 'codebase_id is required'}

        # Verify the codebase exists
        result = await self._get_codebase(args)
        if 'error' in result:
            return result

        # Store as the default codebase
        MCPHTTPServer._default_codebase_id = codebase_id

        return {
            'success': True,
            'active_codebase_id': codebase_id,
            'name': result.get('name'),
            'path': result.get('path'),
            'message': f'Active codebase set to "{result.get("name")}" ({codebase_id})',
        }

    async def _get_active_codebase(self) -> Dict[str, Any]:
        """Get the currently active codebase."""
        codebase_id = MCPHTTPServer._default_codebase_id

        if not codebase_id:
            return {
                'active_codebase_id': None,
                'message': 'No active codebase set. Use set_active_codebase or list_codebases to select one.',
            }

        # Get codebase details
        result = await self._get_codebase({'codebase_id': codebase_id})
        if 'error' in result:
            # Codebase was deleted or doesn't exist anymore
            MCPHTTPServer._default_codebase_id = None
            return {
                'active_codebase_id': None,
                'message': 'Previously active codebase no longer exists. Use set_active_codebase to select a new one.',
            }

        return {
            'active_codebase_id': codebase_id,
            'name': result.get('name'),
            'path': result.get('path'),
            'worker_id': result.get('worker_id'),
            'status': result.get('status'),
        }

    async def start(self):
        """Start the HTTP MCP server."""
        logger.info(f'Starting MCP HTTP server on {self.host}:{self.port}')
        config = uvicorn.Config(
            self.app, host=self.host, port=self.port, log_level='info'
        )
        server = uvicorn.Server(config)
        await server.serve()


async def run_mcp_http_server(
    host: str = '0.0.0.0', port: int = 9000, a2a_server=None
):
    """Run the MCP HTTP server connected to an A2A server."""
    server = MCPHTTPServer(host=host, port=port, a2a_server=a2a_server)
    await server.start()


if __name__ == '__main__':
    import argparse

    parser = argparse.ArgumentParser(description='MCP HTTP Server')
    parser.add_argument(
        '--port', '-p', type=int, default=9000, help='Port to run on'
    )
    parser.add_argument(
        '--host', '-H', type=str, default='0.0.0.0', help='Host to bind to'
    )
    args = parser.parse_args()
    asyncio.run(run_mcp_http_server(host=args.host, port=args.port))
