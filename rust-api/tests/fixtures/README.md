# Python compatibility fixtures

`errors.json` was captured on 2026-11-22 from the current working copy of
`a2a_server/a2a_errors.py`, using its real error constructors, `to_jsonrpc_error`,
`to_problem_details`, and `to_http_response` methods. No network or database was
used. Inputs contain only synthetic identifiers and messages.

The 405 cases cover all 15 error classes, nine data variants for each class,
and three request IDs (null, Unicode string, integer above JavaScript's exact
integer range). Data variants include each constructor's default, null, false,
zero, negative floating-point zero, empty array/object/string, and a nonempty
object. Timestamp generation was fixed to `2026-11-22T12:00:00+00:00`; the
instance was `/v1/tasks/fixture`.

The Rust tests consume these captured values directly, without Python or
third-party dependencies. They prove formatter and registry compatibility for
these cases. They do not prove parity of every Python error constructor or
exception-conversion decorator, nor of the separate root JSON-RPC handler.

The source blob hash for `a2a_errors.py` at capture was
`762d4c5327150352c350fc6ee19495d5636c3b44`.

`root_rpc.json` was captured from `JSONRPCRequest`, `JSONRPCResponse`, and
`JSONRPCError` in `a2a_server/models.py` (source blob
`7c6c791212a62dddaa2739853406f3e500c36182`). The response model calls match
`server.py`'s `_create_success_response` and `_create_error_response`.
It covers 20 request model cases, 16 success envelopes and 16 error envelopes.
The fixtures retain nulls within user result dictionaries and error data while
omitting null top-level response fields, as the current Python models do.
These are model-level fixtures, not evidence of a running HTTP endpoint.
