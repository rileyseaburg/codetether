# Rust control-plane migration

This is CodeTether's standard-library-only Rust control plane. It has no third-party crate dependencies. The separate `codetether-agent/` repository remains the worker runtime.

**The application has not cut over.** Normal executable startup applies migrations and serves the implemented APIs on loopback using issuer-bound Keycloak verification. Configured SPIFFE JWT-SVID authentication and native background services are wired into startup; full deployment verification remains incomplete. Root `make dev` now starts the Rust API and web UI; missing APIs still return migration errors. `run-all` and `dev-with-worker` also launch the native API, but end-to-end worker authentication and execution still need verification.

## MCP ownership

The native Rust `/mcp` endpoint owns application tools. The obsolete Python
MCP router and standalone HTTP server have been removed, including their
legacy SSE and REST transport wrappers. Point MCP clients at the native API;
running the remaining Python server does not expose an MCP endpoint.

## GitHub review transport

`github::Client::post_review` submits a commit-bound PR review through the
configured loopback gateway, using the pinned `2026-03-10` API and the documented
[review endpoint](https://docs.github.com/en/rest/pulls/reviews?apiVersion=2026-03-10#create-a-review-for-a-pull-request).
The caller supplies an explicit approve, request-changes, or comment event and
checks current authorization and token expiry immediately before the write.
Bodies are limited to 60,000 UTF-8 bytes. A successful HTTP 200 receipt must match
the PR, commit, exact body, submitted event state, and canonical review URL.

Transport errors, redirects, and malformed or unexpected success responses have
an unknown outcome. There are no automatic retries or fallback writes. An
explicit rejection is returned separately; a future comment fallback must be
reserved durably after that rejection.

`postgres::github_reviews` stores review publication attempts (migration 110).
Reservation binds the operation to its tenant, installation, repository,
workspace, worker, model, PR, commit, event, and exact body. It authorizes before
and after reserving, and returns a private send capability only after commit.
Concurrent calls receive one send capability; replay returns the stored state.
Changed publication content conflicts. Confirmed remote IDs are unique within
the installation/repository; an unknown or old reserved attempt never expires
into an automatic retry.

`Runtime::publish_github_review` connects the reservation to the transport. It
pins the caller's tenant and identity, checks the installation token and workspace
policy during reservation, then checks them again immediately before sending.
Network I/O runs outside database transactions. It records confirmed, rejected,
or uncertain results using the private reservation capability; repeated calls
return the stored state. Review completion scheduling and follow-up orchestration remain to be connected before the Python review publisher
can be removed.

`github::review_result::build` renders the review verdict and stable task marker,
using the existing Forgejo/GitHub verdict precedence. It bounds the final body
to 60,000 UTF-8 bytes without splitting characters and rejects embedded task
markers. The legacy prose parser is compatibility behavior, not authorization:
an `APPROVED` result alone must never grant permission to merge.

`postgres::github_review_completed::next` discovers completed review tasks only
when their recorded run also completed. PR number, head commit, repository, and
routing come from immutable review admissions, not mutable worker metadata.
It rechecks workspace policy and omits reviews with confirmed publication
receipts. `Runtime::report_github_review` connects discovery to the durable publisher. It
checks the current PR is open and belongs to the expected repository, and that
its head and branch match the admission. A stale head yields no publication.
It rechecks the local candidate and authorization around the remote read and
immediately before the write. The POST names the admitted commit explicitly;
GitHub does not offer an atomic compare-and-set of PR head for review creation.
Review scheduling, stale-review recovery, and fix/merge follow-ups
remain unfinished.

`Runtime::reconcile_github_review` can confirm a known review ID against an
existing reserved, unknown, or sent publication. The stored PR, commit, event,
body, and routing must match. A read-only GitHub fetch verifies the exact receipt
and configured App bot identity; authorization and token expiry are checked
before and after the fetch. Only then is the reservation marked sent. Repeated
confirmation of the same ID is safe; rejected attempts and conflicting receipts
cannot be rewritten. The unique receipt index prevents one remote review from
confirming multiple operations. `Runtime::discover_github_review` can locate the review ID automatically. It
scans at most ten pages of 100 reviews using fixed repository/PR paths and
matches the exact body, commit, event, and configured bot. A unique match is
fetched again by ID and verified before marking the stored attempt sent.
Authorization and token expiry are checked around each read. Duplicate matching
IDs, malformed responses, and an exhausted search bound leave the attempt
unresolved. No match also leaves it unresolved; absence is never permission to
repost.

`Runtime::recover_github_reviews` selects up to 32 reserved/unknown attempts
from the publication ledger and runs discovery using each original stored
payload. It reports each outcome independently and excludes sent/rejected
attempts. The selection transaction checks tenant/workspace authorization and
uses row locks with `SKIP LOCKED`. Migration 111 adds `last_recovery_at` so batches
rotate through unresolved attempts instead of starving newer work. This timestamp
only controls read-only recovery scheduling; it never renews a send permit or
allows a POST retry. Automatic startup scheduling remains to be wired.

## GitHub comment transport

`github::Client::post_issue_comment` posts issue and PR discussion comments
through the configured loopback GitHub gateway using the pinned `2026-03-10`
API version. It uses the documented
[issue comment endpoint](https://docs.github.com/en/rest/issues/comments?apiVersion=2026-03-10#create-an-issue-comment).
The caller must check current authorization and token expiry in the supplied
gate immediately before the POST. Bodies are bounded to 60,000 UTF-8 bytes.
Successful receipts require HTTP 201, a positive comment ID, the expected issue
URL, the exact body, and a canonical GitHub issue or PR comment URL.

There are no retries or redirect following. Transport errors, unexpected status
codes, and malformed success responses return `OutcomeUnknown`; callers must
retain the durable publication attempt and reconcile it before another POST.
Explicit rejection responses return their status without retaining remote error
bodies. The workflow completion publisher and its startup wiring remain to be
implemented, so this transport alone does not retire the Python final-comment
handlers.

`postgres::github_comments` provides the durable publication fence (migration
107). Reservation locks and authorizes the tenant workspace, stores the exact
body and routing, and returns a private send permit only after commit. Repeated
calls return the existing state; changes to the issue, body, workspace, worker,
or model conflict. A second authorization check before commit rolls back newly
reserved work if access was revoked. A lost reservation commit never returns a
send permit.

The permit records a sent comment ID, explicit rejection, or unknown outcome.
Identical result recording is idempotent; conflicting results are rejected.
Reservations never expire into automatic retries. `Runtime::publish_github_comment` now connects this fence to the transport.
It pins the authenticated subject and tenant, checks workspace policy and token
expiry during reservation, and rechecks both immediately before the POST. The
network request runs outside database transactions. It records the confirmed
comment ID, rejection, or unknown delivery outcome before returning. Existing
reservations never cause another POST, and failed result recording returns an
unknown outcome instead of claiming success.

Completion message generation and startup wiring remain before final-comment
handlers can be removed.

`process_github_task` now publishes guidance for non-actionable mentions and an
existing-PR notice when the issue branch already has an open pull request. Both
use a stable `inbox:<payload_digest>` publication key. The inbox event is consumed
only after its matching publication is durably marked sent. If acknowledgement
fails after sending, the next pass finishes it from the stored receipt without
another POST or a new PR-state lookup. Pending or uncertain publications prevent
the event from being turned into duplicate task work. These notices create no
clone/build task; actionable events without an existing PR still use admission.

`Runtime::reconcile_github_comment` can resolve an uncertain publication using a
known comment ID supplied during operator investigation. It requires an existing
reservation with the same body, issue, workspace, worker, and model. It fetches
only that comment, checks the configured App's bot identity and exact body and
issue URL, and rechecks authorization before recording the result. It never
posts a comment. Missing, edited, foreign-author, or mismatched comments leave the
reservation unresolved. Confirmed results can be rechecked idempotently;
rejected publications cannot be reclassified this way. Migration 108 prevents
one remote comment from confirming multiple operations. Automated discovery of
unknown comment IDs is not yet implemented.

Failure discovery also includes `github_fix_admissions`. The fix task and its
recorded run must belong to the admitted tenant/workspace and have the same
failed or cancelled status. The PR number and routing come from the immutable
fix admission; worker-edited task metadata cannot redirect the report. Fix
failures use the same durable terminal-comment publication path, so confirmed
reports leave pending discovery.

`Runtime::report_github_failure` reports one failed or cancelled native GitHub
clone/build task per call. Eligibility comes from the intake and post-clone
journals; the task and recorded run must agree on their terminal status and
belong to the configured tenant/workspace. Repository and issue routing come
from the intake record, not editable task metadata. Error text is preferred over
result text and is bounded at a UTF-8 boundary to keep the comment within its
size limit. The `terminal:<task_id>` publication key prevents repeat sends.
Confirmed reports disappear from pending discovery; uncertain sends remain
fenced for reconciliation. The background startup loop is still pending.

`github::Client::verify_completion` checks remote proof for a completed build.
The caller supplies the issue/PR number, branch, base branch, and original commit
from the admitted plan. PR fixes must retain their branch and base and move off
the original commit. Issue work must use its deterministic issue branch and
have a matching open PR. In both cases the branch ref must resolve to a commit
matching the PR head. Missing PRs, unchanged commits, foreign/retargeted PRs,
inconsistent snapshots, and revoked authorization produce no proof. The result
contains the verified PR number, canonical URL, and commit. The runtime uses this proof for durable successful-task reporting; review
admission now runs before the success comment.

`Runtime::report_github_success` discovers completed native build continuations and fix tasks
whose recorded run also completed. It reconstructs verification inputs from the
immutable inbox admission plan, including branch/base names and the original
commit; mutable worker metadata cannot change those inputs. It checks that the
candidate and authorization remain current during remote reads, then publishes
the verified PR/commit through the durable terminal-comment path. Missing or
inconsistent proof returns an unverified outcome and sends no success comment.
Confirmed publications leave pending discovery. Missing-PR and unchanged-head outcomes now atomically fail the task and its
recorded run with the same explanatory error. Other unverified outcomes leave
status unchanged. Review and merge continuation are described below; background
startup wiring remains unfinished.

Fix completion reconstructs the branch, base branch, and original commit from
the immutable fix admission, not worker-edited metadata. New fix plans persist
the base branch for this check. The completion proof must show a changed PR head
and matching branch reference; unchanged heads atomically fail the task/run.
A verified fix admits another review before its success comment, preserving the
original issue number separately from the PR number. The same durable admission
and terminal-publication records prevent duplicate reviews and comments.

Completion rejection rechecks the exact admitted candidate, including its run
and result, while holding task/run locks. Revoked access or a failed commit rolls
back both status changes. It refuses to rewrite a task with any existing terminal
publication attempt, including an uncertain one. Successful publication checks
for `completed` while holding that same task lock before reserving the comment;
a rejection that commits first therefore prevents a stale success publication.
Transport failures and inconsistent remote snapshots do not fail the task.
Corrected failures become eligible for the existing failure reporter.

`github::review_plan::build` constructs the reviewer prompt and metadata from a
verified completion proof and trusted routing. Completion proof now retains the
PR's base commit as well as its head commit. The review envelope binds repository,
issue, PR, branch, installation, parent task, and both commits. Its session intent
hash matches the existing Python canonical JSON format, including Unicode
escaping. The reviewer's delegated capability permits `github:review_pr` only;
merge remains a separate, narrower stage. The plan requires complete, allowed
local provenance and preserves the Issue DoD checklist and terminal-verdict
contract.

`postgres::github_review_admission::admit` commits a pending review task, its
queued run, and a unique parent-task receipt together. It rechecks the immutable
completion candidate and workspace authorization under database locks, and
checks cleanup and budget gates before creating work. Authorization revocation
or a failed commit rolls back the entire handoff. Replaying the same proof
returns the recorded task/run; changed proof conflicts. The successful-build
runtime admits the review before publishing its terminal comment. A build
already handed to review cannot subsequently be rewritten as a failed proof.
Review publication and merge continuation use the durable paths described below.
Background startup wiring remains unfinished.

`github::fix_plan::build` prepares a fix continuation for a review with a
`CHANGES_REQUESTED` or `BLOCKED` verdict. It requires matching repository,
workspace, issue, PR, branch, installation, and head from the trusted review
admission. The generated `github:fix_pr` capability does not permit merge, and
provenance is checked against the prior session's origin hash and input taints.
Missing or changed session evidence is denied. The prompt tells the builder to
edit, validate, commit, and push the existing branch, with a maximum of five
attempts per head. `postgres::github_fix_admission::admit` serializes attempt accounting under the
tenant lock and commits the pending fix task, queued run, and unique review
receipt together (migration 112). It requires the native review admission,
completed task/run, and a confirmed review publication matching the result and
commit. A repeated admission returns the recorded task/run; competing reviews
cannot exceed five admissions for a repository/PR/head. Authorization revocation
or a failed commit rolls back the whole admission. `Runtime::admit_github_fix` now reads a specific completed review, fetches a fresh
same-repository open PR snapshot including head/base commits, and rechecks the
local candidate and authorization around that read. A changed branch/head or
invalid snapshot creates no task. Valid proof reaches atomic admission with
fresh token and workspace checks. Replay returns the same task/run. `Runtime::process_github_fixes` now discovers a bounded batch of up to 32
completed reviews with confirmed publications and no prior fix admission. It
matches the published body to the current verdict and delegates each candidate
to the live-proof admission path. Migration 113 rotates candidate checks so stale
or invalid remote PRs do not permanently hold up newer candidates. Each result
is reported independently. Startup wiring and fix completion handling remain
unfinished.

## GitHub merge evidence

`github::merge_gates` evaluates review feedback and CI snapshots without making
network calls or granting merge permission. Feedback must describe an open,
non-draft PR with a complete thread scan and no unresolved current threads or
changes-requested decision. Missing or malformed fields block the gate.

CI inputs must be complete, latest-per-context/check snapshots for the admitted
commit. Statuses must succeed; check runs must match that commit and complete
with success, neutral, or skipped conclusions. An empty but complete CI snapshot
retains the existing policy. Repository merge methods must be explicitly enabled;
the configured method is honored, otherwise preference is squash, rebase, merge.
Unlike the Python default, missing method settings do not imply permission.
`Client::merge_evidence` fetches the feedback GraphQL snapshot, combined commit
statuses, explicitly latest check runs, and repository settings through the
fixed gateway. It checks the returned repository, PR number, and head, rejects
GraphQL errors, and checks authorization around each read. CI totals must match
the returned arrays; partial scans produce blockers. The fetcher follows the
[commit-status API](https://docs.github.com/en/rest/commits/statuses) and
[check-runs API](https://docs.github.com/en/rest/checks/runs?apiVersion=2026-03-10).
`Client::merge_pull_request` implements the version-pinned synchronous
[merge endpoint](https://docs.github.com/en/rest/pulls/pulls#merge-a-pull-request).
It sends an explicit expected head and merge method, checks authorization just
before the single PUT, and accepts only a successful response with `merged: true`
and a valid commit SHA. Rejections are distinguished from uncertain outcomes;
there is no retry, redirect following, or fallback merge method. Callers must
reserve a durable intent before using this transport.
`postgres::github_merges` stores that intent with the exact head, method, commit
message, and workspace/worker/model binding. Migration 114 permits only one
intent per repository PR and one send capability after commit. Concurrent
callers, changed operation keys, and old reservations cannot create a second
attempt. Confirmed merge commits and explicit rejections are recorded separately
from unknown outcomes; conflicting results cannot overwrite existing evidence.
The reservation and completion operations perform no remote HTTP calls while
holding database locks. `Runtime::execute_github_merge_checked` connects this
fence to the transport, pins the authenticated tenant/subject, and rechecks
workspace authorization and token validity immediately before the PUT. Its
mandatory workflow callback runs before reservation and before submission; the
caller must use it to verify review approval, provenance, and current remote
evidence. This is an internal primitive, not a public HTTP endpoint. A denied
pre-send gate keeps the reservation; an uncertain final database commit cannot
cause a resend. Background startup wiring remains
before the Python merge path can be removed.
`github::merge_plan` builds the merge-only provenance envelope from trusted
review admission metadata and fresh PR proof. It requires a matching repository,
issue, PR, branch, head, installation, and workspace, plus an explicit approval
verdict line. The origin hash and all prior input taints must survive verification.
The merge-steward plan carries the review task and exact head and cannot authorize
review or fix actions. Constructing it does not verify the stored task/run or
remote approval: those checks, current CI/review evidence, and workspace policy
remain mandatory at workflow admission and execution.
`postgres::github_merge_review::prepare` verifies those local records under
shared locks: both the admitted task and its recorded run must be completed,
the immutable admission must match the workspace/worker/model binding, and a
confirmed `APPROVE` publication must match the exact rendered review, PR, and
commit. It builds the merge plan using admission metadata, not mutable task
metadata, and rechecks workspace authorization before returning. Unknown or
changed publication receipts and stale PR proof are refused. The returned plan
is a snapshot; execution must revalidate it and fetch current GitHub feedback
and CI evidence before submitting the merge.
`Runtime::merge_github_review` connects those checks to the durable executor.
It fetches fresh PR proof, validates the recorded approval, and selects an
explicitly enabled repository merge method from live evidence. Before reserving
and before submitting, it refetches the PR, reviews, checks, and settings while
rechecking the local approval, authenticated subject, workspace, and token.
Changed proof, changed approval, blocked CI, or a disabled method prevents the
write. This is an internal entrypoint; background startup wiring and the
remaining Python automation paths are still pending.
`Runtime::process_github_merges` evaluates up to 32 approved reviews per batch.
Discovery requires completed task/run records and matching confirmed approval
publications, and excludes every PR that already has a merge intent regardless
of its state. Migration 115 records the last merge check to rotate blocked
candidates; this cursor cannot authorize a retry. Each result is returned
separately, so one stale or blocked PR does not stop the rest of the batch.
`Runtime::reconcile_github_merge` recovers a specific existing merge intent using
only a version-pinned PR GET. It verifies the repository, PR URLs, reviewed head,
closed/merged state, merge commit, and expected GitHub App bot identity, checking
the persisted intent and authorization around the read. The
[PR API](https://docs.github.com/en/rest/pulls/pulls#get-a-pull-request) exposes
the final merge commit; this does not prove which HTTP attempt or merge method
produced it. A verified result can complete a reserved or unknown intent. An
unmerged PR leaves it unchanged, and different evidence cannot overwrite an
already recorded merge commit. No recovery result authorizes another PUT.
`Runtime::recover_github_merges` reads up to 32 unresolved intents using their
persisted payload and worker/model binding. It skips merged and rejected rows,
locks candidates with `SKIP LOCKED`, and uses migration 116's `last_recovery_at`
cursor to rotate read attempts fairly. Each candidate returns its own recovery
result. The cursor changes neither the intent state nor its permission to send;
the batch never calls the merge transport. Background startup still needs to
invoke this service entrypoint.
`Runtime::tick_github_workflow` composes a bounded cycle for one trusted
repository binding: recover reviews and merges, process one inbox event,
publish one failed task and one completed task, publish one review, then process
fixes and optionally approved merges. Automatic merging requires an explicit
`auto_merge` option. Stage-level errors stop the cycle with a named phase;
per-item recovery/fix/merge results remain available in the report. This entrypoint
does not mint credentials or launch a thread. The service host still needs an
approved GitHub App signing backend and startup wiring.
`github::session::Session` supplies the token refresh lifecycle for a fixed
app, public key, gateway, installation, and repository. It accepts a signing
callback, verifies its signature locally, exchanges the App JWT for a token
restricted to that repository, and caches the result only while valid beyond
the 30-second expiry margin. Cached access is reauthorized, expired tokens are
discarded before refresh, and refresh failure never returns stale credentials.
Configuration rotation must create a new session; `invalidate` discards its
cached token explicitly. Selecting the signing backend and connecting sessions
to service startup remain unfinished. `Runtime::tick_github_session` connects a
session to the workflow cycle, requiring its immutable repository/installation
to match the workflow binding. It verifies the service identity and workspace
before signing or refreshing, repeats those checks during token acquisition,
and then invokes the independently authorized workflow stages. Binding errors,
authorization failures, and refresh failures have separate phase labels. It
still receives a signing callback; it does not select or implement a private-key
backend.
GitHub branch protection remains authoritative.

`github::check_run` implements version-pinned
[check-run creation and updates](https://docs.github.com/en/rest/checks/runs).
Typed states cover queued, in-progress, and completed outcomes. Creation binds
the head and external task ID; updates first GET the check and verify its
repository, head, name, external ID, and App slug. Authorization runs immediately
before each write. Success requires a matching receipt including output and
state; malformed responses and lost connections remain uncertain, with no retry
or automatic status writes. An explicit integration-permission denial is
classified separately so the workflow can apply its fallback policy.
`postgres::github_checks` now reserves exact check payloads in PostgreSQL.
Creation is unique per external task ID; updates require a confirmed creation
receipt with the same repository, workspace, worker/model, app, commit, and
check name. A partial unique index prevents overlapping reserved or uncertain
writes for the same task. Only the committed reservation capability can record
a result, and update receipts must retain the known check ID.
`Runtime::publish_github_check_checked` connects this ledger to the transport.
It pins tenant and subject, requires a live workflow-state callback, and checks
token validity and workspace policy before sending. Update preflight verifies
the remote check before PATCHing. Known rejections, uncertain responses, and
failed result commits remain distinct.
`Runtime::report_github_task_check` uses the same trusted admission/task/run
snapshot as commit statuses. It creates a check for the first observed phase,
then updates only the confirmed native check ID. Each phase has a deterministic
operation key. Replays verify identity and non-timestamp payload fields and
return the recorded outcome without another write, so a regenerated fallback
timestamp does not cause duplicate publication. Snapshot equality is rechecked
throughout a new publication attempt.
`Runtime::process_github_checks` scans bounded batches with a persistent cursor,
excluding recorded phases, unresolved writes, and unsuccessful creations. It
reuses task-level publication checks and reports each task's outcome. Check and
status scans use distinct operation prefixes in the shared cursor table.
`github::check_redaction` supplies bounded text and recursive metadata filters
for that renderer. It removes URL user information and sensitive query values,
common GitHub tokens, credential assignments, private-key blocks, and sensitive
nested fields. Quoted credential values and unterminated private-key blocks are
also removed. Recursion, item counts, and aggregate text size are bounded;
Markdown output escapes HTML and truncates on UTF-8 boundaries with a visible
marker. This filter supplements schema allowlists; it is not a guarantee that
arbitrary output contains no secrets.
`github::check_output` builds the existing `codetether.checks.v1` structure and
the title, summary, and JSON evidence block consumed by the Checks API. Task
fields and separately supplied workflow metadata are allowlisted; raw tool
arguments/results and unrelated metadata are omitted. Steps, tools, evidence,
and provenance pass through the redaction filters. Collections and rendered
sections retain their display limits, with byte-bounded UTF-8 output accepted
by the transport. Malformed object-valued display fields are omitted rather
than stringified into public output. The caller must supply trusted routing
metadata and persist/authorize the publication separately.
`github::check_plan` maps task lifecycle states and trusted admission metadata
into publication values, including validated commit precedence, canonical
repository/PR/issue links, and UTC timestamps. It connects the output renderer
to the transport without reading task-embedded routing metadata. The transport
accepts these lifecycle fields and rejects malformed timestamps or links outside
the configured repository. Durable scheduling and publication hooks remain pending.
`github::commit_status` supplies the separate
[commit-status transport](https://docs.github.com/en/rest/commits/statuses#create-a-commit-status).
It maps lifecycle outcomes to pending/success/failure/error, bounds and redacts
single-line descriptions, and validates repository links. A successful receipt
must match the exact commit URL and submitted fields. Rejections remain distinct
from uncertain responses; the transport does not retry or automatically fall
back from Checks. Publisher mode selection and workflow integration remain pending.
`postgres::github_statuses` reserves the exact status payload and commit in
PostgreSQL before a caller may send it. The workspace policy gate runs before
and after reservation, and a private attempt capability records confirmed,
rejected, or unknown outcomes. Concurrent duplicate operations yield only one
sending capability; changed payloads and conflicting receipts fail. Reserved
and uncertain operations do not expire into automatic retries. The ledger is
covered by a PostgreSQL integration test.
`Runtime::publish_github_status_checked` connects this ledger and transport,
pinning the tenant and subject, rechecking token validity and workspace policy,
and requiring a workflow-state callback before reservation and immediately
before sending. It records confirmed/rejected/unknown results using the private
reservation capability. A failed result commit leaves an unresolved reservation,
so a repeated call cannot issue another POST. The runtime integration test
covers those paths.
`Runtime::report_github_task_status` derives a lifecycle update for a requested
task from its immutable clone/build/review/fix admission and recorded run. It
validates repository, installation, workspace, worker, and model bindings;
mutable task metadata cannot redirect publication. Task and run states must
agree before a queued, running, or terminal update is built. The runtime
rechecks the derived operation and payload before reservation and before the
POST.
`Runtime::process_github_statuses` scans at most 32 eligible lifecycle updates
per call across those admissions, using a persisted scan cursor to rotate
candidates fairly. Existing publication attempts are excluded regardless of
outcome; scans do not grant sending permission. Each selected task goes through
the task-level checks and returns its own publication result, so one failed
task does not discard the other results.
The workflow options select `Checks`, `Statuses`, or `Off`. The parser retains
`GITHUB_APP_STATUS_PUBLISHER` aliases and the Checks default without implicitly
reading process environment. `tick_github_workflow` invokes the selected bounded
publisher after its task stages and includes publication errors in its report.
Checks mode also runs a bounded commit-status fallback batch for tasks whose
check creation received GitHub's explicit integration-permission denial. That
reason is durably recorded; generic 403 responses, uncertain writes, malformed
receipts, and denied updates do not enable fallback. The fallback uses the
recorded repository/commit binding and the normal status ledger, so restarts
and later lifecycle phases do not retry a confirmed status write. The service
host still needs to configure workflow cycles.
`postgres::github_worker::Worker` provides an owned periodic runner around
`tick_github_session`, retaining the scoped installation-token session across
cycles. The host supplies a fresh service-credential callback and an explicit
signing callback. The first verified credential pins the worker's user ID and
configured tenant. Later credentials must verify as that same principal;
rotated token bytes are allowed, while revocation, a missing identity, or a
different subject or tenant halts the worker before signing or workflow I/O.
Every cycle still performs the workflow's live workspace and policy checks.
Configuration is validated before spawning; a cycle-level
failure halts the worker with its phase and error, while the latest completed
report remains available. Shutdown wakes interval waits and joins an in-flight
cycle. The API can own these workers through `CODETETHER_GITHUB_WORKER_FILE`,
using Vault Transit signing and the explicit configuration described below.
The Python progress service has been removed. Legacy runs without native
admissions still require explicit migration before receiving progress comments.

`github::progress_comment` formats the separate periodic issue-comment view
from stored run progress: a 20-cell bar, UTC elapsed time, resume count, and the
last five checkpoint steps. Display text is redacted and bounded; unrelated
checkpoint fields are omitted. Malformed scalar fields fail explicitly, and
out-of-range percentages are clamped. This renderer does not establish task
ownership or route a comment.
`Runtime::report_github_task_progress` binds that output to the immutable
admission and recorded running task/run. It uses one comment-ledger operation
per task run and configured UTC window (60–3600 seconds), rechecks the snapshot
before reserving and posting, and suppresses repeat writes even when checkpoint
text changes within the window. Bounded discovery selects running tasks from
immutable clone, build, review and fix admissions, checks workspace access,
and excludes every already-recorded operation, including uncertain sends.
The workflow cycle reports progress-comment results separately from Checks
and commit statuses. Set `Options::progress_interval_seconds` to `Some(60..=3600)`
to enable it or `None` to disable it; each cycle handles at most `batch_size`
tasks. These are UTC windows, not a minimum elapsed delay between comments.
The service host still needs the signing integration described above before
this replaces the Python background service at startup.

`github::incident` now parses Rudder incident requests and plans GitHub issue
creation, comments, or drafts. It preserves the default policy (draft new
incidents; update an existing issue), the standard labels, scope fields, and
fingerprint marker. Rendering bounds and redacts display text. Search snapshots
must be complete; an existing issue must be open, in the requested repository,
and contain the exact fingerprint marker. Ambiguous matches fail explicitly.
`Client::plan_incident` now queries GitHub through the fixed gateway, encodes
the repository/fingerprint search, and rechecks authorization before returning
a plan. It accepts only a complete result of at most 100 issues; incomplete,
paginated, malformed, redirected, and failed responses cannot produce a plan.
The authenticated Rudder HTTP route uses durable native issue publication.
Its callback verifies the requested installation and repository against the
trusted service binding.

Search behavior follows [GitHub's search documentation](https://docs.github.com/en/rest/search/search#search-issues-and-pull-requests),
including explicit rejection of responses marked `incomplete_results`.

`Client::create_issue` provides a single-attempt issue-creation transport for
the incident broker. It validates bounded input, runs the caller's live
authorization gate immediately before sending, and verifies the returned issue
ID, number, repository URLs, title and body. Lost responses, malformed success
receipts, redirects and server failures remain uncertain outcomes; the client
does not retry. Callers must persist the intent before invoking it. GitHub can
silently omit labels when access is insufficient, so a receipt confirms issue
creation rather than label application. See [GitHub issue creation](https://docs.github.com/en/rest/issues/issues#create-an-issue).
`postgres::github_issues` now records a durable issue-creation reservation before
network I/O. Migration 121 binds each operation to its tenant, installation,
repository, workspace, worker, model and exact issue payload. A private ticket
records the confirmed issue ID/number, rejection, or uncertain outcome.
Concurrent reservations produce at most one send ticket; old reservations and
uncertain outcomes never expire into automatic retries. Repeated receipts must
match both identifiers, and two operations cannot claim the same issue receipt.
`Runtime::publish_github_issue_checked` connects the reservation to the transport.
It pins the service identity and tenant, checks token expiry and workspace
permission, and invokes a current-state gate before reservation and sending.
Confirmed and uncertain outcomes are recorded using the private ticket. If
recording fails after a POST, the reservation remains and no repeat POST is
allowed. The authenticated incident HTTP route remains to be connected.

`postgres::github_incident_reports::admit` now persists an incident before
planning or publication. Migration 122 scopes a request key to its tenant,
installation and repository, binds the workspace/worker/model, and stores the
exact request, server-generated report ID and database reporting timestamp.
A matching retry returns the original ID and time; changed content or binding
conflicts. Authorization runs before and after admission in one transaction.
Admission alone does not perform network I/O.

`postgres::github_incident_plan::resolve` pins the first valid plan from an
authenticated search snapshot. Migration 123 stores the exact rendered body,
title, labels, selected action and target. Concurrent candidates return the
same committed plan; later search changes cannot turn an existing draft into
a write or change an issue target. Read-only resolution returns `None` until
a plan is selected. Permission is rechecked before commit, and malformed stored
plans fail explicitly. `Runtime::reconcile_github_incident` now connects admission, search, plan
selection and publication under a pinned service identity. Drafts return without
writing; creates and comments use `incident:<report_id>` with their durable
publication ledgers. Replays skip search and preserve both the plan and operation
key. The selected plan is rechecked before reservation and immediately before
sending. Confirmed replay receipts are read under live workspace authorization
and checked against the exact plan, worker/model and repository binding before
being returned. These receipts describe the historical write; they do not claim
that the remote issue is unchanged. The authenticated HTTP route and service-host token integration remain
to be connected.


The internal `github_incident_http::handle` adapter accepts
`POST /v1/integrations/rudder/log-incidents` with JSON and exactly one
`Idempotency-Key` header (1–255 characters). It passes the incoming credential
to the runtime, which checks tenant and workspace authorization. Confirmed
responses retain `drafted`, `created_issue` and `updated_existing_issue` actions;
confirmed retries restore the original issue number and URL from the durable
receipt and return the same success action, without another search or write.
Uncertain, reserved or rejected publications return HTTP 202 with
`already_recorded` and their stored publication state. All responses disable caching. Successful results also carry the installation
session's public `token_expires_at` timestamp, matching the Python response
field; no bearer value is included. Rendered text is bounded after escaping,
titles normalize control characters, and the label limit includes CodeTether's
two standard incident labels.
`github_incident_http::handle_session` accepts a host-owned installation-token
session and signing callback. It shares the workflow's repository binding,
live identity and workspace checks before token refresh. Invalid request
content and mismatched bindings cannot reach the signer. Failed refresh does
not admit an incident or fall back to stale credentials. Session and HTTP
errors retain their existing status mappings.
The production listener now routes this endpoint. Configure
`CODETETHER_GITHUB_WEBHOOK_FILE` with the repository's tenant, workspace, worker
and model enrollment, and `CODETETHER_GITHUB_CREDENTIAL_FILE` with matching
repository/installation/tenant/workspace credentials. The latter selects the
existing local GitHub gateway and Vault Transit signer; caller JSON cannot
select a signing key. Both files are read for each request. The incoming
credential, not the webhook service token, supplies incident authority.

Missing configuration returns 503; a repository outside the caller's tenant
returns 403. Ambiguous enrollment fails closed. The route requires JSON and an
`Idempotency-Key`; callers migrating from the retired Python endpoint must add
that header and use an authenticated native identity. Shared worker tokens and
the Python anonymous-worker development switch do not authenticate this route.
No private-key implementation or third-party crypto dependency is introduced.
The Python Rudder route and its last-use worker-auth helper have been removed.

## Agent provenance verifier

`provenance::verify` implements the local Agent Provenance Framework checks
needed by GitHub review admission. Trusted session origin and taints are supplied
separately from the presented envelope. It checks origin continuity, taint
retention and blocked actions, delegated operation subsets, budget limits, spawn
depth/fanout, and required provenance dimensions. Budgets use exact nonnegative
decimal comparisons, including exponent notation, without floating-point rounding.
Default sensitive actions and taint policies match the Python verifier and may
be supplied explicitly through `Policy`.

The Rust verifier also rejects root escalation, malformed capability structures,
changed taint sensitivity, and changed inherited operation constraints. It does
not interpret a changed constraint as narrower; inherited constraints must remain
identical. Runtime/output checks establish claim presence only, not cryptographic
attestation. Absent provenance retains the legacy partial/allowed result; callers
requiring full provenance must check both `allowed()` and `complete()`.
The OPA client now derives `native_provenance_allowed` from the authenticated
policy input on every evaluation, replacing any caller-supplied verdict. The
canonical and chart-bundled Rego policies require that verdict alongside their
existing provenance checks. Public authorization routes retain their existing
exception. The GitHub review handoff uses the verifier; remaining Python
provenance callers still need migration before that implementation can be removed.

## Worker release contract

The Rust API accepts `POST /v1/worker/tasks/release` with `task_id`,
`run_id`, `status`, and optional `result`, `error`, and `session_id`.
Workers must echo the run ID returned by claim. The verified workload identity
and current durable lease authorize release; body or header worker IDs are only
assertions and cannot override that identity. The task-specific release route
uses the same implementation, including retry and loop feedback.

The agent retains the claim's run ID in its task timeline and includes it in
release requests and extended heartbeats. `POST /v1/worker/tasks/heartbeat-extended`
accepts `task_id`, `run_id`, `checkpoint_seq`, an object `checkpoint`, and
`lease_extension_seconds` (1–3600). Renewal checks the current worker lease and
requires each checkpoint sequence to increase. Agent progress snapshots share
a per-run counter; the count of task checkpoints is informational only.
Heartbeats also persist optional `progress_pct` (0–100),
`status_message` (4 KiB), object `runner_metadata` (64 KiB encoded), and
`log_tail` (64 KiB). Progress fields merge into the run's `task_progress`;
the log tail uses its existing `last_error` column. Identity and heartbeat
timestamps come from the server. Omitted or null fields preserve stored values.
Telemetry, checkpoints, and lease renewal commit atomically; stale checkpoints
or lost ownership reject all three.
Missing/stale run IDs, stale checkpoint sequences, and mismatched worker/task
assertions fail without renewing a lease. This implements claim, renewal, and
release transport; other worker lifecycle and application cutover work remains.

The historical `POST /v1/worker/tasks/heartbeat` and
`POST /v1/worker/tasks/heartbeat/extended` URLs use this same Rust handler.
All three URLs require the current `run_id`; none infers ownership from a
supplied worker ID. Successful receipts include `success`, `within_timeout`,
`elapsed_seconds`, `resume_attempt`, `message`, and the server `timestamp`,
alongside the lease and checkpoint fields. Null checkpoint and sequence values
mean no checkpoint update; an actual checkpoint requires both fields.
The Python heartbeat routes and helper have been removed.

## Release cutover and remaining hooks

`POST /v1/worker/tasks/release` and task-specific release requests are served by
Rust. The Python route, request model, transient-requeue writer, session metadata
writer, and `worker_task_run_claims.py` are removed. The current run ID and
verified worker lease are required; there is no separate best-effort write that
can report success without completing the owned run. Transcript continuity,
bounded retry, loop feedback, and completion email persistence use the Rust path.

Successful `clone_repo` completion now admits its stored `post_clone_task` in
Rust. Parent completion, child task, queued run, and the parent's
`post_clone_followup_task_id` commit together. The receipt includes the child ID;
migration 102 records the tenant, parent, child, run, and workspace in
`post_clone_admissions` in that same transaction. The journal has one admission
per tenant/parent and unique child/run IDs. Metadata pointers remain convenience
fields: clearing them and retrying the parent cannot admit another child. No
journal entries are inferred from editable legacy metadata. An uncertain commit must be
reconciled by reading the parent rather than submitting a new clone.

The child inherits the verified tenant and the parent's currently worker-owned
workspace. Draft ownership fields cannot redirect it. Admission checks workspace
cleanup and tenant spending permission. Title, prompt, agent, priority, model,
metadata, target agent, and required capabilities are validated before insertion.
Normal durable worker discovery delivers the queued child; no external call is
made under the transaction. Invalid drafts or unavailable authorization leave
the parent completion uncommitted. Failed/cancelled clones do not queue children.

Native GitHub App clones now admit their build continuation through this same
transaction after verifying it against the immutable inbox admission snapshot.
Modified plans are rejected, including attempts to change the source marker.
Legacy GitHub clones without native intake receipts remain excluded. GitHub
terminal result publishing remains an integration gap. The
unused Python `post_clone_followup.py` helper is removed.

Post-clone Job routing uses the `task_jobs` entries from the configured Forgejo
publication file. Startup installs those scopes before accepting HTTP traffic.
Only an exact tenant, repository, and workspace match enables Job execution;
request bodies cannot add scopes. Matching children use the shared Job router:
its deterministic Job name replaces persistent-worker targeting, required Job
capabilities are persisted on both task and run, and the run timeout is two
hours. Review chunks using the plan agent retain read-only Job routing. A valid
Forgejo work key is required for Job routing. Nonmatching children retain their
persistent routing and seven-day timeout. The normal Job scheduler discovers
these committed children; they cannot be claimed by a persistent worker lacking
the Job target and capabilities.

Configured Forgejo publication bindings now follow post-clone journals as well
as review/fix admissions. They verify both tasks' tenant, repository, remote-task
binding, workspace authorization, the completed clone state, and the journaled
child run. Multiple competing journal links are rejected. The child is linked
with an idempotent PATCH carrying its execution ID and state, preserving remote
commit, branch, and session fields. Migration 103 stores the acknowledged gateway
on the journal. Replays revalidate the linkage and do not repeat an acknowledged
PATCH; changing the gateway conflicts. A child without a session is linked but
waits for session creation before transcript publication. These checks apply
also to bindings without review automation enabled. The remaining GitHub
workflows and other unmigrated services still prevent full application cutover.

## Completion email handoff

On a terminal `completed` or `failed` result, Rust completion copies a valid
`metadata.notify_email` into the run if the run has no recipient. An existing
run recipient takes precedence. The recipient and completion commit together;
no provider call occurs in the completion transaction. The configured Rust
notification worker handles delivery with its durable claim and retry state.
Malformed metadata addresses do not prevent task completion. Cancelled tasks
and transient failures that are requeued do not acquire a metadata recipient.
The Python release handler's direct email sender and the unused
`email_notifications.py` module have been removed. The Python reaper's stale
call to a nonexistent failure-email helper is also removed; native stuck-task
recovery already persists recipients for the same durable delivery worker.

## Durable worker discovery

`GET /v1/worker/tasks/pending` also discovers eligible queued runs and expired
running leases after a notification gap or server restart. Run-level agent,
capability, and model routing takes precedence over task metadata. Discovery
excludes foreign or ambiguous active runs, live leases, expired execution
deadlines, and broker-dispatched work. It remains a read: workers must claim
the task before executing it. The same discovery query supplies the persistent-worker SSE stream.

Persistent workers on `GET /v1/worker/tasks/stream` receive advisory
`task_available` events from durable discovery immediately on connection and
every 15 seconds. Each cycle is bounded by the pending-task page limits.
Only task IDs are retained between deliveries; each payload is re-read and
re-scoped before emission. The stream's registration checks and credential
deadline still apply. Discovery does not acquire a lease or change task status:
workers claim the task through the normal claim API. These repeatable advisory
events carry no replay cursor; the database and claim receipt remain authoritative.
The Python SSE claim loop, startup hooks, and unused internal claim helper are
removed.

The ordinary `/v1/worker/tasks/claim` endpoint is also Rust-owned. The Python
claim route, request model, and separate best-effort task/run claim writers
have been removed. The Python release route and task/run mirroring helper are
also removed; worker releases now use the same Rust execution repository.

## Extended run claims

`POST /v1/worker/tasks/claim-extended` and
`POST /v1/worker/tasks/claim/extended` select an eligible queued or expired
run before claiming it through the Rust execution repository. The body may
include `worker_id`, `agent_name`, `capabilities`, and `models_supported`.
Worker and agent headers and the legacy `worker_id` query parameter are
assertions, never identity grants. Capabilities can narrow registered
capabilities but cannot add them. Model-specific runs require an exact match
in `models_supported`. Knative-only workers cannot use this persistent queue.

Selection preserves priority order and is bounded to 128 candidates per
request. Every candidate is checked again under claim locks, including its
run ID, model, tenant, worker eligibility, live lease, and deadline. A stale
selection cannot acquire a different run or return an already acquired run
as a new claim. An uncertain commit stops the request without retrying.
An exhausted full candidate page returns 503 for reconciliation rather than
claiming that the queue is empty. Empty results contain null task/run IDs and
`success: false`; successful results contain the durable run receipt.

The Python worker-progress route module is removed. The Python persistent-claim loop and its claim helper have also been removed.

## Resume existing executions

`POST /v1/worker/tasks/resume` accepts `task_id`, an optional matching
`worker_id` assertion, and `lease_seconds` (1–3600, default 3600).
It uses the verified workload identity and the same tenant, workspace,
capability, target-worker, and deadline checks as claiming. An existing queued
or running run is required. Another worker's live lease cannot be stolen.
An expired lease can be acquired without resetting the original deadline or
checkpoint; the resume count increases once per acquisition. Repeating the
request while holding the live lease returns the same run and count.
Completed, cancelled, timed-out, and runless tasks cannot be resumed.
The Python resume endpoint has been removed.

## Task progress

`GET /v1/worker/tasks/{id}/progress` and
`GET /v1/agent/tasks/{id}/progress` return the latest tenant-owned run's status,
progress, checkpoint, heartbeat, worker, and runner metadata. Reads require
authenticated `tasks:read` permission on the task, checked again before return.
The dedicated run checkpoint takes precedence over legacy progress-embedded
checkpoints. Responses are not cacheable and are capped at 1 MiB. Missing tasks
or runs return 404; database failures return 503. The Python progress-read route
has been removed.

`GET /v1/worker/tasks/silent` lists tenant-owned running executions whose
non-null heartbeat is older than `silence_seconds` (default 300; 1–604800).
It requires `tasks:read` for the collection and each task. Pages use ascending
run-ID order, `limit` (1–100, default 100), and an exclusive `after` cursor.
Responses retain `silent_runs`, `count`, and `silence_threshold_seconds`, and
add `has_more` and `next_cursor`. Pass the returned cursor as `after` to continue.
This is a live monitoring view; heartbeat updates can change later pages.
Responses are capped at 1 MiB and are not cached. The Python silent-run route
has been removed.

## Durable task output

The native PostgreSQL integration test
`native_output_survives_backend_crash_during_commit` exercises the real append
path with a deferred commit blocked on an advisory lock. It kills that backend
inside an isolated Docker database, verifies PostgreSQL crash-recovery logs,
and checks that committed output survives, the open append rolls back, and
cursor allocation resumes without a gap. This covers process-crash recovery;
it does not simulate storage loss or a host power failure. Run it with:

```sh
cargo test --manifest-path rust-api/Cargo.toml --locked --offline --test postgres_wire native_output_survives_backend_crash_during_commit -- --ignored
```

`POST /v1/agent/tasks/{id}/output` commits output to the existing
`task_output_chunks` table. It requires a verified active worker, the currently
owned task and live run, and a body containing `run_id`, `output`, and optional
object `event`. Worker-ID headers and body fields are assertions only. Timestamps
come from the server. Output text and encoded event are each limited to 64 KiB;
the request body is limited to 256 KiB. A successful receipt contains the durable
cursor. An uncertain commit returns an error; reconcile replay before retrying.

`GET /v1/agent/tasks/{id}/output?since=0` returns committed chunks after the
exclusive cursor, with `outputs`, `next_cursor`, `total`, `has_more`, and task
`status`. Reads require tenant ownership and OPA `tasks:read` permission.
Pages contain at most 100 chunks and 2 MiB of encoded chunk data. An oversized
legacy chunk fails without skipping it. Completed tasks remain readable.

`GET /v1/agent/tasks/{id}/output/stream?since=0` streams durable chunks as
`output` events with cursor IDs. On reconnect, `Last-Event-ID` takes precedence
over `since`. Credentials, tenant ownership, and OPA permission are rechecked
before every frame and keep-alive. Access loss closes the connection without a
`done` event. Terminal tasks emit `done` only after replaying remaining output.
Streams poll idle tasks once per second and close after 15 minutes; reconnect
with the last cursor. Each frame is limited to 2 MiB. Authentication uses request
headers; URL tokens are not accepted. The workers dashboard uses the shared
authenticated fetch-stream helper, refreshes bearer headers on reconnect, and
requires a verified terminal event before displaying completion.

The agent captures the claim's run ID when it creates text and structured-event
callbacks. Its sender includes that ID, requires a successful durable cursor
receipt, and reports delivery failures without automatic retries. Text and
structured callbacks share a per-run delivery barrier with terminal release.
Release closes output admission and waits up to 30 seconds for accepted requests
to finish. Failed, panicked, timed-out, or overflowed delivery prevents the
completion request; reconcile durable output and run state before retrying.
Each output request has a 25-second timeout. There may be at most 64 pending
output requests per run. Late callbacks are rejected after admission closes. The barrier remains on the task timeline even
when execution times out.
For Forgejo-origin tasks, output and the corresponding session transcript are
committed in the same transaction. Missing sessions receive a stable task-derived
ID and verified tenant ownership. Typed events are preserved, including events
without narration; transcript ownership conflicts reject the entire append.
`forgejo::events` normalizes stored messages and recursively redacts credential
fields before hashing and publication. Its `ct-v1` IDs depend on the task, durable
message ID, event part, type, and redacted payload rather than window position.
`forgejo::publisher` reconciles these IDs against existing events and stops on
uncertain writes; retrying relists before appending. This is the publication
core. `forgejo::client::Client` supplies a fixed loopback HTTP transport with
explicit token authentication, encoded repository paths, bounded responses, and
validated append receipts. Redirects and visibly partial event lists fail. It
does not read destinations or credentials from task metadata.
`Runtime::publish_forgejo_transcript` accepts a trusted task/repository binding
and signed service credential, verifies tenant ownership, and rechecks identity
and OPA task/session read permissions before each remote request. It publishes
a consistent database snapshot in pages of up to 100 messages and 512 KiB,
rejecting oversized messages without skipping them. Snapshot reads do not block
workers; current task/session ownership is rechecked before every remote call.
A 30-second job budget is checked between requests; each in-flight request
retains its own 30-second transport deadline.
After a successful transcript pass, the HTTP publisher rechecks access and
updates the external task/session link. This PATCH omits lifecycle state so a
stage completion cannot reopen or complete its parent workflow. The separate
`Client::set_workflow_state` operation accepts explicit workflow-owner state,
result and error updates and validates the returned task/link/state receipt.
Optional automatic scheduling uses an operator-owned binding file (below).
Dynamic binding provisioning, remote HTTPS, and workflow-owner integration
remain unfinished.
Remote Forgejo transcript publication is not connected yet, so the Python
output implementation remains until that replacement is verified.

## Automatic Forgejo publication

Set `CODETETHER_FORGEJO_PUBLICATION_FILE` to an absolute JSON file path before
starting the Rust executable. Without this setting no publisher starts.

```json
{
  "address": "127.0.0.1:3000",
  "forgejo_token_file": "/run/codetether/forgejo-token",
  "service_token_file": "/run/codetether/service-token",
  "interval_seconds": 20,
  "bindings": [
    {
      "tenant_id": "tenant-id",
      "task_id": "codetether-task-id",
      "repository": "owner/repository",
      "remote_task_id": 7
    }
  ]
}
```

The address must be loopback and serve the Forgejo agent API at `/api/v1`.
Each token file contains only its token; the service token must be a signed
credential accepted by the configured authentication provider, with matching
tenant authority and OPA task/session read permissions. Files are bounded,
absolute, and reloaded before each job. The worker pins the startup service
identity: replacing a token may refresh it but cannot switch its user or tenant.

Bindings must be unique by local tenant/task and remote repository/task. Up to
128 jobs run serially; intervals range from 1 to 3600 seconds. Configuration
changes require a restart. Failed or uncertain remote writes are retried on a
later pass by relisting remote event IDs. Identity/access rejection halts the
worker; repair credentials or policy and restart it. Shutdown interrupts the
interval wait and drains any active bounded publication job. The publisher
updates session links without taking ownership of workflow lifecycle status.

## Standalone migration command

`./scripts/migrate` (from the repository root) builds and runs the Rust
`codetether-migrate` binary without Python. It supports `--dev`, `--prod`,
`--create`, `--url URL`, `--env-file PATH`, and `--json`. `make dev-migrate` uses this runner.
The binary reads `.env` in its working directory; the wrapper sets that to the
repository root. Shell variables take precedence, and an explicit URL overrides
environment and database-name selectors. Database creation quotes identifiers
and checks existence before applying the bundled migration plan. URLs are not
printed. Connections have the same local-only transport limits as the API.

`--json` emits one object containing `applied` and `skipped` migration-name arrays
and an empty `failed` array after the migration plan succeeds. It omits the human
summary and table listing. On failure, the command exits nonzero, writes a safe
diagnostic to stderr and emits no success object. A failure may follow earlier
committed migrations; it does not imply that the entire plan rolled back. A
caller must check the exit status before accepting a report. The command owns
the schema advisory lock; callers must not hold that same lock while invoking it.

Remaining Python services now invoke this same native command before exposing
their database pool. They no longer create tables or apply numbered migrations
in Python. Build the command before starting a legacy service:

```sh
cargo build --manifest-path rust-api/Cargo.toml --locked --offline --bin codetether-migrate
```

The shim uses `CODETETHER_MIGRATE_BIN` when set, otherwise the repository's
`rust-api/target/debug/codetether-migrate` if present, then `codetether-migrate`
from PATH. Install the binary or set an absolute path outside a checkout.
It passes the configured database URL through the child environment, bounds
the report to 64 KiB, and stops startup on migration failure or a 180-second
timeout. Cancellation and timeout kill and reap the child. Custom migration
directories are no longer accepted by the Python helper: the native binary's
bundled plan is authoritative. Explicit RLS administration remains separate.

## Checks

From the repository root:

```sh
./rust-api/check.sh check
./rust-api/check.sh postgres
```

The regular check runs the dependency guard, strict all-target Clippy, and Rust tests. It requires Cargo/Rust, `redis-server`, OPA, and Helm. The PostgreSQL check requires Cargo/Rust, Docker, OPA, and an already available `postgres:16-alpine` image. It runs the schema and wire integration suites serially in disposable containers with private Unix sockets or ephemeral loopback TCP ports; it does not use `DATABASE_URL` or the shared development database.

Both modes run Cargo with `--locked --offline`; they do not install dependencies or pull images. Run Cargo against this crate's manifest, not the agent submodule's:

```sh
cargo test --manifest-path rust-api/Cargo.toml --locked --offline --test cron_schedule
```

## Executable

Inspect arguments or start diagnostics without a database:

```sh
cargo run --manifest-path rust-api/Cargo.toml --locked --offline -- --help
cargo run --manifest-path rust-api/Cargo.toml --locked --offline -- --probe-only --listen 127.0.0.1:8003
```

In another terminal:

```sh
curl http://127.0.0.1:8003/health/live
curl -i http://127.0.0.1:8003/health/ready
```

Liveness returns 200. Readiness and `/health` remain 503 while application cutover is incomplete. A2A 1.0 task reads, listing, queued-task cancellation, asynchronous and streaming text submission, and task subscriptions are connected. Continuation remains unavailable. Non-loopback listeners are rejected.

Run `make dev` from the repository root to prepare local PostgreSQL, build the Rust API offline, and launch the UI. The root `.env` supplies configuration. `make dev-no-worker` uses an already configured database. The API binds an available loopback port. The launcher waits for `/health/live` to return `{"status":"alive"}` before starting the UI or optional worker, while retaining the two-minute startup deadline. A bound port alone does not trigger dependent startup. This is a liveness check, not a claim of full migration readiness. The UI proxies browser API traffic to it; the launcher prints the UI’s HTTPS LAN URL when Next.js is ready. If either process exits, the other is stopped. There is no Python watcher or automatic SDK generation on this path. Restart after editing Rust. OPA and trusted Keycloak keys must be provisioned separately.

Use `make dev-with-worker` to include an existing Rust worker binary, or `make run-all` with an already configured database. Set `CODETETHER_RUST_BIN` to its executable path. Any child exit stops the other children. This launcher does not build the separate agent repository or stop unrelated workers.

For a local SPIRE worker, configure the API trust bundle and audience described below. In the root `.env`, set `SPIRE_AGENT_BIN` to the spire-agent executable and `SPIRE_AGENT_SOCKET` to its Workload API socket. Set `SPIFFE_EXPECTED_ID` to the exact SPIFFE URI bound to the worker, `CODETETHER_WORKER_ID` to its registered ID and `WORKER_NAME` to its registered name. The launcher uses a private loopback relay to refresh short-lived JWT-SVIDs for the worker. The UI still targets the bound API directly.

If you trust the local SPIRE agent to supply verification keys, set
`CODETETHER_DEV_SPIRE_BUNDLE=1` in the root `.env` for `make dev-with-worker` or
`make run-all`. The launcher selects the JWT bundle for `SPIFFE_TRUST_DOMAIN`
from that socket and verifies the expected worker's SVID with
`codetether-svid-check` before starting the API and on each SVID refresh.
It atomically replaces a private, per-run bundle only after verification succeeds.
The operator's `SPIFFE_BUNDLE_FILE` stays untouched and `SPIFFE_BUNDLE_VALID_UNTIL`
still limits trust. Without this option, rotate the configured file when SPIRE
changes signing keys. A stale file can cause 401s even with a fresh JWT-SVID.

With the debug verifier installed under the API target directory, run
`CODETETHER_TEST_SPIRE=1 node --env-file=.env --test --test-name-pattern='local SPIRE' tests/dev-rust.test.cjs`
from the repository root to check the socket and verifier without starting a worker.

Check the launcher for HTTP 200 on both worker registration and the task stream. A connected worker can still be idle when **Stop all sessions** is active in Dashboard → Admin. Restarting the worker preserves that tenant-wide setting.

For the API alone, run `make run` (loopback port 8001 by default) or
`make run PORT=8003`. This builds and directly executes the Rust server, with
no Python interpreter or watcher. It uses the same root `.env` settings and
automatic migrations. `scripts/run-api` can also be invoked directly with
native CLI arguments and exported settings; it does not load `.env` itself.
`RELOAD=1` no longer enables a Python watcher on this command.

Normal startup requires these exported settings before it applies migrations:

| Setting | Value |
| --- | --- |
| `KEYCLOAK_ISSUER` | Exact trusted issuer URL, including its realm path |
| `KEYCLOAK_REALM` | Realm name |
| `KEYCLOAK_AUDIENCE` | Comma-separated accepted audience/client IDs |
| `CODETETHER_JWKS_FILE` | Absolute path to the trusted issuer’s public JWKS snapshot |
| `CODETETHER_JWKS_VALID_UNTIL` | Snapshot validity deadline in UTC epoch seconds |
| `CODETETHER_POLICY_DATA_FILE` | Policy role data, normally `policies/data.json` |
| `OPA_ADDR` | Local OPA address; defaults to `127.0.0.1:8181` |

Provision the key snapshot through a trusted channel. The mounted file is reloaded for every authentication, so atomic file replacement takes effect without restarting. Missing, invalid, oversized, or expired keys fail closed without a cached fallback. Replacement does not extend `CODETETHER_JWKS_VALID_UNTIL`; fetching keys from Keycloak automatically is not implemented. OPA must be available for policy-protected operations. RS256 SPIFFE worker authentication is available with an explicit bundle configuration (below); extra execution lifecycle callbacks remain unconfigured. Cron, task-health scheduling, tenant recovery, and loop dispatch are available with the explicit service configuration below; other background services are not automatically started. Owned handlers retain their scoped worker notifications.

To start cron-triggered rule scheduling with the API, set both `CODETETHER_CRON_WORKSPACES`
(comma-separated workspace IDs, at most 64 unique entries) and
`CODETETHER_SERVICE_TOKEN_FILE` (an absolute path to a trusted regular file
containing a Keycloak bearer access token, optionally followed by one newline).
The token must have the required OPA automation, task, and workspace permissions.
Startup verifies the token and workspace access, then owns one poller per
workspace with a 30-second interval and 100-rule page limit. Invalid service
credentials or denied workspace access fail startup before the HTTP listener opens.

Every rule page rereads the credential and verifies its signature, expiry,
audience, database tenant mapping, and OPA permissions. Atomically replace the
file to rotate tokens for the same subject, realm, and tenant; changing that
identity is rejected. Missing or expired credentials, changed tenant scope,
policy denial, or unavailable dependencies halt the affected poller and emit a
halt message. After a halt, correct the cause and restart the API. Keycloak token
acquisition/refresh is not automatic. Treat the token file as a secret; it is
never included in startup errors. Omitting both settings leaves cron disabled.

For task-queue and task-metric health monitoring, set
`CODETETHER_HEALTH_WORKSPACES` (at most 16 unique comma-separated workspace IDs)
and the same `CODETETHER_SERVICE_TOKEN_FILE`. This starts one tenant-scoped
health/rule poller every 30 seconds, with at most 100 checks, 100 rules per page,
and 100 rule pages per tick. Remaining pages are retained in memory and drained
before the next sweep. The credential needs automation, proactive, task, and
workspace permissions. The same identity/expiry checks and halt/restart behavior
as cron apply. Both schedulers may be enabled together or separately.

Health events are published through the native Redis broker in the committed
check's tenant namespace, using `codetether:tenant:<hex-UTF8-tenant>:events`
and the same channel suffixed with `:<event-type>`. They are not copied to
legacy global channels. Native subscribers should construct
`Broker::for_tenant(client, verified_tenant)` and use `subscribe_all()` or
`subscribe(event_type)`; this also receives that tenant's registry lifecycle
events. Redis database numbers do not isolate pub/sub traffic.
Tenant channel selection is routing isolation, not publisher authentication;
enforce identity/OPA checks and Redis ACLs at the boundary.
`CODETETHER_REDIS_ADDR` defaults to `127.0.0.1:6379` and accepts only a literal
loopback IP and nonzero port. Optional `REDIS_USERNAME`/`REDIS_PASSWORD` configure
Redis authentication; a username requires a password. Startup verifies the Redis
connection before starting either scheduler when health monitoring is enabled.
A later publication failure is logged, but cannot undo an already committed
health result; Redis pub/sub is not durable delivery. HTTP and SQL probes use
the explicit target configurations documented below. General event ingestion
uses the separate authenticated MCP `publish_event` path; health notifications
are not fed back through the legacy Python broker.

Set `CODETETHER_RECOVERY_ENABLED=true` with
`CODETETHER_SERVICE_TOKEN_FILE` to run tenant recovery every 30 seconds. The
tenant comes from the verified credential and database mapping. Each bounded
sweep rechecks identity and OPA automation/task permissions before resetting
daily loop counters, recovering orphan iterations, reconciling completed loop
tasks, and expiring overdue task runs (at most 100 rows per operation). An
authorization or identity-verification failure halts the poller before that
sweep mutates the database. Correct the cause and restart the API to resume.
The setting accepts only `true` or `false`; recovery is disabled by default and
can be enabled independently of cron and health monitoring. Extra execution
lifecycle callbacks remain unconfigured. An uncertain commit in
any recovery stage halts that poller and records its phase. Reconcile the
durable database state before restarting it; completed task expirations remain
committed even when subsequent loop-feedback persistence is uncertain.


For perpetual-loop dispatch, set `CODETETHER_LOOP_WORKSPACES` to at most 64
unique comma-separated workspace IDs and configure the same service token file.
One poller per workspace checks up to 100 loops every 15 seconds, retaining the
page cursor. It uses the existing due-time, daily-iteration, budget, and task
creation rules; the model downgrade threshold is 0.8. The service credential
needs automation, task, and workspace permissions. Identity, OPA permission,
and the original tenant/workspace path binding are rechecked before each page.
A failed check halts that poller before dispatch; correct the cause and restart
the API. Individual task creation still checks durable workspace ownership
inside its transaction. Committed tasks use the shared worker notification path.





With these settings exported, migrate the development database and start the API:

```sh
cargo run --manifest-path rust-api/Cargo.toml --locked --offline -- \
  --listen 127.0.0.1:8003 \
  --postgres-socket /var/run/postgresql/.s.PGSQL.5432 \
  --postgres-user codetether --postgres-database codetether
```

Replace the socket, role, and database with the development instance's values. Add `--migrate-only` to exit after migration without requiring the API settings above. Startup applies missing migrations under an advisory lock before opening the listener; failure exits with a nonzero status. Schema and migrations are bundled at build time, so a copied binary needs no Python source tree or external SQL files. Builds read numbered SQL from `rust-api/migrations`. `--migrations DIR` selects an explicit replacement plan.

`rust-api/migrations/` is the canonical migration directory. The temporary
`a2a_server/migrations` symlink lets the remaining Python runtime use the same
files until its removal. Add migrations here, preserving existing filenames:
the database ledger identifies applied migrations by filename stem.

For a local PostgreSQL instance explicitly configured to trust its development
connection, replace the socket option with --postgres-address 127.0.0.1:5432.
The address must be a literal loopback IP with a nonzero port. This option also
works with --migrate-only. Supplying both connection options is rejected.

With no `--postgres-*` options, the executable reads the first nonempty
`DATABASE_URL` or `A2A_DATABASE_URL`, in that order:

```sh
# With a local database URL already exported in this shell:
cargo run --manifest-path rust-api/Cargo.toml --locked --offline -- --migrate-only
```

Supported URLs use `postgresql://` or `postgres://` with an explicit user and
database. Hosts may be a loopback IP, `localhost` (IPv4 loopback), or a
percent-encoded absolute Unix-socket directory. The default port is 5432.
Bracket IPv6 addresses and percent-encode reserved characters in credentials.
For example, `postgresql://codetether@%2Fvar%2Frun%2Fpostgresql/codetether`
uses `/var/run/postgresql/.s.PGSQL.5432` without a password.

The only supported query option is `sslmode=disable`; other options, remote
hosts, multi-host URLs, and requested TLS modes are rejected. Explicit
`--postgres-*` options must form a complete configuration and override the
environment URLs. Invalid primary URLs never fall back to secondary URLs.
The executable neither starts PostgreSQL nor loads `.env` files itself.
Its database
transport supports local Unix sockets with peer/trust authentication and
loopback TCP with trust authentication. For password-protected local PostgreSQL,
add `--postgres-password-env NAME` to read the password from an explicitly named
environment variable. This requires SCRAM-SHA-256, including verification of the
server signature; cleartext passwords, MD5, and trust fallback are rejected.
Passwords currently must be printable ASCII (1–1024 bytes); Unicode SASLprep,
remote TCP, TLS, and SCRAM channel binding are not implemented. Without this
option or a password in the URL, password challenges still fail without sending credentials.
The shared application runtime accepts the same transport choice
through postgres::usage::Config.endpoint (Endpoint::Unix or Endpoint::Tcp).
Handlers, billing transactions, background services, and local-agent
reservations open connections through that configuration.
Set `Config.password` to `Some(Password::new(value)?)` to require SCRAM on
shared runtime connections; `None` retains explicit peer/trust behavior.
The credential has no Debug/Display representation and clones share its
storage. Worker streams and background services retain the credential when
cloning the configuration. Startup migrations use this same connection path.

## Shared application runtime

`postgres::conversation_runtime::Runtime` composes the implemented handlers and owned background workers. Its caller supplies user/worker credential verification, OPA, database configuration, and task publication.

Integration-tested areas include:

- Tenant-scoped task creation, discovery, claims, leases, checkpoints, completion, cancellation, release/retry, and worker SSE delivery.
- Worker registration/discovery, queued UI workspace validation and worker confirmation, workspace and conversation access, and task-backed remote session resume.
- Persistent cognition loops and recovery; rule CRUD; event/health evaluation; cron dispatch and an owned periodic worker.
- Five-field cron expressions and named timezones, including recurring DST, skipped times, and repeated times.
- Health-check CRUD, task-queue probes, and measured tenant task metrics.
- Persona catalog CRUD and assignment/clearing on tenant-owned workers.
- Agent-definition catalog reads and custom-definition CRUD on tenant-owned workers.

These are shared runtime capabilities, not routes served by the probe command. Passing tests does not establish full Python parity or production readiness.

## Remaining cutover work

Complete SPIFFE/SPIRE integration, TLS transport, and the permitted
system-service/tool boundary remain unresolved. Keycloak user login and
SPIFFE/SPIRE workload identity must both be preserved.

The native JWT primitives now verify RS256 signatures against explicitly supplied
issuer-trusted RSA keys, in addition to parsing and claims-policy checks.
`identity::keycloak_verify::TrustedIssuer` combines signature verification with
an exact issuer binding, audience and expiry policy, a bearer access-token type
check, and a required subject. It accepts an explicitly trusted JWKS snapshot
or bounded local file, with a fixed deadline. File-backed verifiers reload the trusted mount on every request and reject missing or invalid replacements without falling back to old keys.
`postgres::keycloak_auth::KeycloakAuthentication` connects this verifier to the
shared HTTP runtime. It resolves the tenant from the verified realm in
PostgreSQL on every request and validates role/scope fields. Caller-provided
tenant and worker claims cannot supply that identity. User tokens are denied
worker-only operations. Automatic trusted-key refresh and workload identity
provisioning remain unfinished. The normal executable combines this user
authenticator with the optional SPIFFE provider below.

The executable must still start its remaining background services, finish workload-authentication coverage, and expose dependency-based readiness. Remaining Python endpoints, integrations, and services still need implementation and wiring; HTTP/database health probes are among those gaps. Development commands and UI/worker callers need end-to-end verification against the Rust executable before their Python paths are removed.

See the [consolidation record](../docs/rust-api-consolidation.md), [worker execution contract](../docs/rust-worker-execution.md), and [agent/server protocol boundary](../docs/rust-agent-protocol-boundary.md) for detailed status and remaining integration work.

### SPIFFE verification in progress

`identity::spiffe` parses canonical SPIFFE IDs and verifies RS256 JWT-SVIDs against
an explicitly trusted, expiring bundle snapshot. It enforces the SPIFFE header
profile, selects only `use=jwt-svid` keys, and checks trust domain, audience, time,
and an optional configured issuer. A verified SVID grants no tenant or role by
itself. Enable it in the executable with an absolute `SPIFFE_BUNDLE_FILE`,
`SPIFFE_BUNDLE_VALID_UNTIL` (UTC epoch seconds), `SPIFFE_TRUST_DOMAIN`, and
`SPIFFE_AUDIENCE`. Optional `SPIFFE_ISSUER` pins the issuer claim. The bundle
file is bounded and must contain SPIFFE `use=jwt-svid` keys. Startup validates
it, and every workload authentication reloads it. Replace it atomically to
rotate keys; removed keys stop authenticating new requests. Missing or invalid
files fail closed without cached-key fallback. Rotation does not extend
`SPIFFE_BUNDLE_VALID_UNTIL`; restarting with a newly authorized deadline is
required. Keycloak user configuration is still required.

Workloads must have a stored `agent_identity_bindings` entry whose tenant and
Keycloak realm still match the tenant table. Roles come from that binding.
Worker operations additionally require exactly one active worker with the same
`spiffe_id` in that tenant. Token path segments, private claims, and request
headers never grant a worker ID or tenant. Missing bindings fail closed; there
is no legacy shared-token or path-derived authority fallback.

Worker stream deadlines cannot outlive either the signed token or bundle
snapshot. Existing stream registration checks still apply; authority bindings
are resolved per new request, not continuously reauthorized on an open stream.
Other signing algorithms, automatic SPIRE bundle acquisition outside the development launcher, transport security, and identity
provisioning remain required work before replacing the Python SPIFFE path.

### Queue run inspection

`GET /v1/queue/runs` and `GET /v1/queue/runs/{id}` use the authenticated
user's identity, OPA `tasks:read`, and persisted tenant/user ownership. Lists
accept `status` (`queued`, `running`, `needs_input`, `completed`, `failed`,
`cancelled`) and `limit` (1–100, default 50), ordered newest first with an ID
tiebreaker. Invalid, duplicate, or unknown query parameters return 422.

Both routes are user-scoped, including for administrators. A run from another
user or tenant, an absent run, or a run linked to a task in another tenant
returns 404 on detail lookup. Lists omit those rows. Responses retain the
Python API's listing/detail fields, omit internal lease fields, and disable
caching. The list excludes full results; detail includes them. Database/policy
outages fail closed.

`GET /v1/queue/my` requires OPA `queue:read` and returns user/tenant-scoped
queue counts, persisted user limits, up to 20 active runs and 10 recent runs.
All fields come from one PostgreSQL statement snapshot. Active runs sort by
running, needs-input, then queued, with priority and creation-time ordering.
Recent runs retain the legacy creation-time 24-hour window; `total_this_month`
retains the legacy rolling 30-day window. Limits from another tenant are never
returned; missing user limits use the existing free-tier defaults. Requests
with a body or query parameters are rejected. Full results and lease credentials
are excluded.

`GET /v1/queue/status` is explicitly global operational visibility and requires
OPA `admin:access`, including the corresponding scope for API-key identities.
It returns queue wait/count statistics, notification retry/sent statistics, and
hosted-worker pool capacity from one database snapshot. There is no permissive
development-mode administrator bypass. The existing creation-time 24-hour
window is preserved for terminal and notification counts.

All four queue inspection routes now belong to the Rust API. The replaced
Python queue router and its summary methods have been removed; the remaining
Python runtime does not serve these endpoints. Python queue execution and
notification services still require migration before the full cutover.

### Completion notification delivery

The native notification store and `Runtime::deliver_notification` now manage
email and webhook attempts independently. Claims require a tenant-owned task
and run in `completed`, `failed`, or `needs_input` state. Each attempt gets a
random claim token and a dedicated lease timestamp. Native senders recheck the
claim before external I/O; receipts must match the current token, destination,
task and run status. Stale receipts cannot mark a newer attempt sent or failed.

The runtime verifies the service identity, pins its subject, and checks OPA
`queue:write` and `tasks:read` before claiming, sending, and recording results.
Transports must report success only on confirmed provider acceptance. Errors
are stored as failed attempts with 60-second then 300-second retry delays;
three failed attempts exhaust retries. A pending claim can be recovered after
five minutes, including legacy pending rows without a dedicated timestamp.
Unrelated task-run updates do not extend native claim leases.

This is retryable, at-least-once delivery, not exactly-once delivery: a provider
may accept a request before its response or the database receipt is lost. A
revoked credential cannot record a receipt even if delivery already occurred.
External HTTPS remains to be connected. Rust now owns task-run notification
delivery: the hosted Python worker no longer sends or retries these messages.
Migration 043 removes the legacy unfenced claim/receipt functions while preserving
existing run data and retry state. Older hosted-worker binaries must be stopped
before applying this migration. The separate Python reaper and worker-SSE
email entry points have also been removed. Background notification delivery
is disabled unless explicitly configured below.

The native `notification_webhook::Webhook` sender and
`Runtime::deliver_webhook` support an explicitly configured literal loopback HTTP
URL and nonempty signing secret. The persisted destination must match exactly.
They do not resolve DNS, follow redirects, choose a destination from task data,
or downgrade HTTPS. External HTTPS endpoints remain unsupported.

Webhook payloads retain `event`, `run_id`, `task_id`, `status`, `result`,
`error`, and `timestamp`. The body is serialized once and those exact bytes are
signed with HMAC-SHA256 in `X-CodeTether-Signature: sha256=...`. The timestamp
header and signed body use the same instant. Receivers must validate the signed
body timestamp (and its agreement with the header) for replay protection; the
header alone is not covered by the legacy body-signature format. Only 2xx
responses count as accepted delivery. HTTP errors, redirects, transport errors,
and malformed responses feed the existing failed-attempt/retry path.

### Automatic webhook delivery

Set `CODETETHER_WEBHOOK_DELIVERY_FILE` to an absolute JSON configuration path:

```json
{
  "tenant_id": "tenant-id",
  "destination": "http://127.0.0.1:9000/hooks/completion",
  "service_token_file": "/run/codetether/service-token",
  "signing_secret_file": "/run/codetether/webhook-secret",
  "interval_seconds": 20,
  "batch_size": 10
}
```

The runtime owns one serial worker for this binding and joins it on shutdown.
It scans eligible first deliveries, due retries and recoverable pending claims
only for the configured tenant and exact destination. It never sends to another
URL found in a task. The batch size is 1–100 and interval is 1–3600 seconds.
Startup validates credentials, permissions, signing configuration and database
access before serving requests.

The service bearer token and signing secret are reloaded from bounded files;
trailing CR/LF bytes in the secret file are removed. The verified service subject
is pinned at startup. Missing credentials, identity changes, authorization denial
and uncertain delivery commits stop the worker. Temporary discovery failures
are retried on the next interval. Config changes require a restart; credential
and signing-secret rotation do not. Stopping interrupts the polling wait and
finishes any active delivery before joining the worker. External HTTPS and
automatic email delivery are not enabled by this setting.

### Task email delivery

`notifications::email` builds SendGrid-compatible JSON envelopes for completed,
failed and needs-input tasks. It extracts text from NDJSON results, bounds
result/error previews, escapes all dynamic HTML fields, and supports reply
addresses of the form `prefix+session+workspace@domain` when explicit session
context is supplied. Reply instructions appear only when a reply address exists.
Addresses use a conservative ASCII dot-atom form; quoted and internationalized
mailboxes are rejected rather than rewritten.

`notification_email::Sender` posts envelopes to `/v3/mail/send` on a configured
literal loopback address using an explicit bearer credential. Only HTTP 200 or
202 is accepted. `Runtime::deliver_email` connects this sender to the existing
credential/OPA checks, fenced claims and retry receipts. The claim adapter uses
the full result's summary/result text when available and otherwise the stored
summary. Like the old hosted-worker completion caller, it does not invent reply
session context. External SendGrid HTTPS and the remaining Python email entry
points have not yet been cut over.


### Automatic email delivery

Set `CODETETHER_EMAIL_DELIVERY_FILE` to an absolute JSON configuration path:

```json
{
  "tenant_id": "tenant-id",
  "address": "127.0.0.1:9001",
  "from_email": "notifications@example.com",
  "worker_name": "CodeTether",
  "service_token_file": "/run/codetether/service-token",
  "api_key_file": "/run/codetether/email-api-key",
  "interval_seconds": 20,
  "batch_size": 10
}
```

This binding uses the same serial notification worker as webhook delivery,
including startup authorization, subject pinning, credential reload, durable
retries and interruptible shutdown. It scans eligible email deliveries only for
the configured tenant and posts to the fixed local provider address; recipients
come from each claimed run. Both files are reloaded before delivery; whitespace
around the email API key is trimmed. Invalid or missing provider credentials
stop the worker before claiming another run. Bounds are the same as the webhook
binding. Both bindings can run together and their attempt state is independent.
Configuration changes require restarting the server.

Configure the Rust notification bindings for task execution. Without a configured
Rust delivery worker, terminal-run notifications remain queued. The Python
hosted worker has been retired.

### Inbound reply preparation

`notifications::reply::Routing` builds and parses the same
`prefix+session[+workspace]@domain` addresses used by outbound task emails.
Parsing requires the configured domain and exactly one session plus an optional
workspace. Prefix and domain comparisons ignore case; session and workspace
identifiers retain it. Display-name wrappers and recipient lists must be decoded
by the ingress adapter before this parser is called.

`Routing::prepare` extracts plain-text reply content and optional `[model:...]`,
`[use:...]` or `[with:...]` subject tags. Aliases are supplied by configuration;
explicit provider/model IDs keep their case. Conflicting tags are rejected.
Quoted-only replies are rejected, and short answers never fall back to quoted
instructions. Subjects are limited to 4 KiB and bodies to 1 MiB. HTML-only replies
are not converted to executable task text.

These helpers do not authenticate a sender or create tasks. The inbound HTTP
adapter and sender-to-tenant identity binding still need connecting to the
authorized continuation writer before the Python inbound
handler can be retired. An address containing a session ID is not proof that the
sender may resume that session.

`notifications::continuation::prepare` now converts a parsed reply and an
already-authorized writable session binding into the existing durable resume
write. It preserves the email prompt, subject, sender metadata, model selection
and `resume_session_id`; it does not infer identity from the sender address or
fall back to a global workspace. Supplied session/workspace identifiers must
match the binding. The database rechecks current session, workspace and worker
tenant ownership during insertion, and publication runs only after commit.

Task IDs are derived from the verified provider delivery ID and bound tenant.
Retries, including retries with changed content, cannot create or publish a
second task. Migration 044 retains a delivery receipt independently of task
retention and backfills existing Rust email tasks. Duplicate insertion returns a
rejection rather than claiming delivery or execution success. The eventual
ingress adapter must distinguish replay from new input and preserve delivery
identity across retries. Receipts and tasks are inserted atomically; a failed
task insert rolls back its receipt. Receipt rows intentionally have no cascading
foreign keys, so task/session deletion cannot reopen delivery. They contain only
the hashed task ID, tenant/session/workspace IDs and timestamp, not email bodies
or sender addresses. This writer queues the prompt in the task,
as the Python inbound flow did, without separately appending a conversation
message before the task commits.

`Runtime::receive_email_reply` is the authenticated application entry point for
normalized, user-submitted replies. It verifies the actual request credential,
requires a signed boolean `email_verified: true` and matching sender mailbox,
then checks session-write and task-write permissions through OPA. It binds the
session to authoritative workspace ownership before the atomic receipt/task
write. Keycloak authentication now retains the verified-email boolean from the
validated token. Local mailbox spelling is case-sensitive; domains ignore case.
Recipients may include the workspace or use the legacy session-only form.
For a session-only address, the runtime checks session-write permission before
resolving the session within the authenticated tenant. A missing or conflicting
record is rejected; it never falls back to a global workspace. Legacy sessions
with no tenant field inherit only their authoritative workspace ownership.
The subsequent authorization and atomic insert recheck ownership.

The Rust HTTP host exposes authenticated JSON and multipart text forms at
`/v1/email/inbound`. This is not a direct SendGrid webhook adapter. Provider ingress must verify
its transport and map sender identity to an authorized user before submitting a
reply; neither an email From header nor a provider service identity alone grants
user session access. The raw MIME adapter and provider identity mapping
remain unfinished, so the Python inbound handler is still present.


### Authenticated JSON email ingress

Set `EMAIL_INBOUND_DOMAIN` to the expected recipient domain; the optional
`EMAIL_REPLY_PREFIX` defaults to `task`. Without a domain the route returns
503. Submit `POST /v1/email/inbound` with a verified user bearer credential and
`Content-Type: application/json`:

```json
{
  "delivery_id": "stable-delivery-identifier",
  "from": "user@example.com",
  "to": "task+session-id+workspace-id@inbound.example.com",
  "subject": "Re: task [model:provider/model-id]",
  "text": "Please continue."
}
```

All five string fields are required; extra fields, query parameters and bodies
larger than 1 MiB are rejected. The sender must match the token's verified email.
The environment-configured route supports explicit model IDs; the application
adapter also accepts operator-provided alias mappings.

A committed task returns 202 with `success`, `task_id`, `status: "queued"` and
`published`. A publication failure leaves the durable task queued and sets
`published: false`. Duplicate receipt or changed scope returns 409; an uncertain
commit returns 503 with `email_commit_unknown`. Preserve the delivery identifier
on retries. No response implies that a worker has executed the task.


The same endpoint accepts a bounded text-only subset of
[multipart/form-data (RFC 7578)](https://www.rfc-editor.org/rfc/rfc7578.html).
Submit the same five fields using `Content-Disposition: form-data; name="..."`
parts. Boundaries may be quoted; field values use UTF-8, with optional
`Content-Type: text/plain; charset=utf-8`. The parser bounds boundaries to 70
bytes, each part's headers to 8 KiB and eight headers, total fields to 32, and the
whole body to 1 MiB. The email endpoint still requires exactly its five fields.

Duplicate fields, file parts, transfer encodings, non-UTF-8 values, preambles and
epilogues are rejected. No attachment is written to disk. Multipart decoding
uses the same verified-sender, OPA and receipt checks as JSON; accepting this
media type does not authorize a provider to impersonate a user. Provider-specific
extra fields and raw MIME messages still require the remaining ingress adapter.

Accepted native replies are also recorded in `inbound_emails` in the same
transaction as the task and delivery receipt. The row includes the authenticated
sender address, recipient, cleaned subject and reply text, tenant, workspace,
session, task ID and processing timestamps. Its `processed` status means the
continuation was queued, not executed. Replays do not append audit duplicates;
failed task or audit insertion rolls back the entire operation. Rejected or
unauthenticated requests are not stored by this path.

Direct provider integration still needs sender authorization in addition to
transport verification. SendGrid documents OAuth and signed requests for
[Inbound Parse security](https://www.twilio.com/docs/sendgrid/for-developers/parsing-email/securing-your-parse-webhooks).
Signature validation must use the unchanged request body before multipart
parsing. Provider authentication alone must not be treated as user authorization
for a CodeTether session.

The root `Dockerfile` builds static Rust API and database-diagnostic executables
and places them, plus policy role data, in a nonroot `scratch` image. Python, pip packages, a
shell, and the old Python entry point are not included. The build context is
restricted by `Dockerfile.dockerignore`; application compilation is offline.
The default builder is the project's pinned Rust 1.99 image; use
`--build-arg RUST_BUILDER=...` to select another trusted compatible toolchain.

Build with `docker build --network=none -t codetether-native-api .` after making
the builder image available locally. `docker run --rm codetether-native-api
--help` displays the native CLI. Mount trusted key files read-only and supply
the normal identity/database settings for application startup. Migrations are
embedded in the executable. The default listener is `127.0.0.1:8000` **inside
its network namespace**: publishing a Docker port alone does not expose it.
Use a proxy sharing that namespace. PostgreSQL and OPA must also be reachable
through supported local endpoints. Helm now invokes `/app/codetether-api` in
every deployment mode. Its default exec probes call the same binary with
`--check-live` or `--check-ready` and `--listen 127.0.0.1:8000`; checks contact
the existing server without loading database or identity configuration.
Readiness remains unsuccessful while the application cutover is incomplete.
Cluster networking and mounted native authentication configuration still need
migration before deploying this image there. Existing values files overriding
HTTP probes must be updated to the native exec probes.

For chart-managed key mounts, set `nativeIdentity.keycloak.existingSecret` to
an existing Secret containing `jwks.json` (override the key with
`nativeIdentity.keycloak.key`) and set `nativeIdentity.keycloak.validUntil` to
its explicit UTC epoch deadline. The chart sets the native issuer and realm
from `keycloak.issuer` and `keycloak.realm`; the audience defaults to
`keycloak.clientId`, with `nativeIdentity.keycloak.audience` as an override.

For workloads, enable `spiffe.enabled`, configure its trust domain and
audience, then set `nativeIdentity.spiffe.existingSecret` and
`nativeIdentity.spiffe.validUntil`. The default Secret key is `bundle.json`;
`nativeIdentity.spiffe.key` overrides it. An empty `spiffe.issuer` omits the
optional issuer restriction. Both mounts use read-only directories without
`subPath`, allowing Kubernetes to project updated keys for the runtime to
reload. These Secrets are not created by the chart. Missing or expired keys
still fail closed; replacing keys does not extend the configured deadline.

The `/v1/a2a` and `/a2a/jsonrpc` endpoints now route A2A 1.0 `GetTask`,
`ListTasks`, and `CancelTask` to the same PostgreSQL executions as worker
REST and MCP. Requests require `A2A-Version: 1.0`, JSON-RPC envelopes, and
verified credentials. Tenant and resource OPA checks apply before access;
cancellation uses the existing atomic cancellation and post-commit publisher.
Existing execution IDs have stable task-scoped context IDs, independent of
worker session changes. Results appear as artifacts; internal routing metadata and non-A2A prompts
are not exported. Original A2A messages are retained and returned as history.
Continuation of an existing task/context remains to be wired.
A2A status timestamps and list filtering use the execution row's persisted
`updated_at`, rather than its start or completion time. Legacy records without
an update timestamp fall back to their creation time. The timestamp remains
internal to the execution model, preserving the existing REST response shape.

For new asynchronous text tasks, send `SendMessage` with
`configuration.returnImmediately: true` and the application routing metadata
`codetetherWorkspaceId`. The workspace must belong to the authenticated tenant
and have an active assigned worker. For example, the JSON-RPC `params` are:

```json
{
  "message": {
    "messageId": "unique-client-message-id",
    "role": "ROLE_USER",
    "parts": [{"text": "Review this workspace"}]
  },
  "configuration": {"returnImmediately": true},
  "metadata": {"codetetherWorkspaceId": "workspace-id"}
}
```

The original request is stored with the task in the same transaction. Text
parts are joined with newlines for the worker prompt. Tenant/message identity
produces a deterministic task ID; while that task exists, repeat submissions
are rejected without rewriting content or publishing another task. A failed
notification does not undo a committed task and is reported in the
`X-CodeTether-Publication-Errors` header. Existing context/task IDs, reference
tasks, extensions, nontext content, push configuration, and blocking responses
are rejected before writes. Accepted output modes must be empty or
`text/plain`. These limitations remain migration work, not full A2A support.

`SubscribeToTask` accepts a task `id` and optional `tenant` on the same endpoints.
It returns an SSE snapshot followed by updates polled from committed task rows
at one-second intervals. Changed result artifacts precede the terminal status,
which closes the stream. Already-terminal tasks reject subscriptions. The
original credential, pinned principal, tenant ownership, and OPA permission are
rechecked before each frame; loss of access closes the connection. Connections
last at most 15 minutes, with a 64 KiB JSON limit per frame. Polling can coalesce
intermediate states; this is not an event-history replay interface.

`SendStreamingMessage` accepts the same text message and workspace metadata.
Configuration may be omitted; `returnImmediately` is ignored for streaming,
while `historyLength` limits the initial task snapshot. Submission uses the
same authorization, atomic insert, and post-commit publication as `SendMessage`.
A task that finishes before the stream opens returns its terminal snapshot and
closes normally. A failed worker notification is logged; the committed task
remains available to workers and the stream continues to read persisted state.
The subscription limits above also apply to streaming submissions.

The native application host serves public A2A 1.0 discovery at
`/.well-known/agent-card.json` (GET/HEAD). `A2A_BASE_URL` sets the advertised
base URL, including an optional proxy path prefix; otherwise it uses the actual
loopback listener address and port. External URLs must use HTTPS. Credentials,
query strings, fragments, and ambiguous paths are rejected at startup. Host
and forwarding headers never change the card. Configure a reachable HTTPS
proxy URL for external clients; setting this value does not enable TLS on the
Rust listener. The card advertises JSON-RPC, streaming, text execution, and JWT
authentication, and describes the required workspace metadata and remaining
protocol limitations. The superseded Python discovery module and routes have
been removed. Probe-only mode does not advertise an application card.

The retired `/v1/opencode` namespace returns HTTP 410 for every method, including
nested paths. Responses retain the `/v1/agent` successor link and May 6, 2026
retirement date. The `Deprecation` header now uses the structured date required
by [RFC 9745](https://datatracker.ietf.org/doc/html/rfc9745#section-2.1), replacing
the former boolean value. Query strings are not echoed. The native route
requires no identity or database lookup; the Python retirement router and its
Python tests have been removed in favor of HTTP transport and hosting tests.

Run `make check-worker-registry-size` or `scripts/check-worker-registry-size`
for aggregate worker-registry storage diagnostics. The Rust command reads
`DATABASE_URL` (falling back to `A2A_DATABASE_URL`), prints counts and catalog
byte sizes grouped by activity in the last 24 hours, then workspace counts and
configuration byte sizes. Both JSON lines come from one read-only snapshot,
with a 15-second statement timeout. It does not apply migrations or print
worker payloads. A database role with SELECT on `workers` and `workspaces` is
sufficient. As with the native API, database connections require a Unix socket
or loopback TCP; external PostgreSQL TLS is not yet supported. This replaces
`scripts/check_worker_registry_size.py` and its asyncpg dependency.

Worker discovery applies tenant, connection-presence, online-only, and age
filters in PostgreSQL before loading model catalogs. A stale worker's large
catalog therefore cannot break the default listing. Explicit detail lookups
and `exclude_offline_hours=0` still include stale records; connected workers
bypass age filters. Model-search filtering remains in Rust. The 4,096-row
limit applies after database visibility filtering, and active or explicitly
requested oversized catalogs remain subject to the native transport limits.

`codetether-db-diagnostics --worker-query-check TENANT` runs the same worker
listing SQL as the API, using its default 24-hour visibility window and no live
connection overrides. It reports stored/visible row counts, model bytes, and
response bytes; it fails above 4,096 visible workers or at 5 MB of returned
JSON. Oversized database frames also fail. It never prints model catalogs.
The result describes this tenant's default query, not all filter combinations
or the live connection registry. Both diagnostic modes ship in the native
container at `/app/codetether-db-diagnostics`.

`scripts/verify_registry_hotfix.cjs` now requires
`CODETETHER_DIAGNOSTIC_TENANT` and invokes that binary in the API container;
it no longer uploads Python source. The old Python query-inspection script
has been deleted. This deployment check still targets the configured production
URLs/pod selector and must be run explicitly against the intended environment.

The `codetether-safe-help` binary replaces the harvester's Python CLI-help
wrapper. It scrubs credential-named environment variables only for help
requests and otherwise preserves arguments/environment. On Unix it executes
the real CLI in place, preserving signal and exit behavior. The harvester
Dockerfile includes the static helper; its Helm launcher requires a rebuilt
worker image. Python job supervision has not yet been replaced.

The Linux `job_process` module provides bounded subprocess execution for the
pending native Job bootstrap. It invokes an absolute executable with explicit
arguments/environment and null stdin, using `/usr/bin/timeout` for process-group
TERM/KILL escalation. Captured stdout and stderr each have a caller-selected
limit (at most 4 MiB); errors contain no command output. This requires GNU
coreutils in the Job image. It is intended for one-shot tools in an isolated
Job, not for sandboxing hostile commands that escape their process group.
The native Job bootstrap and supervisor use this module.

`codetether-job-bootstrap` now replaces the Python Job bootstrap. It reserves
a fresh directory, verifies the pinned Git head before creating a target
branch, merges the base branch without rewriting history, aborts actual merge
conflicts, and installs required repository hooks. Non-conflict Git errors fail
the bootstrap. Hook installation follows the source script’s current ordering
(cache gate before pre-commit), removing the drift in the old Helm copy.
The harvester image contains the executable and the controller invokes it
directly. This requires rebuilding/selecting that image before deployment.
Git, GNU timeout/df, Bash, and repository hook tooling remain external tools.

The transport-independent `job_supervisor` module defines task-outcome decisions
for the native supervisor. Worker exit alone cannot establish success;
termination and elapsed deadlines override a received completion, and shutdown
must be confirmed. The `codetether-job-supervisor` executable integrates these
rules with polling, process ownership, signal handling, and workspace auditing.
The Job template selects this Rust executable; both Python supervisor copies
and their superseded tests have been removed. Rebuild/select the harvester image
before deploying the updated template.

`job_supervisor::audit` implements the native local workspace check with bounded
Git subprocesses, an explicit environment, and a shared deadline/cancellation
flag. It reports the checkout head, every local branch head, dirty/stash state,
and commits absent from cached remote-tracking refs. It rejects detached,
shallow, partial, filtered, alternate-object, initialized-submodule, and linked
worktree layouts. It never fetches or deletes. Cleanup eligibility is only a
local-ref heuristic; it does not prove that a remote still holds those commits.
Real-Git integration tests cover SHA-1/SHA-256 repositories and pushed branches
missing from a single-branch clone's cached refs. The supervisor invokes the
native `codetether-job-audit WORKSPACE TIMEOUT_MS` executable, included in the
harvester image; the duplicate Python Git-audit implementation is removed.
Audit failures emit fixed diagnostics and cannot make a workspace eligible for
cleanup. The supervisor also rechecks its deadline and termination state after
the subprocess returns. Rebuild/select the image before deploying this change.

`job_supervisor::config` provides settings and credential loading for the
native supervisor. SVID mode reopens the sidecar's file on every request, accepts
regular files only, and never falls back to an environment token. Credentials
use the HTTP client's 4 KiB bearer limit; SVID files may end in LF or CRLF.
Readiness waiting checks cancellation and an explicit deadline. Server URLs
support HTTP/HTTPS, DNS/IPv4/bracketed IPv6, and plain path prefixes; credentials,
queries, fragments, escaping, and traversal segments are rejected. HTTPS polling uses an explicit loopback gateway selected by
`JOB_API_GATEWAY=127.0.0.1:PORT`; the gateway must provide upstream TLS and
certificate verification. Without that gateway, HTTPS fails before worker
startup. No TLS library or automatic plaintext fallback is added.

`job_supervisor::polling` adds a single-threaded status poller with one queued
observation, 2-second intervals, and request timeouts capped at 10 seconds or
the remaining job lifetime. Dropping the poller wakes its interval wait without
waiting for an in-flight request. Responses received after the deadline are
discarded; the supervisor must also check its deadline after dequeuing one.
Status decoding requires the exact task ID and a recognized state, rejects
duplicate JSON keys, and uses the native parser's 1 MiB response budget.
`LocalStatusSource` rereads credentials for each request. Configured HTTP URLs
support DNS, IPv4 and IPv6; DNS resolves once under a ten-second/startup-deadline
bound and its addresses remain pinned. Connections share the request deadline
and preserve the configured Host header. HTTPS requires the explicit local
gateway above. Neither path follows redirects or inherits proxy settings.
Other service integrations retain their loopback-only HTTP constructor.

`job_supervisor::process` owns a Linux worker session using `/usr/bin/setsid`,
procfs, and bounded Bash `kill` builtin invocations (with fixed positional
arguments, including small process-group IDs inside containers). Exit observation does not reap
the leader. Shutdown gives the group five seconds after TERM, sends KILL, then
reaps the leader within a further two seconds. Before group signals, it verifies
the child's parent PID, session, group, and start time. Dropping an owned worker
attempts immediate group shutdown. The supervisor must exclusively own child
reaping and use default SIGCHLD handling; other policies are rejected. This
module currently supports x86_64/aarch64 Linux Job hosts. Process groups do not
contain descendants that deliberately escape their session; Job/container
isolation remains responsible for that boundary.

The native `SignalMonitor` requires launching the supervisor through
`/usr/bin/env --default-signal=INT,TERM,CHLD --block-signal=INT,TERM`.
It checks the signal mask, observes pending TERM/INT through Linux procfs,
and sets the shared cancellation flag used by waits/audits. This avoids unsafe
signal handlers and third-party Rust libraries. Worker launch restores default,
unblocked INT/TERM/CHLD before creating its session. Shutdown can forward either
INT or TERM before KILL; the supervisor can preserve exit codes 130/143.
If both signals are already pending at observation, TERM takes precedence.
Real-process tests exercise each signal and confirm the worker is reaped.
The Job template now uses this launcher/monitor.

`job_supervisor::files` creates private Job files in the destination directory.
The bootstrap uses its atomic JSON result writer, which flushes file data and
the renamed directory entry. Replacing a result symlink never opens its target.
`OwnedWorker::spawn_with_log` sends both output streams to a fresh mode-0600 log
and refuses symlink or special-file log destinations. Existing regular logs are
atomically replaced, so hard links cannot redirect truncation to another file.
Without a log path, both worker streams remain disconnected from the console.

`codetether-job-supervisor` configures its signal mask by re-executing through
GNU env, then runs one targeted worker. It preserves the Job result schema,
private logging, API-confirmed completion, workspace audit, storage preflight,
and termination exit codes. Default worker and working paths are
`/usr/local/bin/codetether`, `/work`, and `/var/lib/codetether/repos`; isolated
setups may override `JOB_WORKER_EXECUTABLE`, `JOB_WORKING_DIRECTORY`, and
`JOB_WORKSPACE_ROOT` with absolute paths. `JOB_MIN_FREE_BYTES` enables the
free-space check. It ships in the harvester image and is selected by the Job
template. Helm settings `taskJobs.serverUrl` and `taskJobs.apiGateway` configure
the API URL and optional polling gateway; the default uses the cluster HTTP
service. Gateways must be provisioned separately.

`GET /v1/agent/workflows/github-app` supplies the workflow dashboard from one
read-only database snapshot. It returns repository/status totals, grouped
workflows, task rows, active run rows, routing states, and failure categories.
`repos` accepts up to 100 comma-separated filters (8 KiB total); `limit` defaults
to 250 and clamps to 1–1,000 rows per detail pane. Counts cover all matching
tasks rather than just the displayed rows. Responses use the native 1 MiB JSON
budget and reject oversized data rather than returning a partial dashboard.
The route requires verified tenant identity and OPA `tasks:read`. Administrator
roles do not bypass tenant scope, and a request header cannot select another
tenant. Worker joins and run rows must match the task's tenant; legacy runs
without tenant ownership are excluded. Database queries have a 15-second
statement timeout in addition to the connection's configured timeout.
The superseded Python route and four workflow-monitor helper modules have
been removed. PostgreSQL/OPA integration tests cover tenant isolation, counts,
classification, limits, and oversized stored data.

`GET /v1/analytics/funnel` and `GET /v1/analytics/attribution/{user_id}`
run in the native API with verified tenant identity and OPA `analytics:admin`.
Funnel reports accept `funnel_id` (default `default-signup-funnel`) and `days`
(default 7, range 1–3660). Shared funnel definitions are readable, but event
counts always belong to the caller's tenant. Each step independently counts
unique anonymous IDs in the inclusive date window; this preserves the existing
report semantics and does not enforce an ordered journey or `window_hours`.
Percentages round to two decimals, with ties to even and zero-safe denominators.
Attribution requires both the identity mapping and its linked event to belong
to the tenant, choosing the earliest first touch and latest last/conversion
touch. Missing attribution returns null fields. Legacy records with no tenant
are excluded. Reports use a read-only snapshot, a 15-second statement timeout,
and the 1 MiB response budget. Conversion forwarding integrations still have Python implementations pending
migration.

The native conversion queue exposes `GET /v1/analytics/pending-conversions`
and `POST /v1/analytics/mark-forwarded/{conversion_id}`. Both require verified
tenant identity and OPA `analytics:admin`. Ownership comes from the linked
analytics event; foreign or unowned conversions cannot be read or marked.
`platform` accepts only `x` (default), `fb`, or `google`. Listing defaults to
100 rows, permits limits 1–1,000, and orders oldest first with an ID tie-breaker.
Marking accepts a UUID and an optional JSON object (maximum 64 KiB), stores the
platform response, and updates only that platform's flag and timestamp.
Missing or inaccessible conversions return 404. These queue endpoints do not
send data to advertising services; the forwarding integration is still pending
migration. The superseded Python queue routes have been removed.

`POST /v1/analytics/identify` links identities and backfills previously unset
user/workspace fields in one native database transaction. It requires OPA
`analytics:write` and a verified tenant. Workspace IDs must belong to that
tenant; identity mappings and event backfills cannot cross tenant boundaries.
The existing globally unique anonymous-ID schema is retained: collisions with
foreign or unowned mappings return 409 rather than taking ownership. Missing
optional fields preserve existing values. The optional `traits` object is
accepted but not persisted, matching the previous API. Requests are limited to
64 KiB, string fields to 1,024 bytes, and unknown fields are rejected. Event tracking and page views are described below.

Analytics ingestion now runs through native `POST /v1/analytics/track` and
`POST /v1/analytics/page`, completing the analytics API migration. Both require
verified tenant identity and OPA `analytics:write`. Events, identity updates,
first/last/conversion touchpoints, and conversion queue insertion share one
transaction. A conversion-write failure rolls back all of them. First touch
is preserved; last and conversion touch are updated on subsequent events.
Workspace ownership and existing identity/touchpoint ownership are checked
before ingestion. Foreign or unowned identity collisions return 409.
Requests are bounded to 64 KiB; malformed fields return 422. Timestamps accept
the existing ISO/epoch forms and are normalized before database insertion.
The page endpoint supplies `page_view` and uses its URL as the landing page.
User-agent metadata is retained; IP addresses remain unset because the native
request context does not yet provide a verified client address. Untrusted
forwarding headers are not treated as client identity. The superseded Python analytics module and server registration are removed.

`POST /v1/crash-reports` now runs in Rust. It remains public best-effort agent
telemetry: valid reports return HTTP 202 with `status: "accepted"` and an
accurate `persisted` flag. Storage failure returns `persisted: false`, preserving
the client contract without exposing database errors. Reports do not grant
identity or permissions. Migration 045 creates the existing crash-report schema
at startup and preserves previously stored reports; requests no longer run DDL.
Payloads are limited to 128 KiB (96 KiB backtraces, 16 KiB error messages,
1 KiB metadata strings); malformed input returns 422. Invalid client timestamps
are stored as null, and empty context follows the previous null behavior.
The Python crash-report module and its server registration have been removed.

FinOps `GET /v1/finops/cost-breakdown` and `GET /v1/finops/cost-trend`
now run in Rust with verified tenant identity and OPA `billing:read`.
Both accept `days` (default 30, range 1–365). Breakdowns additionally accept
`group_by=model|user|project|environment|day`, defaulting to model. Costs use
PostgreSQL decimal aggregation and the existing 1,000,000 micro-cents per dollar
scale, rounding breakdowns to two decimals and trends to four. Date grouping
uses UTC, and future-dated usage is excluded. Trends use historical snapshots
before today and live usage for today, avoiding duplicate rows when a snapshot
for today already exists. Empty data returns an empty array; database failures
return 503 rather than silently appearing as zero spending. Each report uses a
read-only snapshot, a 15-second statement timeout, and the native JSON budget.
Python forecast, anomaly, budget, alert, and recommendation services remain
pending migration; the two superseded report routes and methods are removed.

FinOps alert management is native: `GET /v1/finops/alerts`,
`GET /v1/finops/alerts/summary`, and
`POST /v1/finops/alerts/{alert_id}/acknowledge`. Reads require OPA
`billing:read`; acknowledgement requires `billing:write`. All operations use
the verified tenant, and acknowledgement records the verified user ID.
Lists accept `unacknowledged_only` and `limit` (default 50, range 1–500),
ordered newest first with an ID tie-breaker. Summaries count all unacknowledged
alerts regardless of the list limit. Foreign and missing alert IDs return 404;
malformed IDs/filters return 422, and storage failures return 503. The Python
alert-generation logic remains until its migration; its API read and
acknowledgement methods have been removed.

FinOps recommendations can be listed through native
`GET /v1/finops/recommendations?status=open` and dismissed through
`POST /v1/finops/recommendations/{id}/dismiss` with a JSON object containing
an optional `reason`. Listing accepts `open`, `accepted`, `dismissed`, or
`implemented`, requires `billing:read`, and orders by estimated savings.
Dismissal requires `billing:write`; both operations enforce the verified tenant.
Reasons are limited to 8 KiB, bodies to 16 KiB, and IDs must be positive integers.
Missing or foreign IDs return 404; invalid input returns 422 and database errors
return 503. Savings dollars use decimal conversion from cents. Recommendation generation is native as described below; the Python
recommendation routes and service methods have been removed.

`POST /v1/finops/recommendations/generate` now requires `billing:write` and
runs the existing three heuristics in one native database operation: cheaper
models for short outputs, low Anthropic cache use, and requests costing more
than three times the 95th percentile. `lookback_days` defaults to 30 and accepts
7–90. Usage is restricted to the verified tenant and excludes future records.
The existing model-alternative mapping and active-price provider preference
are preserved; invalid zero-price comparisons are skipped. Savings use decimal
arithmetic. Analysis and inserts share one statement snapshot and transaction,
so an insert failure cannot leave a partially generated set. Repeated calls
create new recommendations, matching the previous behavior. These are heuristic
estimates; generation does not change model assignments or spending controls.

`POST /v1/finops/snapshots/build` now builds daily cost snapshots through the
native API. It requires verified tenant identity and `billing:write`; callers
cannot choose another tenant. `snapshot_date` accepts `YYYY-MM-DD` and defaults
to yesterday in UTC. The existing `build_daily_snapshot` database function
aggregates costs, token categories, averages, and maxima, upserts each model's
snapshot, and records the tenant's build time in one transaction. Rebuilding a
date updates existing rows. Invalid dates return 422; storage failures return
503 rather than a misleading zero count. The Python endpoint and helper have
been removed. Snapshot scheduling remains the caller's responsibility.

`GET /v1/finops/forecast` now calculates the monthly projection natively with
verified tenant identity and `billing:read`. It preserves the existing mean of
recorded daily costs (missing days are not imputed), projects across the actual
calendar month, compares the first and second halves for trend, and assigns
confidence at 7/14 elapsed days. With no recorded costs it returns a zero,
low-confidence, stable forecast. Previous-month comparison remains nullable.
The calculation uses a single statement snapshot and decimal arithmetic,
excludes future usage/snapshots, and uses live usage instead of a duplicate
snapshot for today. UTC month boundaries include leap years and year rollover.
Database failure returns 503. The Python forecast endpoint, service method,
and response model have been removed.

Budget-policy configuration is native at `GET` and `POST /v1/finops/policies`.
Reads require `billing:read` and writes require `billing:write`, with tenant
ownership taken only from the verified identity. POST retains the existing
same-name upsert and 201 response, preserving the policy ID on updates.
At least one nonnegative, 32-bit cent limit is required; explicit zero is valid.
Scope, period, and actions are checked against their supported values. Names
are limited to 100 characters and request bodies to 16 KiB. A webhook URL is
stored as configuration only; this endpoint does not make an outbound request.
Invalid input returns 422 and storage failure returns 503. Request-time budget enforcement remains pending migration; Python configuration
routes and methods have been removed.

`POST /v1/finops/policies/evaluate` now evaluates active policies natively with
`billing:write` and verified tenant scope. Daily, weekly, and monthly windows
use UTC and exclude future usage; user/model/project filters and hard-before-soft
precedence are retained. Limit comparisons use decimal arithmetic to avoid
32-bit overflow. The returned breaches, evaluation timestamps, and breach alerts
are committed together. A per-tenant row lock serializes evaluations before
checking the existing one-hour alert deduplication window. Alert insertion
failure rolls back evaluation timestamps as well. This operation reports policy
actions; it does not execute webhooks or enforce request-time blocks. The Python
evaluation endpoint, service method, and result model have been removed.

Native request-time budget admission checks prepaid balances, monthly limits,
and blocking policies before task creation or session resume. A2A normal and
streaming submission use the same check after workspace authorization.
`GET /v1/finops/budget-check` exposes the decision to the authenticated tenant.
Policy windows and user/model/project filters are honored; calculations use
UTC and decimal arithmetic. Rejected HTTP operations return 402 with
`BUDGET_EXCEEDED`; A2A reports a protocol permission error. Dependency failures
return unavailability rather than allowing work. Tenant IDs in request headers
cannot select the budget. Threshold alerts retain the previous crossing
heuristic and are deduplicated under a per-tenant lock. Native MCP currently
exposes only read/cancel tools, so discovery, inspection, and cancellation stay
available when a balance is exhausted. These checks do not reserve funds for
future usage or initiate automatic top-ups. The Python budget middleware and
FinOps enforcement method have been removed.

FinOps anomaly detection is native at `GET /v1/finops/anomalies`, requiring
`billing:read`. `lookback_days` defaults to 14 and accepts 3–90. The existing
population-standard-deviation tests for daily cost and request count, per-model
cost ratio checks, tenant sensitivity, and three-recorded-day minimum are
preserved. Baselines and current usage are tenant-scoped with UTC boundaries;
future usage is excluded. Critical findings create hourly-deduplicated alerts
under a per-tenant lock in the same transaction. Dependency failures return 503.
The Python FinOps service, API module, and their superseded tests are removed;
the native PostgreSQL/OPA tests cover the migrated FinOps routes and behavior.

Token billing `GET /v1/token-billing/usage/recent` is native and requires
`billing:read` for the verified tenant. It returns the existing usage-record
fields, converts micro-cents to dollar amounts with PostgreSQL decimal
arithmetic, and orders by timestamp and ID descending. `limit` defaults to 50
and accepts 1–500; invalid or duplicate parameters are rejected. As a ledger
view, this includes historical and future-dated entries. Database errors return
503 instead of an empty history. The Python route, response model, and service
method have been removed. Other token-billing routes remain to be migrated.

Token billing `GET /v1/token-billing/usage/summary` is native and requires
`billing:read` for the verified tenant. The optional `month=YYYY-MM` defaults
to the current UTC month. One SQL statement reads balances, usage totals, and
per-model totals from the same snapshot, with exact decimal dollar conversion.
Calendar boundaries include leap days and exclude the following month. Empty
months return zero totals and an empty model list. A zero-dollar spending limit
is reported as zero, and only a null limit is unlimited. Invalid months return
400; database failures return 503. The Python summary route and service method
are removed.

`PUT /v1/token-billing/config/spending-limit` is native. It requires
`billing:write` and atomically updates only the verified tenant's monthly limit
and alert threshold. Both fields accept nonnegative 32-bit integer cents;
omitted or null fields clear the corresponding setting, matching the original
PUT behavior. Zero remains an explicit zero-dollar limit in the response.
Invalid input returns 422 and database errors return 503. The Python route and
request model are removed.

`PUT /v1/token-billing/config/billing-model` is native and requires
`billing:write`. It atomically configures the verified tenant's `subscription`,
`prepaid`, or `metered` model, optional integer-cent monthly limit and alert,
and markup from 0 through 100 percent. Omitted limits clear the settings and
omitted markup resets to zero. Markup is stored with the existing PostgreSQL
numeric precision. Invalid requests return 422; database failures return 503.
The Python route, request model, and service method are removed.

`GET /v1/token-billing/pricing` is native, retaining the existing middleware's
`billing:read` requirement. It lists active prices, ordered by provider/model,
with optional `provider` filtering; an empty filter lists all providers.
Decimal prices are returned directly from PostgreSQL. A zero reasoning-token
price stays zero, while null continues to mean the output price applies.
Malformed filters return 422 and database errors return 503. The Python listing
route, response model, and service method are removed.

`PUT /v1/token-billing/pricing` is also native and requires `billing:write`.
It atomically inserts or updates global prices by provider/model while retaining
existing IDs and active/inactive status. Input and output prices are required;
cache prices default to zero and reasoning price to null. Values must be
nonnegative and fit the existing six-decimal PostgreSQL price columns
(maximum 999999.999999). Invalid requests return 422; database failures return
503. The Python pricing-write route, request model, and service method are
removed.

`POST /v1/token-billing/credits` is native and requires `billing:write`.
This is a manual credit grant, not a payment collection endpoint. It accepts
integer `amount_cents` from 100 through 2147483647, adds to the verified tenant's
balance atomically, and updates `tokens_as_of`. Dollar responses use decimal
arithmetic. Invalid input returns 422; database errors, including balance
overflow, return 503 without partially updating the account. Repeated successful
requests grant credits again, as in the original API. The Python route, models,
service method, and superseded mocked test are removed.

`GET /v1/token-billing/budget` is native and requires `billing:read`. It calls
`check_token_budget` with a UTC database session, preserving that function's
prepaid and monthly-limit rules and returning exact decimal dollar fields.
Zero limits remain zero, and null limits remain unlimited. This status lookup
is not a balance reservation; task admission separately uses the FinOps guard.
Dependency failures return 503. All token-billing API routes are now native;
`a2a_server/token_billing_api.py` and its Python router registration are removed.
Internal Python billing-service callers still remain to migrate.
The unused Python `BudgetCheck` model and `TokenBillingService.check_budget`
implementation are also removed. Budget behavior is covered by the native
PostgreSQL tests; the remaining Python billing service contains usage recording
and Stripe reporting, not budget decisions.

The superseded Python worker message-sync route and token-usage recorder are
removed. Native worker sync persists the transcript, resolves billing ownership
from the authorized workspace/session, and records each assistant-message
charge idempotently. The PostgreSQL HTTP integration test replays a sync and
verifies one ledger entry and one prepaid deduction. Existing tests cover
billing outages without losing the persisted message, forged workers, token
normalization, conflicting replays, and transaction failure behavior. The
remaining Python `token_billing.py` contains only legacy Stripe reporting.

The Python worker session-sync route and request model are removed. Native
`POST /v1/agent/workspaces/{workspace}/sessions/sync` persists sessions only
for the verified worker assignment and rejects attempts to overwrite a session
owned by another tenant/workspace. Replays update title, version, and summary
while preserving the original directory/project metadata, matching the existing
upsert contract. PostgreSQL integration checks cover those updates and rejected
worker/tenant forgeries. Native readers use PostgreSQL as the durable source;
this route does not require the legacy in-memory bridge or Redis snapshots.

External transcripts are accepted by native
`POST /v1/agent/workspaces/{workspace}/sessions/{session}/ingest` (also the
`codebases` alias). Verified identity and `sessions:write` authorization bind
all writes to the workspace tenant. Optional session metadata, source and worker
labels, message-field aliases, and generated IDs for messages without IDs are
supported. Worker labels are descriptive metadata and grant no authority.
Requests are bounded to 1 MiB and 4096 messages. Supplied message IDs allow
replay; missing IDs get new UUIDs per request. Imports do not charge token usage
or update worker caches. PostgreSQL errors return explicit failure with the
number of committed messages and an uncertain-commit flag; a session or earlier
messages can already have committed. The Python ingestion route/model and its
superseded mocked tests are removed. Integration tests exercise durable imports,
replays, millisecond timestamps, generated IDs, and ownership conflicts.

The Python session-detail and session-message GET handlers are removed. Native
`/v1/agent/{workspaces|codebases}/{workspace}/sessions/{session}` and its
`/messages` route use authorized PostgreSQL reads. Integration tests verify
that externally ingested transcripts can be read through both aliases and
that another tenant's workspace cannot expose them. The legacy Python history
helper remains temporarily because the signed transcript page still calls it.

The Python workspace session-listing route and its unused merge, sorting,
timestamp, and local-session-list helpers are removed. Native listing reads the
authorized workspace's PostgreSQL sessions and retains `q`, `limit`, `offset`,
`total`, and `hasMore`. Integration tests read an imported session through both
URL aliases, filter it by title, paginate beyond the result, and reject a foreign
workspace. Superseded Python ingestion/listing tests are removed.

The Python session-resume handler, request model, and unused worker-cache append
helper are removed. Native resume persists the human prompt, queues remote work
with the original session binding and routing metadata, or resumes/starts the
local agent through the native runtime. Existing PostgreSQL integration checks
cover queued tasks, worker notification isolation, local prompt persistence,
active-session updates, and cross-tenant rejection. Native contract tests cover
request defaults and uncertain task commits. The unused Python session snapshot
map and its Redis-key helper are also removed.

Signed task transcript pages now run in Rust at `/sessions/tasks/{task}`.
The existing HMAC-SHA-256 `expires`/`signature` format is preserved, using
`CODETETHER_SESSION_VIEW_SECRET` or the existing `FORGEJO_WEBHOOK_SECRET`
fallback. Links grant access to one task without a separate login; the database
read additionally requires matching task, workspace, and session tenants.
Expired links return 410, forged links 403, and missing signing configuration
503. `limit` defaults to 1000 and accepts 1–5000. HTML is escaped, nested tool
credential fields are redacted, and private/no-store, CSP, no-referrer, and
nosniff headers are sent. The HTML response is bounded to 4 MiB. Reads use a
repeatable-read snapshot and a 15-second statement timeout.
The Python page renderer, route, and verifier are removed. The Python URL
builder and transcript helpers remain for legacy Forgejo callers.

Stripe metering migration now has a standard-library wire module in
`billing::meter`. It targets `POST /v1/billing/meter_events` with explicit API
version `2026-11-18.endive`, form encoding, a durable caller-supplied event
identifier, and the same value as the HTTP idempotency key. Its meter value is
cents (the associated Stripe price must be $0.01 per unit); integer micro-cents
are converted to exact four-decimal values, retaining sub-cent usage. Event
names, customer IDs, identifiers, positive quantities, and timestamp windows are
validated. Successful responses must echo the event, identifier, timestamp,
customer, and value. Acceptance acknowledges ingestion, not final invoicing.
There are no internal retries; uncertain results require caller reconciliation.

The `codetether-meter report` command sends through an explicitly configured
local TLS gateway; see the command configuration below. Meter/price setup and
periodic scheduling are deployment responsibilities. Do not assume indefinite
deduplication: Stripe
only guarantees identifier uniqueness for a rolling period of at least 24 hours.

Verified against Stripe's official documentation on 2026-11-23:
- [Create meter event](https://docs.stripe.com/api/billing/meter-event/create)
- [Record usage, including decimal values and asynchronous processing](https://docs.stripe.com/billing/subscriptions/usage-based/recording-usage-api)
- [Removal of legacy UsageRecords APIs](https://docs.stripe.com/changelog/basil/2025-03-31/deprecate-legacy-usage-based-billing)

`postgres::stripe_meter::prepare` now persists one immutable outbox event per
positive, unreported usage record for a metered tenant. Migration 046 gives each
event a stable UUID and freezes its customer, meter name, exact micro-cent value,
and usage timestamp. Repeated preparation skips existing events, even if customer
or meter configuration changes. Records outside the submission timestamp window
are retained for reconciliation. Preparation does not call Stripe or mark usage
reported. `dispatch` submits at most one prepared event through an injected
transport, committing a sending marker before network I/O. A matching Stripe
acknowledgement atomically marks that event accepted and only its usage record
reported. Rejected or uncertain sends require reconciliation and block further
sends for that tenant; a crash leaves the sending marker with the same effect.
There is no automatic replay. The live command uses the configured TLS gateway.

`reconcile_accepted` provides the internal recovery operation for an interrupted
send. A trusted caller must supply the acknowledgement obtained from the
configured Stripe account. The operation checks the tenant, prior send attempt,
and complete frozen payload before atomically accepting the event and updating
`stripe_reported` and `stripe_reported_at`. Repeating that same recovery preserves
the original timestamps and performs no network submission. This does not
provide a public endpoint or authorize untrusted acknowledgement bodies.

Use the native operator command after applying migrations:

```sh
cargo run --manifest-path rust-api/Cargo.toml --bin codetether-meter -- pending TENANT
cargo run --manifest-path rust-api/Cargo.toml --bin codetether-meter -- reconcile-accepted TENANT EVENT /path/to/stripe-ack.json
```

Both commands read `DATABASE_URL` or `A2A_DATABASE_URL` and use the native local
PostgreSQL transport. `pending` prints the oldest 100 unaccepted events for that
tenant as JSON lines. `reconcile-accepted` is a privileged operator action: supply
the successful meter-event response body obtained from the configured Stripe
account, not a fabricated acknowledgement. It reads at most 64 KiB and prints
only the result. It neither contacts Stripe nor enables automatic retries.
Unknown outcomes still need investigation; this command cannot prove acceptance
from an event ID alone. Database credentials determine operator access.

`GET /v1/billing/usage` now runs in Rust. It preserves authenticated self-service
access scoped to the verified user's tenant and the free/pro/enterprise resource
limits. A single SQL snapshot counts stored workers and workspaces plus up to
10,000 stored tasks, matching the legacy dashboard contract. These are stored
resource counts, not invoice-period Stripe usage; inactive workers are included.
Unknown plan names use the free limits. Database failures return 503 instead of
silently presenting zero usage, and caller-supplied tenant query parameters are
rejected. The superseded Python usage route and response model are removed.

The duplicate Python proactive rule and health-check configuration APIs have been
removed. Rust owns rule creation, listing, detail, updates, deletion and run
history, plus health-check creation, listing, detail, updates and deletion.
Native handlers enforce tenant scope and OPA permissions; rule creation validates
workspace and health-check references, event/cron/threshold configuration, and
cron time zones. PostgreSQL integration coverage exercises these HTTP routes,
foreign-tenant denial, pagination, validation, and transaction rollback. Python
proactive status, loop, marketing, and audit endpoints still remain to retire.

The Python perpetual-loop CRUD, iteration-history, and autonomous-decision
listing routes and their model-only tests have now been retired. Rust owns these
seven routes, including tenant-scoped history, pause/resume/stop, configuration
updates, and transactional deletion of iterations while preserving their tasks.
Creating a loop requires an accessible workspace (`workspace_id` or the legacy
`codebase_id` alias) and an accessible persona; unscoped loop creation is rejected.
The existing PostgreSQL HTTP integration suite covers these operations, ownership
checks, stable pagination, payload limits, and rollback on commit failures.
Python's remaining proactive module contains only status and marketing routes.

`GET /v1/proactive/marketing/decisions` now shares the native decision-history
handler with a fixed marketing-source filter and `proactive:read` authorization.
Only the verified tenant's `marketing_automation`, `marketing_orchestrator`, and
`marketing_loop` records are returned, with bounded limit/offset pagination and
stable ordering. Migration 047 fixes the audit source constraint, which previously
rejected those producer names. The duplicate Python route is removed. General
proactive status still needs its live service-health fields migrated before its
Python implementation can be retired.

`GET /v1/proactive/conversions/funnel-state` now reads saved funnel/ad snapshots
in Rust without requiring a running Python tracker. These snapshots are global
marketing data with no tenant ownership column, so this route requires OPA
`admin:access`; normal viewer/operator/editor roles cannot read them. It preserves
the `snapshot` wrapper and empty-state message, orders equal timestamps by ID,
and puts null timestamps last. Oversized state is rejected in SQL before loading
the JSON (1,000,000 combined state bytes), with a 1 MiB response ceiling. Storage
failure returns 503 rather than an empty snapshot. The Python restore method and
route are removed; snapshot creation/forwarding remain to migrate.

`POST /v1/cronjobs/validate-cron` is now native and accepts either the editor's
JSON `{ "expression": "*/5 * * * *", "timezone": "UTC" }` or the legacy query
parameters. Mixing both formats or supplying unknown/duplicate query keys is
rejected. This fixes the former JSON-editor/query-only-handler mismatch. The
stateless endpoint remains public and does not access PostgreSQL or dispatch
jobs. It previews five occurrences using the native five-field cron parser and
system TZif data; common aliases such as `@daily` are supported, and returned
ISO timestamps are UTC. Invalid schedules or zones return `valid: false`.
Six/seven-field extensions are not supported. Input is bounded to 4 KiB, with
100-byte expressions and 50-byte zone names. The Python preview route is removed;
cronjob CRUD and triggering still require migration.

`GET /v1/cronjobs/{job_id}/runs` now uses native PostgreSQL with
`cronjobs:read` authorization. Both the parent job and each returned run must
belong to the verified tenant. The response retains `items`, `total`, `page`, and
`page_size`; equal start times are ordered by ID and null start times sort last.
A single query gives a consistent count/page and rejects pages above 900,000
serialized item bytes before transferring output to Rust. Migration 048 adds
missing history fields from older bootstrap schemas and carries legacy error
text and start timestamps forward without changing UUID or text identifiers.
The Python history route and its response models are removed. Cronjob CRUD and
execution still remain to migrate.

Cronjob listing and detail reads (`GET /v1/cronjobs` and
`GET /v1/cronjobs/{id}`) now run in Rust under `cronjobs:read`. They preserve the
dashboard response fields and list pagination, support enabled-only filtering,
and use stable creation-time/ID ordering. The selected backend follows
`CRON_DRIVER` and `KNATIVE_ENABLED`, as in the legacy read API; it describes
configuration, not verified scheduler health. Stored scheduler metadata is
returned when present, and older schemas without `error_count` read as zero.
Counts and items share one SQL snapshot. Responses are bounded to 900,000
serialized item bytes before transfer. The Python read handlers and list model
are removed; creating, editing, deleting, toggling, and triggering jobs remain
on the migration list.

Native `POST /v1/cronjobs` now supports the configured `app` backend with
`cronjobs:write` authorization. It validates the editor payload, computes the
next occurrence with the native scheduler, verifies any supplied workspace's
tenant ownership, and commits the job before returning its dashboard fields.
Tenant/user/ID fields come from verified identity and server generation, not the
request. Disabled and Knative backends return 503 without a database write until
native cluster reconciliation is wired. A commit acknowledgement failure returns
the generated job ID with `cronjob_create_outcome_unknown` for reconciliation.
Saving a job does not prove the execution scheduler is running. Python creation
is retained for its still-unmigrated Knative reconciliation path; scheduled-job
execution, remaining mutations, and cluster integration are unfinished.

Native app-backed cronjobs now support `PUT /v1/cronjobs/{id}`,
`POST /v1/cronjobs/{id}/toggle`, and `DELETE /v1/cronjobs/{id}`. Mutations lock the
owned job and require the appropriate `cronjobs:write` or `cronjobs:delete`
permission. Configuration validation is shared with creation. Expression or
time-zone changes recompute the next run; unrelated edits and toggles preserve
it. Updated workspace references are checked before commit. Deletion cascades
run history through the existing foreign key; failed commits roll back both.
Commit uncertainty includes the job ID for reconciliation. Disabled and Knative
configurations remain unavailable through these native mutations pending
cluster integration; the Python mutation handlers are retained for that gap.

`postgres::cronjob_dispatch` now composes scheduled/manual task dispatch in one
transaction under a fresh workspace write grant. It locks the owned cronjob,
rechecks enabled/due state for scheduled calls, validates template workspace
scope, replaces forged identity metadata, and commits the task, dispatch run,
run count and next occurrence together. Worker publication occurs only after
commit. The run's legacy `completed` state records successful dispatch, not task
completion. Manual calls may dispatch a disabled job, matching the prior behavior.
Duplicate run identifiers cannot leave an extra task behind. Uncertain commits
require reconciliation using the caller-allocated run/task IDs. This is the
internal dispatch core; HTTP triggers, scheduler lifecycle, and their current
identity/policy checks still need wiring before retiring Python execution.

Manual `POST /v1/cronjobs/{id}/trigger` now uses the native transactional
dispatcher. It requires `cronjobs:write`, task/automation write permissions,
and access to the template workspace. The authenticated triggering user supplies
task attribution and quota checks; template identity fields cannot override it.
The tenant spending guard runs before dispatch. Disabled jobs can be triggered
manually. Successful responses include task/run IDs, routing, next occurrence,
and `notification_failed` when post-commit delivery fails; delivery failure does
not erase the committed task. Templates without a workspace return 422.
The Python manual trigger handler is removed. Internal scheduler triggers and
background scheduling still require migration.

Scheduled cronjob discovery now has a native bounded keyset scan. It selects
only enabled, due jobs in the granted tenant/workspace, then rechecks each job
under the dispatch transaction's lock. Pages accept 1–100 jobs and return a
continuation cursor, dispatch/skip counts, failures, and publication failures.
An uncertain commit stops the page and retains the job/run/task IDs for
reconciliation. `Runtime::evaluate_cronjob_page` adds fresh cron/task/workspace
authorization, tenant budget admission, and worker/event publication. This is a
callable control-plane operation; background polling and internal scheduler
HTTP authentication are not wired yet. The Python scheduler remains until those
execution paths are replaced.

`Runtime::start_cronjob_worker` now owns the cronjob polling thread for a
workspace. Each tick processes a bounded page with live identity, tenant pinning,
OPA, workspace, and spending checks. A sweep keeps the same cutoff timestamp
across pages. Status exposes dispatch/failure counts and the continuation cursor;
uncertain commits halt polling with the attempt IDs retained. Duplicate starts
are rejected, and stop/runtime shutdown wake the poll interval and join the
thread. This lifecycle API still needs application startup configuration before
it replaces the Python scheduler in deployed processes.

To start the stored cronjob scheduler with the API, configure:

```sh
export CRON_DRIVER=app
export CODETETHER_CRONJOB_WORKSPACES=workspace-id
export CODETETHER_SERVICE_TOKEN_FILE=/absolute/path/to/service-token
```

`CODETETHER_CRONJOB_WORKSPACES` accepts up to 64 unique comma-separated IDs.
Startup validates the service identity and its cron/task/workspace permissions
before opening the listener. Each workspace gets a 30-second poller with pages
of at most 100 jobs. The token file is reloaded and verified on every page;
expiry or revocation halts the worker. This setting schedules stored `cronjobs`,
while `CODETETHER_CRON_WORKSPACES` schedules cron-triggered `agent_rules`; they
can be configured together. Knative and disabled backends reject native cronjob
polling at startup. Jobs outside the configured workspaces are not polled.
Python app-mode polling, task dispatch, and schedule calculation are removed.
The remaining Python scheduler only reconciles Knative resources; that path
and the internal trigger endpoint still require migration.

`cron::cluster_http::LocalCluster` implements the CronJob reconciliation
transport against an explicitly configured loopback Kubernetes API gateway.
It uses stable `batch/v1` paths, JSON merge patches, and background-propagation
deletes. Constructor-supplied namespace grants and body/path checks prevent
cross-namespace or mismatched-resource writes. Authentication is supplied through
the existing local HTTP client; no ambient kubeconfig is loaded. Transport errors
and server errors on writes report an uncertain outcome and are not retried.
The adapter is available for wiring but is not started by API configuration yet.
Its upstream TLS/authenticated gateway, durable scheduler metadata, and internal
trigger integration remain unfinished.

API contract: [Kubernetes CronJob reference](https://kubernetes.io/docs/reference/kubernetes-api/batch/cron-job-v1/).

`postgres::cronjob_reconcile` joins authorized CronJob reconciliation to durable
scheduler metadata. It checks `cronjobs:write`, locks the tenant-owned job and
reads the tenant namespace configuration, then records namespace, deterministic
resource name, and sync time only after cluster acknowledgement. Migration 049
adds these metadata columns to older databases. A namespace/resource-name change
is rejected pending explicit cleanup of the old resource. Cluster write
uncertainty or a database failure after cluster success returns `OutcomeUnknown`;
callers must reconcile that resource instead of assuming the cluster rolled back.
The operation is available to the control plane; automatic Knative reconciliation
and public endpoint wiring are still pending.

`postgres::cronjob_reconcile::reconcile_page` scans up to 100 stored jobs at a
time using tenant-scoped keyset pagination. Disabled jobs are included so their
cluster resources can be suspended. Each reconciliation rechecks live identity,
OPA permissions, and job ownership; identity cannot change tenants mid-page.
Reports retain acknowledged results, per-job conflicts, and the continuation
cursor. Loss of authorization, unavailable dependencies, or uncertain writes
halt the page without a continuation cursor, retaining the affected job ID for
operator reconciliation. Automatic polling/startup wiring remains pending.

`Runtime::start_cron_reconcile_worker` owns a tenant's periodic cluster
reconciliation. The supplied cluster adapter and cron configuration stay with
the worker, which reauthorizes the pinned tenant before every page. Duplicate
starts are rejected. Status includes reconciliation/failure counts, cursor,
halt reason, and the affected job ID when a page halts. Stop and runtime shutdown
wake the polling interval and join the thread. This completes the lifecycle API;
executable configuration of the cluster gateway is still pending.

To enable tenant-scoped Knative reconciliation at API startup:

```sh
export CRON_DRIVER=knative KNATIVE_ENABLED=true
export CODETETHER_CRON_RECONCILE_ENABLED=true
export CODETETHER_SERVICE_TOKEN_FILE=/absolute/path/to/service-token
export CODETETHER_KUBE_GATEWAY_ADDR=127.0.0.1:8444
export CODETETHER_KUBE_GATEWAY_NAMESPACES=default
# Supply CODETETHER_KUBE_GATEWAY_TOKEN and CRON_INTERNAL_TOKEN securely.
export CRON_TRIGGER_BASE_URL=http://your-internal-trigger-service:8000
```

The configured local gateway must authenticate and verify TLS to Kubernetes.
Its namespace allowlist accepts up to 64 unique comma-separated names; normal
cron tenant/default namespace selection still applies inside that boundary.
The reconciler checks the service token on each page and polls every 30 seconds.
Gateway credentials are loaded at startup. Invalid settings or denied service
identity fail startup; later gateway errors halt the worker. Internal trigger
requests still require the Python endpoint pending its migration. This does not
configure or deploy a gateway, nor verify a live cluster's TLS setup.

The Python `cron_scheduler.py` and its server startup/shutdown hooks are now
removed. Configure scheduling in the Rust API explicitly using the app or
Knative settings above. Python still owns the internal trigger handler and
Knative create/update/delete paths until their replacements are complete.

The internal scheduler trigger `POST /v1/cronjobs/internal/{id}/trigger` now
uses the native authenticated dispatch path. It requires a verified bearer
identity with cron/task/workspace permissions, applies tenant spending checks,
and dispatches only enabled, due jobs. Concurrent or repeated triggers recheck
the next occurrence under the job lock; skipped triggers return 409.

Generated Kubernetes CronJobs now send `Authorization: Bearer` using
`CRON_INTERNAL_TOKEN`. That value must be a valid signed access token for the
job's tenant, not an arbitrary shared secret. The old `X-Cron-Signature` header
alone grants no access. Point `CRON_TRIGGER_BASE_URL` at the native API's trusted
transport, and rotate/reconcile the generated job credential before it expires.
The background reconciler's file-based identity and the trigger token are
separate credentials; changing one does not rotate the other.

The Python internal trigger handler and its cron dispatch helper are removed.
Python cron API code now remains only for Knative CRUD reconciliation paths.

Native cronjob creation, edits, and toggles now accept the Knative backend.
Successful responses confirm database persistence of the desired configuration;
the tenant's configured reconciliation worker applies it to Kubernetes
asynchronously. Edits clear `scheduler_last_synced_at` while retaining the
resource identity, so an old successful sync does not imply the new settings
are applied. A configured, authorized reconciler is required for cluster changes.
Native Knative deletion remains unavailable pending durable cluster cleanup.

Python cronjob creation, update, toggle, and their request/response models are
removed. The remaining Python cron API contains only deletion.

Knative cronjob deletion now records a durable cleanup request (migration 050).
`DELETE /v1/cronjobs/{id}` returns 202 with `cleanup_pending=true`, disables the
job, and removes it from normal reads/history. Repeated deletes remain safe;
edits and manual/internal dispatch cannot revive it. Jobs with recorded cluster
resources also use this cleanup path if the selected backend later changes.
The tenant reconciler requires `cronjobs:delete`, deletes the cluster resource,
and only then removes the job and cascading run history. Missing cluster objects
are accepted. Cluster uncertainty or database commit failure retains the cleanup
request and halts reconciliation; operators must resolve the outcome before
resuming. Existing scheduled task rows are not canceled by deleting the schedule.

The Python cron API and Knative cron module are removed, along with their router
mount. Cron management, triggering, polling, and cluster reconciliation now live
in the Rust API. Other Python application features remain under migration.

The proactive status response now combines tenant-scoped database counts with
native worker liveness. Rule, health, and perpetual-loop `running` flags inspect
owned thread handles; workspace workers are filtered through current database
tenant ownership. A row that says a loop is running does not by itself mark its
worker thread running. Marketing automation, conversion tracking, and marketing
orchestration report `available=false` with `native_service_not_started` until
those native services are wired. This describes the local Rust process, not
other replicas or remaining Python processes.

The legacy Python `/v1/proactive/status` handler is removed.

Python cron-triggered rule polling and its cron/time-zone calculator are now
removed from `rule_engine.py`. Configure `CODETETHER_CRON_WORKSPACES` and the
service-token file on the Rust API to run those rules. The remaining Python
rule engine only enables event and threshold callbacks; its start method no
longer creates a polling task. Broker event ingestion and Python health callback
retirement remain outstanding migration work.

The Python health monitor now polls only HTTP and database-query checks.
Its task-queue probe and placeholder metric probe are removed; the Rust health
worker owns task-queue and task-metric checks and their threshold-rule pipeline.
Use `CODETETHER_HEALTH_WORKSPACES` with the service-token file and configured
Redis event transport to start that native pipeline. HTTP and arbitrary-query
health checks still require migration before the Python monitor can be deleted.

`GET /v1/proactive/conversions/stats` now reads stored conversion analytics in
Rust. Because `conversion_events` has no tenant column, this global report
requires OPA `admin:access`. It accepts one `days` parameter (1–365, default 30),
returns stable per-type counts/value/forwarding totals, and bounds serialized
group data to 900,000 bytes before transfer. Database failures return 503 rather
than empty statistics. `stats_available=true` identifies the working read path;
`running=false` and `enabled=false` do not claim a native conversion tracker is
running. Event recording, forwarding, and retries still require migration.

The Python conversion-statistics endpoint and query method are removed.

`postgres::conversion_record` provides internal conversion persistence with exact
integer cents (including explicit zero), legacy default values, bounded fields,
and false forwarding flags. It confirms COMMIT before returning success. Callers
supply a stable event ID: duplicates fail, and an uncertain commit requires
inspection by ID before retrying or forwarding. Order IDs are not unique. This
primitive is not a public ingestion endpoint; the existing global table has no
tenant isolation. Python tracking hooks and forwarding remain until their native
callers and transport are connected and verified.

`postgres::conversion_delivery` forwards stored conversions through an explicitly
configured loopback `LocalClient`. It translates signup/subscription names and
variant maps to the existing FunnelBrain contract, puts Google's `action: track`
in the request body, and uses the stable conversion ID as the fallback order ID.
Unsupported event/target combinations and Google events without email are skipped.
A 200 response alone is insufficient: acknowledgement must confirm success, and
Google must confirm one uploaded conversion. Malformed responses, upstream errors,
and partial results are uncertain, not successful deliveries.

Migration 051 adds per-event, per-target delivery state. The sender commits a
`sending` marker before network I/O; confirmed success updates the forwarding flag
and delivery record atomically. Repeated calls do not resend delivered, rejected,
uncertain, or interrupted attempts. Operators must reconcile interrupted/uncertain
attempts before any retry: these web endpoints do not provide transactional
exactly-once delivery. This internal primitive is not yet a scheduled worker or a
public route, and no production marketing gateway is configured by this change.

`POST /v1/proactive/conversions/retry` now runs in Rust under OPA `admin:access`
because conversion storage is global. Configure `CODETETHER_MARKETING_GATEWAY_ADDR`
as an explicit nonzero loopback socket address and
`CODETETHER_MARKETING_GATEWAY_TOKEN` as the gateway bearer credential. The gateway
must authenticate the destination and provide TLS upstream when required. Missing
or invalid configuration returns 503; requests accept no body or query parameters.
Each call selects at most 50 eligible events from the preceding seven days, skips
already attempted destinations, and stops on uncertain delivery or storage failure.
The response preserves `retried` and adds destination counts plus `halted` with the
event ID, target and reason, or null. Rejected/uncertain attempts require operator
reconciliation, not automatic retry. Python's retry route and implementation have
been removed; its direct event hooks remain pending migration. Do not run those
legacy hooks against the same events being processed by the native retry route.

`postgres::funnel_snapshot` fetches `/api/optimization/report` through an explicit
local client and persists its `funnelBrain` and `adBrain` objects. These are
performance reports, not complete optimizer exports suitable for state recovery.
Missing objects, malformed JSON, non-200 responses, and reports larger than
400,000 bytes fail explicitly. The caller supplies a stable snapshot ID and
trusted timestamp. Insert and retention share a transaction and serialize writers;
the newest 100 snapshots survive, ordered by timestamp then ID, with null
timestamps last. A failed commit is reported as uncertain rather than success.
The Python periodic snapshot loop has been removed; native startup configuration is described below.

`Runtime::start_funnel_worker` owns one global snapshot poller, using a live
identity verifier and OPA `admin:access` before each fetch and again before each
write. Fetch failures are counted and retried on the next interval; authorization
failure or uncertain COMMIT stops the poller. Status retains the last saved ID and
any uncertain snapshot ID for inspection. Shutdown interrupts both the initial
delay and interval, then joins an in-flight operation. The fetch callback must
return promptly; the local HTTP client provides bounded requests. Executable startup can enable this lifecycle with the configuration below.


Set `CODETETHER_FUNNEL_SNAPSHOTS_ENABLED=true` to start the native snapshot worker.
It requires an absolute `CODETETHER_SERVICE_TOKEN_FILE` containing a valid signed
service JWT with OPA `admin:access`, plus `CODETETHER_MARKETING_GATEWAY_ADDR` and
`CODETETHER_MARKETING_GATEWAY_TOKEN` for the explicit loopback HTTP gateway.
`FUNNEL_PERSIST_INTERVAL_SECONDS` defaults to 900 (allowed 1..86400);
`CODETETHER_FUNNEL_INITIAL_DELAY_SECONDS` defaults to 60 (allowed 0..86400).
Invalid settings or unauthorized credentials fail startup. Expiration/revocation
halts the worker; its next fetch requires restarting it with valid credentials.
The executable fixture verifies fetching, durable storage, token expiration,
invalid/viewer credentials and invalid configuration using local test services.
A production marketing gateway and remote TLS are not provisioned by this change.
Python retains conversion hooks. The old snapshot loop, direct snapshot method
and marketing orchestrator have been deleted.

`GET /v1/proactive/orchestrator/playbooks` now serves the built-in playbook catalog
from Rust under `proactive:read`; the Python discovery endpoint is removed. The
catalog preserves the three existing definitions, descriptions, conditions and
public response shape. The native `marketing` module also defines their typed
actions and sequential execution: rejected steps skip dependent steps, while
`always` steps still run; uncertain outcomes halt all later steps without retries.
The executor is responsible for live authorization, durable admission/audit and
budget controls. The native manual-run endpoint and trusted event dispatcher
connect those controls.

`postgres::playbook_admission` requires OPA `admin:access` for global marketing
runs. Migration 052 stores run admissions and a per-playbook UTC-day counter.
The default three-run daily cap is reserved atomically with the run and its
`playbook_started` audit record, before external actions. Concurrent callers share
the same cap across tenants and processes. Duplicate run IDs fail without taking
another slot; uncertain commits retain the caller's ID for reconciliation.
Admitted/interrupted runs consume capacity, so restarts cannot reset the cap.
The native manual-run endpoint reserves admission before executing any step.

`marketing::http::Actions` implements the existing report, Google Ads sync and
video-launch HTTP contracts through an explicit loopback client. It sends the
configured internal API key on writes, independently of the gateway bearer, and
rejects invalid header values before connecting. Budgets come from trusted
configuration; video requests retain the existing $25 cap. Report responses must
contain both report objects. Sync acknowledgements must match the requested mode,
confirm optimization and contain no per-decision errors. Video acknowledgement
must identify a completed pipeline, YouTube video and Google campaign. Pending,
partial, malformed or failed mutation responses are uncertain and are not retried.
The native manual-run endpoint wraps these adapters with durable step records,
live authorization and atomic final run completion.

`postgres::playbook_execution::run` claims an admitted run once for its original
actor. It rechecks that actor's current global administrator access before every
action, commits a durable step attempt before adapter invocation, then commits
the outcome. Migration 053 stores these step records. Revocation, ambiguous
adapter results or failed step-completion persistence halt subsequent actions.
Running/finished runs cannot be replayed through this entry point. Final results
and completion audit records commit atomically; uncertain final commits leave the
run ID available for reconciliation. Step output is bounded to 200,000 bytes.
The native manual-run endpoint supplies the HTTP and snapshot adapters. Explicit
credentials and gateway configuration are required to enable external actions.


`POST /v1/proactive/orchestrator/run/{playbook}` now uses the native admission,
step runner and local action adapters; the Python manual-run endpoint is removed.
It requires a verified administrator, accepts no body or query parameters, and
uses the fixed manual trigger context. Configure `CODETETHER_MARKETING_GATEWAY_ADDR`,
`CODETETHER_MARKETING_GATEWAY_TOKEN`, and `GOOGLE_ADS_INTERNAL_API_KEY` explicitly.
`MARKETING_DAILY_BUDGET_DOLLARS` defaults to 50 and must be a positive integer;
video actions cap it at 25. `MARKETING_ORCHESTRATOR_ENABLED=false` disables runs
with 503; missing/invalid executor configuration also fails before admission.
Requests use a bounded 300-second local HTTP client for long video operations.

The response retains legacy run fields and adds `halted` for uncertain results.
Daily-cap rejection returns a skipped gate without external calls. Uncertain
storage errors return 503 with `run_id` for inspection, not an automatic retry.
The direct snapshot action persists a report under a stable run/step snapshot ID.
Local integration fixtures exercise the full conversion-spike sequence and daily
cap; no production advertising or video services were invoked. Event ingress must
call the trusted native dispatcher described below.


`GET /v1/proactive/orchestrator/status` now reads native durable runs and UTC-day
admission counters under OPA `admin:access`. It preserves `total_executions`,
`executions_today` and `last_execution`, adding the saved run status and an
`unfinished_runs` count for admitted, running or uncertain records. Counts include
admissions, not just successful completions. `running:false` with
`execution_mode:request` describes the native execution model; a stored running
record does not prove that a worker is alive. `enabled` reflects the feature flag,
not gateway connectivity. Oversized results fail with 413, database failures with
503. The Python status endpoint and process-local health summary are removed.


`postgres::playbook_events::dispatch` preserves the legacy event mapping:
`marketing.roas_low` selects recovery, `marketing.creative_stale` selects creative
refresh, and positive finite numeric `value_dollars` on `conversion.*` selects
conversion-spike handling. It requires a verified administrator independently of
payload claims. A stable source/event-ID pair produces a deterministic run ID;
repeated admitted events return duplicate without repeating actions. Reserved
`__event` provenance in the trigger is set by the dispatcher. Disabled/unknown
signals do not invoke the executor; daily caps and step authorization still apply.
Errors retain the run ID when available for reconciliation.

The Python event handler had no production callers (only tests). This migration
provides a native trusted ingress function, not an implicitly trusted Redis
subscriber: existing broker messages do not authenticate publishers or supply a
stable event ID. The Python orchestrator, startup hooks, and its last direct
snapshot helper are now removed. An authenticated event producer still needs to
be connected to the native dispatcher for automatic event-driven marketing.

`postgres::user_subscription` implements consumer subscription webhook storage.
It accepts only already verified subscription-created/updated/deleted events and
atomically records the Stripe receipt, applies the existing price-to-tier mapping
and usage reset function, and stores the subscription conversion. Duplicate event
IDs do not reapply changes. Unknown customers leave no receipt, allowing retry
after account linking. Multiple users sharing a customer ID are rejected.
Deletion clears subscription/price state and creates no conversion. Forwarding
waits for a committed conversion rather than running within the billing write.

The parser preserves first-item price selection, reads item-level billing periods
introduced by [Stripe's Basil change](https://docs.stripe.com/changelog/basil/2025-03-31/deprecate-subscription-current-period-start-and-end),
and falls back to legacy subscription-level periods. This is an internal storage
primitive called by the authenticated inbox worker below. Signature verification,
checkout retrieval, and producer wiring now run in Rust. Subscription snapshots
are applied in processing order; reconciliation of out-of-order Stripe events
remains a limitation.

`identity::stripe::Verifier` authenticates raw webhook bytes using Stripe's v1
HMAC-SHA-256 scheme, trusted endpoint secrets (including rotation), and a
five-minute timestamp window. It accepts multiple v1 signatures and ignores
unsigned metadata; duplicate timestamps, tampered bodies, and stale signatures
are rejected. Inputs and secret counts are bounded. See
[Stripe's verification contract](https://docs.stripe.com/webhooks#verify-manually).
Signature freshness alone does not provide event ordering or durable
deduplication; the inbox below provides durable receipt deduplication and the
subscription transaction separately deduplicates its billing effects.

The native `POST /v1/webhooks/stripe` route now verifies signatures before JSON
parsing and commits snapshot events to `stripe_webhook_inbox` before returning
200. Migration 054 keeps authenticated receipt separate from the legacy
`stripe_events` processing receipt. Retries with identical JSON return success;
reuse of an event ID with different JSON returns 409. Unconfirmed commits return
503 so Stripe can retry. Duplicate signature headers and malformed or thin event
envelopes are rejected. No Keycloak bearer credential is required on this route;
the endpoint secret authenticates it.

**Inbox collection and background processing are disabled by default.**
`CODETETHER_STRIPE_INBOX_ENABLED=true` enables collection. Configure
`STRIPE_WEBHOOK_SECRET` and optionally `STRIPE_WEBHOOK_PREVIOUS_SECRET` for
rotation. A 200 means durable receipt, not completed billing changes. The worker
configuration below enables tenant, user, invoice, and checkout processing.
Secrets must be supplied by the deployment;
this route does not fetch them from Vault. The Python billing webhook is removed;
deployments must route this endpoint to the native listener.

`postgres::stripe_processing::process_user` processes the user-billing stage of
an authenticated inbox event. It locks the inbox row, applies subscription and
conversion changes through the existing transaction, and records
`user_processed_at` (migration 055) in the same commit. A crash or failed commit
cannot leave a completed user stage without its billing effects. Competing
consumers serialize on the inbox row and completed stages do not run again.
Unknown customers leave the stage and receipt unchanged so account linking can
be followed by a retry. Missing events and non-subscription events are explicit
outcomes. This is an internal entry point, not an unauthenticated processing API.
This stage leaves overall finalization to the dispatcher. Subscription event
ordering and live gateway deployment verification remain cutover concerns.

`postgres::tenant_subscription::process` handles the tenant stage of stored
subscription-created, updated, and deleted events. It preserves the Python
price-to-plan mapping, free-plan downgrade rules, and subscription linkage
behavior. Tenant changes and `tenant_processed_at` commit together; missing
customers remain retryable and ambiguous customer ownership is rejected.
Migration 056 adds this stage marker and `stripe_instance_actions`. When scaling
is enabled, subscription updates record a scale or suspend action atomically
with the tenant change. The worker executes these through the guarded instance
runner below. Completing the tenant stage does not complete user billing or
the overall event.

The tenant stage also handles subscription checkout completion: it resolves the
signed session's client reference first, falls back to the linked customer,
and commits customer/subscription linkage with its stage marker. It leaves the
tenant plan and the user stage unchanged. Non-subscription checkout modes finish
the tenant stage without changing billing data.

`postgres::stripe_invoice::process` replaces the effects of the legacy
`invoice.paid` and `invoice.payment_failed` logging handlers with durable invoice
receipts (migration 057). It records the invoice/customer, optional tenant,
integer amount, currency, and attempt count, and completes the inbox event in
the same transaction. Unknown customers can still be recorded. Neither invoice
handler changes the plan or charges a customer. Delivery notifications were not
implemented by the Python handlers and are not added here.

`postgres::user_checkout::process` performs user checkout synchronization from
an authenticated inbox event. The trusted lookup runs without database locks;
its subscription and customer IDs must match the checkout. The processor then
locks and rechecks the inbox payload, resolves the user by reference, customer,
or email, and commits the customer link, tier/usage update, conversion receipt,
and user-stage marker together. An existing different customer link is rejected.
Lookup and transaction failures leave the event retryable. Completed stages skip
lookup entirely. This still does not mark tenant processing complete.

The lookup adapter uses Stripe's standard
[`GET /v1/subscriptions/{id}`](https://docs.stripe.com/api/subscriptions/retrieve)
over an explicitly configured loopback gateway, checks the response ID/type,
and rejects redirects and non-200 responses. The deployment must authenticate
upstream TLS and supply Stripe credentials and the API version (the current
Stripe example uses `2026-11-18.endive`). Live Stripe gateway deployment has not
been verified by the local fixture tests.

`postgres::stripe_dispatch::process` dispatches authenticated inbox events to
subscription, checkout, and invoice processors. It resumes completed stages
without repeating their billing effects. Finalization checks current ownership:
a user-only or tenant-only event can finish when the other owner is absent;
an event with no linked owner stays pending. Instance actions must finish before
subscription finalization. Unsupported event types are recorded as ignored.
Migration 058 stores the completion outcome and applied-owner flags. A failure
of the final completion commit leaves earlier stage receipts intact for retry.
An owner linked only after overall completion does not replay an old event.
The periodic billing worker invokes this service entry point.

`instance_scaling` provides the native Kubernetes deployment adapter for instance
scale/suspend actions. It preserves free/pro/agency/enterprise CPU, memory, and
replica settings from Python. It lists bounded `apps/v1` pages before mutation,
validates namespace and deployment names, and sends resourceVersion-conditional
[strategic merge patches](https://kubernetes.io/docs/tasks/manage-kubernetes-objects/update-api-object-kubectl-patch/)
so the `a2a-server` resource update preserves images and sidecars. Scaling rejects
deployments without that container. Suspension sets replicas to zero; a missing
namespace is already suspended. Responses must confirm object identity and the
requested settings. Partial failures remain errors and may be reconciled by
re-listing current state; this is desired-state reconciliation, not an exactly-once
remote operation. The gateway must authenticate Kubernetes TLS and credentials.
The billing action runner below connects this adapter to the queue.

`postgres::stripe_instance::run` connects durable billing instance actions to
that adapter. It requires live global admin authorization, claims actions in
per-tenant queue order, and checks the tenant's current namespace and plan.
Stale actions finish as superseded without network requests. A running claim is
committed before Kubernetes calls. Authorization, claim state, namespace, and
plan are checked again before every request. Completion is recorded only after
the adapter confirms all requested changes and the target still matches.
Migration 059 records attempt times and distinguishes running, unknown, and
completed actions. Crashes, partial writes, and unconfirmed completion commits
block automatic replay and subsequent actions for that tenant; reconciliation
is required. An already sent Kubernetes request cannot be revoked by a later
policy or ownership change. This is not distributed exactly-once execution.
The periodic billing worker invokes this runner for pending instance actions.

`Runtime::start_billing_worker` owns automatic inbox consumption and joins the
worker during runtime shutdown. Configure its interval, initial delay, batch size
(1–100), scaling flag, trusted Stripe lookup client, and optional Kubernetes
client. Scaling requires the Kubernetes client. The worker uses live global
admin authorization before scanning and between processing stages; checkout
lookup also checks authorization after the response. It dispatches pending
instance actions and retries event finalization after confirmed action completion.
Keyset pagination rotates through pending events so an unlinked customer does
not starve later events. Revocation and uncertain outcomes halt the worker and
are visible through `billing_status`; transient processing errors are counted.
Polling waits are interruptible, and shutdown joins any bounded in-flight work.
Executable startup enables the worker only when explicitly configured below.


To enable processing at native executable startup:

| Variable | Meaning / default |
| --- | --- |
| `CODETETHER_BILLING_WORKER_ENABLED` | `true` to start; defaults to `false` |
| `CODETETHER_SERVICE_TOKEN_FILE` | Absolute path to a live Keycloak service JWT with global admin permission |
| `CODETETHER_STRIPE_GATEWAY_ADDR` | Explicit nonzero loopback socket address |
| `CODETETHER_STRIPE_GATEWAY_TOKEN` | Bearer credential for that gateway |
| `CODETETHER_BILLING_INTERVAL_SECONDS` | Poll interval, 1–86400; default 5 |
| `CODETETHER_BILLING_INITIAL_DELAY_SECONDS` | Initial delay, 0–86400; default 0 |
| `CODETETHER_BILLING_BATCH_SIZE` | Events per page, 1–100; default 25 |
| `CODETETHER_BILLING_CONVERSIONS_ENABLED` | Forward stored conversions; defaults to `true` when the billing worker is enabled |
| `CODETETHER_MARKETING_GATEWAY_ADDR` | Nonzero loopback address, required when conversion forwarding is enabled |
| `CODETETHER_MARKETING_GATEWAY_TOKEN` | Marketing gateway bearer, required when conversion forwarding is enabled |
| `CODETETHER_BILLING_SCALING_ENABLED` | `true` to execute instance scaling; defaults to `false` |
| `CODETETHER_KUBE_GATEWAY_ADDR` | Nonzero loopback socket address, required when scaling is enabled |
| `CODETETHER_KUBE_GATEWAY_TOKEN` | Kubernetes gateway bearer, required when scaling is enabled |

Boolean flags accept exactly `true` or `false`. Invalid configuration or a service
identity that cannot obtain global admin authorization fails startup before the
listener opens. The service token is reread and verified during processing;
expiry/revocation stops the worker. The gateways must handle authenticated upstream
TLS, upstream credentials, and Stripe API versioning. These are not public proxy
addresses. Collection may be enabled independently of processing, and processing
may drain previously collected events while collection is disabled.


The billing worker also runs a bounded conversion-delivery pass through
`postgres::conversion_forward`. It considers the same last-seven-day eligible
records as the manual retry endpoint, checks live authorization before claims
and immediately before sends, and uses durable per-target delivery receipts.
Already attempted deliveries are not resent automatically. Unknown outcomes halt
the worker and expose the conversion ID through `conversion_halted`;
`conversions_delivered` reports acknowledged deliveries. Forwarding can be disabled
independently of inbox processing. The superseded Python webhook router, user
webhook handlers, conversion tracker, and their startup hooks are removed. Route
`/v1/webhooks/stripe` to the native listener and enable its inbox and billing worker.
Tenant billing endpoints still reside in Python; user checkout creation and
the user billing portal now run in Rust.
`CONVERSION_TRACKING_ENABLED=false` retains the legacy opt-out: automatic billing
conversion recording and the worker conversion pass are disabled. The newer
`CODETETHER_BILLING_CONVERSIONS_ENABLED=false` disables only the worker pass.

`rule_dispatch::dispatch_event_once` adds durable source/event/rule identity for
trusted event producers (migration 060). The source must be authenticated by
the caller; payload fields do not establish identity or tenant ownership. A
receipt commits atomically with task creation, rule-run records, and audit data.
Disabled, filtered, cooldown, and quota skips are also consumed once. Repeated
deliveries do not publish another task, even with zero rule cooldown. A failed
commit rolls back both the receipt and effects. The receipt path checks the
rule's workspace against the live authorized binding before recording a skip.
The billing worker now discovers stored conversions from the last seven days and
invokes this entry point. Only rules belonging to the converted user's current
recorded tenant are eligible, and each rule's workspace must belong to that tenant.
Conversion and user ownership stay read-locked through dispatch. A live global
admin service identity is required; ordinary user workspace grants are unchanged.
The scan uses bounded keyset pages so a failed rule does not starve later events.
Event receipts suppress replay, including after a task publication failure. This
pass runs when `CODETETHER_BILLING_CONVERSIONS_ENABLED` is enabled. Numeric rule
filters use the existing Python-compatible predicates (`29` matches `29.00`).

`billing::stripe_sessions` implements the remaining customer, hosted subscription
checkout, and billing portal wire operations without a Stripe SDK. It sends
form-encoded requests on Stripe's standard v1 paths through `LocalClient`, with
an explicit stable `Idempotency-Key` on every creation request. The configured
Stripe gateway supplies upstream TLS, credentials, and API versioning. The wire
contract was checked against the official
[customer](https://docs.stripe.com/api/customers/create),
[checkout](https://docs.stripe.com/api/checkout/sessions/create), and
[portal](https://docs.stripe.com/api/customer_portal/sessions/create) references
(current examples use `2026-11-18.endive`).

Responses must match the requested customer/user and object type before their
IDs or session URLs are accepted. Malformed successes, redirects, network errors,
and server errors return an unknown outcome; the adapter never automatically
retries. Callers must retain the operation key and exact parameters. Stripe v1
[key retention](https://docs.stripe.com/api/idempotent_requests) is finite, so a
stable key alone does not justify replaying an old uncertain operation. Hosted
session URLs are sensitive and have no `Debug` implementation.

This is the transport layer only: authenticated user routes, durable creation
claims, customer-link persistence, and deployment-specific return-URL allowlists
still need to be wired before removing Python checkout/portal creation.

`postgres::stripe_creation` adds the durable creation ledger (migration 061).
The caller supplies a stable operation ID, authenticated user/tenant, operation
kind, exact request snapshot, and expected customer. Claims commit before remote
creation; concurrent claims serialize on the user row. Reusing an operation ID
with different parameters is a conflict. Customer creation permits only one
ledger entry per user, including uncertain attempts.

Completing customer creation commits its result and the user's customer link
in one transaction. Completed session results are reusable only while tenant
ownership and the customer link still match. Running, unknown, and rejected
attempts never authorize another send. An uncertain remote outcome requires
explicit reconciliation; generating another customer-operation ID cannot bypass
that restriction. Session creation claims should retain the same ID across client
retries. This internal storage API expects authenticated route code to perform
policy checks and the Stripe adapter to validate remote responses. Those route
and adapter connections remain to be implemented.

`postgres::billing_portal::create` now connects the session adapter and durable
ledger for authenticated user billing. It resolves the active user's customer
from PostgreSQL, requires an exact configured return origin, and checks live
identity and OPA authorization before claiming, before sending, and before
persisting a returned session. The `authz.self_billing` policy allows an owner to
manage their own subscription; it grants no access to another user's billing.
API-key scope and provenance checks still apply. Ordinary workload identities
receive no self-service grant. Cached results are returned only if the operation,
owner, tenant, request, and customer still match.

The PostgreSQL integration fixture covers a viewer's own billing, durable claim
visibility before sending, duplicate suppression, invalid origins, uncertain
responses, identity revocation, and customer replacement during the remote call.
The service is registered at `POST /v1/users/billing/portal`; the superseded
Python user-portal route and helper have been removed. The separate tenant portal
at `/v1/billing/portal` remains in Python.


Enable the native user billing portal with `CODETETHER_BILLING_PORTAL_ENABLED=true`,
`CODETETHER_STRIPE_GATEWAY_ADDR`, `CODETETHER_STRIPE_GATEWAY_TOKEN`, and
`CODETETHER_BILLING_RETURN_ORIGINS` (comma-separated exact origins, without trailing
slashes or paths). The gateway must be an explicit nonzero loopback address.
The portal is independent of the background billing worker. Invalid enabled
configuration fails startup; a disabled portal returns 503 after authentication.
For LAN development an origin can be `https://192.168.50.101:3004`.

The request remains `{"return_url":"https://app.example/account"}` and the response
remains `{"portal_url":"https://billing.stripe.com/..."}`. Clients should send a
fresh UUID in `Idempotency-Key` for each intended session and reuse that key when
retrying the same request. Without a key, the server generates one for compatibility;
it cannot deduplicate a retry that omits the original key. The response includes
the operation key and uses `Cache-Control: no-store`. Conflicting or previously
uncertain operations return 409; unknown remote outcomes return 503. Never log
returned session URLs.

`postgres::billing_checkout::create` now orchestrates consumer subscription
checkout through the native Stripe adapter and creation ledger. It accepts the
existing `pro` and `agency` tiers, resolves active prices from `stripe_price_map`,
and checks both redirect URLs against configured origins. When several prices
are active for a tier, selection is deterministic by price ID; operators should
configure one intended checkout price per tier.

A missing customer is created under a stable per-user operation ID and linked
atomically with the completed operation before checkout creation begins. Unknown
customer outcomes block even a request using a new checkout key. Every remote
stage rechecks live authorization and user/customer state. Completed checkout
requests return their stored result; mismatched parameters conflict. The
PostgreSQL fixture verifies customer linkage before checkout, replay suppression,
unknown outcomes, and revocation after remote customer creation. Public checkout
routing is now registered as described below; its Python endpoint is removed.


`POST /v1/users/billing/checkout` now runs through the same native HTTP adapter.
Enable it with `CODETETHER_BILLING_CHECKOUT_ENABLED=true`; it shares the explicit
Stripe gateway and `CODETETHER_BILLING_RETURN_ORIGINS` configuration with the user
portal, but either route can be enabled independently. The request fields remain
`tier`, `success_url`, and `cancel_url`; the response field remains `checkout_url`.
Both URLs must match an allowed origin. Invalid tiers return 400. Idempotency-key,
conflict, unknown-outcome, and no-store behavior match the portal route.

The Python user checkout route and its request/response models are removed.
`a2a_server/user_billing.py` is removed after its last caller migrated; its two
unused task-limit helpers had no remaining callers. Active task-limit enforcement
still uses the database functions. The separate tenant billing API remains to be migrated. Route both native user billing paths
to the Rust listener when deploying these changes.


`GET /v1/users/billing/status` is now native; its Python route and response model
are removed. It requires a live identity and the self-billing `billing:read`
permission, reads only that active user's row in the verified tenant, and rejects
caller-supplied user selectors. It returns the existing eight fields, including
legacy zero/null defaults and `datetime.isoformat()`-compatible UTC timestamps.
This read-only route needs PostgreSQL and OPA, but no Stripe gateway or billing
worker enable flag. Responses disable caching. The separate tenant billing API
remains in Python.

`GET /v1/billing/invoices` now runs in Rust; the Python invoice route and models
are removed. Set `CODETETHER_TENANT_BILLING_ENABLED=true` with the explicit
`CODETETHER_STRIPE_GATEWAY_ADDR` and `CODETETHER_STRIPE_GATEWAY_TOKEN` to enable
remote tenant billing reads. The current flag enables invoice listing; remaining
tenant subscription/setup mutations still reside in Python.

Invoice listing requires `billing:read`, derives the customer from the verified
tenant, and sends Stripe's standard customer-filtered
[invoice list request](https://docs.stripe.com/api/invoices/list). It preserves
`limit` (default 10, range 1–100), the `invoices` wrapper, legacy field names, and
naive UTC timestamp strings. An unlinked tenant returns an empty list. Returned
invoice customer IDs, object types, counts, and duplicate IDs are checked before
publication. Live authorization and the tenant's customer link are checked again
after the network read. A replaced link returns 409. Upstream errors and malformed
responses return 503 rather than presenting an empty invoice history. Responses
are not cached. No live Stripe account was used for the integration fixtures.

`GET /v1/billing/subscription` is now native under the same
`CODETETHER_TENANT_BILLING_ENABLED` configuration. The Python read route and its
unused Stripe retrieval wrapper are removed. Tenant setup, checkout, portal,
cancellation, and plan changes remain in Python.

The native reader verifies both subscription and customer identity, retains the
four response fields, uses the first item's current billing period, and accepts
legacy top-level periods. This follows Stripe's
[item-level period migration](https://docs.stripe.com/changelog/basil/2025-03-31/deprecate-subscription-current-period-start-and-end)
and current [subscription retrieval API](https://docs.stripe.com/api/subscriptions/retrieve).
Known tenant prices select pro/enterprise; unknown prices retain the stored plan.
A tenant without a subscription or an explicit Stripe `resource_missing` 404 gets
the legacy stored-plan fallback. Other upstream failures return 503. The reader
rechecks live authorization and the tenant's subscription/customer/plan snapshot
before returning data, and returns 409 if that snapshot changed during the fetch.

`postgres::tenant_billing_operations` provides durable mutation claims for tenant
customer setup, checkout, portal, cancellation, and plan changes (migration 062).
The record captures the authenticated actor, tenant, exact request, expected
customer, and expected subscription. Claims serialize on the tenant row and must
commit before a remote mutation. Running or unknown operations block subsequent
mutations for that tenant until explicitly reconciled. Reusing an operation with
a different actor, request, or billing identity is rejected.

Successful customer setup commits the new customer link and result together.
Replacement setup can name the old customer as its precondition; the service
caller must first prove replacement is appropriate. Subscription linkage is
rechecked at completion. Other operation results are stored without changing
subscription entitlements; webhook processing owns those changes. This internal
storage layer requires caller authorization and validated Stripe results. Tenant
mutation routes are not wired to it yet and remain in Python.

`POST /v1/billing/portal` now runs in Rust. Its Python route, models, and unused
Stripe wrapper are removed. Enable it with `CODETETHER_TENANT_PORTAL_ENABLED=true`,
the Stripe gateway address/token, and `CODETETHER_BILLING_RETURN_ORIGINS`.
The flag is independent of user portal/checkout and tenant read flags.
The request remains `{"return_url":"https://app.example/account"}` and the response
remains `{"portal_url":"https://billing.stripe.com/..."}`.

The tenant route requires `billing:write`; the user self-billing permission does
not grant access to tenant billing. It commits a tenant operation claim before
calling Stripe, rechecks live identity and billing links, and persists the
validated result. Supply and reuse `Idempotency-Key` for safe request replay.
An unknown attempt blocks new tenant billing mutations until reconciliation.
Changed customer/subscription links invalidate cached results. Setup, tenant
checkout, cancellation, and plan changes remain to be migrated.

`POST /v1/billing/checkout` now runs in Rust; its Python route, models, and Stripe
wrapper are removed. Enable `CODETETHER_TENANT_CHECKOUT_ENABLED=true` with the
Stripe gateway and allowed return-origin configuration. The request still uses
`plan`, `success_url`, and `cancel_url`, and returns `checkout_url`. The existing
case-insensitive pro/enterprise plan mapping is retained; free is not purchasable.
Tenant checkout preserves the customer-linked Stripe parameters without adding
user metadata or a user reference.

The route uses the tenant operation ledger and live billing authorization.
Identical keyed retries reuse their result; changing the plan or URLs with the
same key conflicts. The tenant must already have a Stripe customer; an unlinked
tenant returns 409. Both redirect URLs must match configured origins. The HTTP
integration fixture verifies the outgoing parameters and replay after the mock
Stripe gateway has stopped. Tenant setup, cancellation, and plan changes remain
in Python.

`POST /v1/billing/setup` is implemented in Rust under
`CODETETHER_TENANT_BILLING_ENABLED=true`, using the configured Stripe gateway.
It returns the existing `customer_id` and `has_payment_method` fields, requires
live `billing:write` authorization, and uses the verified user's email and the
tenant display name (falling back to the user's name). Payment-method reporting
preserves the legacy `default_source` behavior.

Existing customers are retrieved before reuse. Only an explicit deleted customer
or Stripe `resource_missing` response permits replacement; failed reads and
conflicting tenant metadata fail closed. Creation includes `metadata[tenant_id]`
and a stable key per tenant/customer state. The durable operation ledger prevents
re-sending uncertain creations, and customer linkage commits atomically with the
successful operation. Customer/subscription/profile changes during the request
prevent linking a stale result. Unknown outcomes require reconciliation before
another creation attempt. Cancellation and plan changes remain in Python.

The superseded Python setup route and unused customer create/retrieve/update
SDK wrappers have been removed. Gateway transport tests and PostgreSQL/OPA
integration cover initial setup, customer reuse, deletion replacement, and
foreign-tenant rejection. Live Stripe deployment has not been exercised.

Tenant subscription mutations are served by Rust under
`CODETETHER_TENANT_BILLING_ENABLED=true`:

- `POST /v1/billing/subscription/cancel` accepts `at_period_end` (default true).
- `POST /v1/billing/subscription/change` accepts `new_plan` (pro or enterprise).

Both require `billing:write`, verify the remote subscription's customer before
mutation, and recheck the tenant's customer/subscription links around the call.
They use Stripe's standard subscription endpoints: immediate cancellation uses
DELETE; deferred cancellation and price changes use form-encoded POST. Price
changes retain `proration_behavior=create_prorations`. Returned subscription
state uses current item-level billing periods and the existing four response
fields. See Stripe's [cancellation](https://docs.stripe.com/api/subscriptions/cancel)
and [update](https://docs.stripe.com/api/subscriptions/update) contracts.

Supply `Idempotency-Key` to recover the same completed response after a client
retry. Without it, the server generates and returns a key. The tenant operation
ledger commits before any outbound mutation; unresolved outcomes block new
mutations until reconciliation. Confirmed read failures never trigger a mutation.
Webhooks remain responsible for local subscription entitlement changes.

The Python billing API module and its server registration have been removed,
along with the unused subscription SDK wrappers. The PostgreSQL/OPA integration
fixture verifies both cancellation modes, prorated changes, completed replay,
and suppression of retries after uncertain responses. Legacy metered-usage
reporting remains in Python; real Stripe mutations have not been tested.

Metered usage can now be reported with the native operator command:

```sh
cargo run --manifest-path rust-api/Cargo.toml --bin codetether-meter -- report TENANT EVENT_NAME
```

It reads the database settings plus `CODETETHER_STRIPE_GATEWAY_ADDR` (loopback)
and `CODETETHER_STRIPE_GATEWAY_TOKEN`. The gateway must verify upstream TLS,
provide the Stripe account credential, and preserve the explicit `Stripe-Version`
header. Configure `EVENT_NAME` in Stripe as a sum meter, with a price of $0.01
per unit and a matching customer subscription. The event values are cents with
four decimal places. This command does not create Stripe prices or subscriptions.

Each invocation prepares at most 100 usage records and dispatches at most 100
prepared events. It prints prepared/accepted counts, or exits unsuccessfully when
an event requires reconciliation. It does not retry uncertain sends. Usage that
arrives during a send stays unreported until separately prepared and acknowledged.
The existing `pending` and `reconcile-accepted` commands inspect and recover
interrupted sends. Invoke `report` again to process another bounded batch; there
is no implicit periodic billing schedule.

The legacy Python `billing_service.py` and `token_billing.py` modules, their
constant-only test file, and the Python Stripe SDK dependency are removed.
The native meter tests cover exact fractional quantities, time-window validation,
and acknowledgement matching. The database-backed CLI test covers real HTTP
headers/forms, concurrent usage insertion, atomic acceptance, and blocked
replay after an uncertain response. This has not been run against a live Stripe
account; gateway and meter/price configuration remain deployment requirements.

`marketing::automation` now implements the autonomous report → ad sync → video
cycle using the existing marketing `Executor` contract. It preserves the legacy
1.5 ROAS threshold, 10-conversion creative-refresh threshold, zero-conversion
bootstrap, and three-style rotation. Low-ROAS event payloads retain the existing
field names. Invalid metrics do not trigger creative generation, and uncertain
mutation outcomes stop the cycle without another action or retry.

The executor must provide live authorization, durable action admission/audit,
and weekly video reservation. The cycle takes the durable weekly count rather
than resetting a process-local counter. Runtime scheduling, durable quota wiring,
and the marketing status endpoint remain to connect; the Python automation loop
has not yet been removed or replaced in startup.

`postgres::marketing_automation::run` now wraps that cycle with global-admin
admission, durable run/action records, and action audit entries. Migration 063
stores a rolling seven-day video reservation counter. Reservations commit before
external generation and survive failure or restart. A single global cycle may run
at a time; interrupted or uncertain runs block later admission regardless of ID.
Duplicate IDs cannot execute again. Authorization is checked before action
admission and again immediately before external I/O. Reports, sync results and
low-ROAS event payloads are persisted with the cycle result.

The runtime poller, low-ROAS rule dispatch, reconciliation interface and status
route still need wiring before this replaces Python startup. The durable runner
is not automatically enabled by this change.

The native runtime can now own the marketing automation poller. Enable it with
`MARKETING_AUTOMATION_ENABLED=true` and configure:

- `CODETETHER_SERVICE_TOKEN_FILE`: absolute path to the live-verified global-admin service token.
- `CODETETHER_MARKETING_GATEWAY_ADDR` and `CODETETHER_MARKETING_GATEWAY_TOKEN`: the loopback web gateway and its credential.
- `GOOGLE_ADS_INTERNAL_API_KEY`: the key forwarded to web marketing actions.
- `MARKETING_POLL_INTERVAL_SECONDS` (default 3600), `MARKETING_DAILY_BUDGET_DOLLARS` (50), and `MARKETING_MAX_VIDEOS_PER_WEEK` (3).
- `CODETETHER_MARKETING_INITIAL_DELAY_SECONDS` (default 30).

The worker uses durable cycle admission and action reservations. Unknown results,
revoked access, admission conflicts, or unavailable persistence halt it rather
than generating fresh IDs and retrying uncertain work. Runtime shutdown joins
the worker; an in-flight gateway call may take up to its 300-second timeout.
Proactive health reflects whether its thread is running. Low-ROAS rule-event
delivery and the dedicated marketing-status response remain to migrate, so the
Python automation module is still present. Enable only one implementation in a
deployment while completing that cutover.

`GET /v1/proactive/marketing/status` is served by Rust with global-admin
authorization. `running` comes from the runtime thread, while `enabled` records
whether the runtime owns a configured worker. `halted`, `last_run`, and
`unresolved_runs` distinguish a stopped worker from unresolved durable work.
The response retains `last_report`, `last_report_roas`, `last_cycle`, and weekly
video accounting across restarts. `videos_this_week` counts reserved attempts,
including uncertain launches, so failures cannot silently reopen quota.
A disabled runtime may still expose persisted history to its authorized operator.
Database failures return 503 rather than a misleading disabled/empty response.

The final Python proactive API module and its router registration are removed.
The marketing automation background service remains until native rule-event
delivery is connected. PostgreSQL/OPA integration verifies persisted quota
reporting, viewer denial, and the enabled-but-halted worker response.


The autonomous marketing loop is now fully native: its Python service, startup/
shutdown handlers, and superseded tests are removed. The worker dispatches
persisted `marketing.roas_low` payloads before and after each cycle. Only rules
owned by the recorded run tenant and targeting that tenant's workspaces qualify.
Event receipts commit with the rule task, so replay does not create duplicate
tasks. The global-admin service identity is rechecked during dispatch. Pending
events remain in the database across restarts; a bounded cursor drains them over
successive polls. Existing marketing audit event names are retained.

PostgreSQL/OPA coverage verifies owning-rule delivery, cross-tenant and wrong-
workspace exclusion, and replay suppression. Together with the cycle, quota,
worker, HTTP-action and status tests, this replaces the Python automation tests.
No live advertising campaigns were launched during validation. Native automation
still requires its explicit enable flag and gateway/service credentials.

The strategist perpetual-loop bootstrap is now native. Set
`CODETETHER_MARKETING_LOOP_WORKSPACE` to one of `CODETETHER_LOOP_WORKSPACES` to
create `loop-marketing-strategist` before starting its workspace poller. This
requires that poller's verified service identity and the accessible `marketer`
profile. `MARKETING_LOOP_ENABLED=false` disables bootstrap; explicitly enabling
it without a workspace is a startup configuration error. With no workspace and
no enable flag, bootstrap is disabled.

The existing interval, daily iteration and cost settings remain:
`MARKETING_LOOP_INTERVAL_SECONDS=86400`, `MARKETING_LOOP_MAX_DAILY=2`, and
`MARKETING_LOOP_COST_CEILING_CENTS=200`. Creation preserves the original strategy
state and commits atomically with its audit entry. Existing matching loops are
left unchanged, including paused, stopped and budget-exhausted states. Restarting
the API does not override an operator pause or reopen an exhausted budget.
A legacy unscoped loop or a loop bound to another workspace must be resolved
before enabling bootstrap; it is never silently reassigned.

The Python marketing-loop bootstrap and its superseded tests are removed.
PostgreSQL/OPA integration verifies initial strategy and limits, repeated
startup, cross-tenant denial, preservation of operator-controlled states, and
rollback of loop creation when audit persistence fails.

### Admin directories

The native runtime serves `GET /v1/admin/users` and
`GET /v1/admin/tenants` with OPA `admin:access` authorization. User filters
are `status` and `tier`; tenant filters are `plan` and `has_k8s`.
Both accept `limit` (default 50, range 1–500) and `offset`
(default 0, maximum 1,000,000). Invalid, duplicate, or unknown parameters
return 422. Results sort by creation time descending, then ID.

User totals apply both filters. Explicit field projections omit password
hashes, verification tokens, and password reset tokens. The PostgreSQL/OPA
integration test checks filtering, pagination, secret omission, tenant user
counts, and authorization denial. These routes replace the corresponding
Python admin handlers; the remaining admin endpoints still require migration.

### Tenant email administration

The Rust runtime owns `GET`/`POST /v1/admin/tenants/{tenant_id}/email-settings`
and `GET /v1/admin/tenants/{tenant_id}/email-stats?days=30`. All require
global OPA `admin:access`; settings and statistics are scoped to the selected
tenant. The statistics window accepts 1–3650 days. For compatibility,
`total_sent` and the time-window counts include all recorded attempts;
`total_failed` counts failed attempts separately.

Migration 064 installs PostgreSQL's `pgcrypto` extension and the existing
tenant email settings schema, isolation policy, and counter-reset function.
The database migration role needs permission to install that extension.
Credential updates require the database session setting `app.encryption_key`;
provision it through protected database configuration. Missing/empty keys
cause the transaction to fail without storing the credential. API keys are
stored as base64-encoded encrypted values using AES-256 and are never included
in settings responses. Updating settings preserves usage counters.

These administrative settings do not replace the explicit operator-owned
`CODETETHER_EMAIL_DELIVERY_FILE` binding used by the native delivery worker.
The PostgreSQL/OPA integration test covers encryption/decryption, missing-key
rollback, credential replacement, usage preservation, statistics, invalid
inputs, and denial of non-admin callers.

### Admin metrics and alerts

`GET /v1/admin/alerts` is served by Rust with global OPA `admin:access`
authorization. The native `admin_metrics::snapshot` service computes users,
tenants, subscription estimates, recent signups, recent task counts, and alerts
in one read-only PostgreSQL query using one supplied timestamp. It includes no
password or credential columns.

Alerts preserve the existing thresholds: any past-due subscription, more than
10 task failures within the previous hour, and any active user without a tenant.
The subscription estimate preserves the legacy tier prices and counting rules;
it is an estimate from local records, not a live Stripe revenue report.
The integration fixture checks aggregate changes, date windows, recent signups,
permission denial, and the 10/11 failure boundary.

The complete admin dashboard and live external-service health checks remain
under migration. The Python dashboard still uses its existing internal metrics
helpers until that route is replaced; the standalone Python alerts route is
removed.

### Admin service health

Rust serves `GET /v1/admin/health` under global OPA `admin:access`.
It checks PostgreSQL with a query and probes configured dependencies concurrently.
The response contains only the existing five status fields; upstream bodies and
credentials are not returned. A database outage reports `down` rather than a
fabricated healthy status.

HTTP probes use explicit loopback gateway address/token pairs:

- `CODETETHER_KEYCLOAK_ADMIN_GATEWAY_ADDR` and
  `CODETETHER_KEYCLOAK_ADMIN_GATEWAY_TOKEN`, plus `KEYCLOAK_REALM`:
  reads the authenticated realm representation and checks its realm name.
- `CODETETHER_KUBE_GATEWAY_ADDR` and `CODETETHER_KUBE_GATEWAY_TOKEN`:
  reads the Kubernetes API server version.
- `CODETETHER_STRIPE_GATEWAY_ADDR` and `CODETETHER_STRIPE_GATEWAY_TOKEN`:
  retrieves the gateway's authenticated Stripe account.

The gateways retain responsibility for upstream TLS and service credentials.
HTTP checks have five-second deadlines, validate response shape, and do not
follow redirects or retry. Missing Keycloak/Stripe bindings return
`not_configured`; missing Kubernetes returns `disabled`. Partially configured
or invalid bindings return 503.

Redis uses `CODETETHER_ADMIN_REDIS_ADDR` (loopback socket address), with optional
`CODETETHER_ADMIN_REDIS_PASSWORD` and `CODETETHER_ADMIN_REDIS_USERNAME`.
The native RESP client sends `PING` and requires `PONG`; no Redis binding reports
`disabled`. Credentials use the client's existing ACL authentication support.
A remote Redis server requires a secured local transport endpoint.

Protocol references: [Keycloak Admin REST](https://www.keycloak.org/docs-api/latest/rest-api/),
[Kubernetes version route](https://github.com/kubernetes/kubernetes/blob/master/staging/src/k8s.io/apiserver/pkg/server/routes/version.go),
and [Stripe account retrieval](https://docs.stripe.com/api/accounts/retrieve).
The protocol tests exercise healthy and malformed responses through real local
sockets. PostgreSQL/OPA integration checks access denial, database failure,
and the response contract. The standalone Python health route is removed;
its internal helper remains until the complete dashboard is migrated.

### Native admin dashboard and instance inventory

Rust serves `GET /v1/admin/dashboard` and `GET /v1/admin/instances` with
global OPA `admin:access`. The dashboard combines the native metrics snapshot,
service probes, and Kubernetes instance inventory. With no Kubernetes gateway,
the dashboard returns `k8s_cluster: null` and the instance endpoint returns
`available: false`.

The inventory uses the configured `CODETETHER_KUBE_GATEWAY_ADDR` /
`CODETETHER_KUBE_GATEWAY_TOKEN` to read namespaces and paginated Pod lists.
It checks namespace identity, follows escaped continuation tokens, and requires
a consistent resource version. Duplicate Pod IDs, malformed pages, expired
snapshots, or failed requests produce an `unknown` instance rather than a
partial healthy count. Inventory collection has a 15-second scheduling budget;
remaining instances are reported as unknown when it expires. An in-flight
request retains its gateway timeout. Each namespace is bounded to 100 pages
and 10,000 Pods.

A Pod counts as healthy only with `Ready=True` and no deletion timestamp,
following the [Kubernetes readiness contract](https://kubernetes.io/docs/concepts/workloads/pods/pod-condition/).
Empty container-status arrays no longer imply readiness. Pagination follows
[Kubernetes API list semantics](https://kubernetes.io/docs/reference/using-api/api-concepts/).
Each tenant contributes one inventory row, with its earliest user's email,
so multiple users do not duplicate instance and Pod totals.

The Python dashboard, instance-list route, their internal read helpers and
response models are removed. Instance mutation and policy/user-management
routes remain under migration. Local HTTP protocol and PostgreSQL/OPA tests
cover pagination consistency, readiness, complete dashboard fields, disabled
integrations, access denial, and duplicate-user inventory counts.

### Administrative instance scaling

Rust serves these global-admin controls through the configured Kubernetes
gateway:

- `POST /v1/admin/instances/{namespace}/scale?tier=free|pro|agency|enterprise`
- `POST /v1/admin/instances/{namespace}/suspend`
- `POST /v1/admin/instances/{namespace}/resume?tier=free|pro|agency|enterprise`
  (resume defaults to `free`)

Each namespace must map to exactly one tenant. Requests with no mapping or an
ambiguous mapping return 409. The native scaler lists deployments, applies
resource-version-conditional strategic patches, preserves unrelated containers,
and checks the returned replicas/resources. Authorization is checked before
each Kubernetes request, and a tenant row lock prevents its namespace assignment
from changing during execution.

An optional `Idempotency-Key` identifies the operation; otherwise the server
generates one. `X-CodeTether-Operation-Id` reports it on execution responses.
Migration 065 stores the actor, target, requested action, and outcome before any
external mutation. A completed retry with the same actor/target/request returns
the recorded response. Conflicting keys return 409. Interrupted or ambiguous
operations remain `running` or `unknown` and block further mutations for that
namespace, including requests with a fresh key. These outcomes require operator
reconciliation of the actual deployments and operation record; automatic replay
and a reconciliation UI are not implemented.

The Python scale, suspend, and resume routes are removed. Namespace deletion
remains in Python pending its separate UID-preconditioned native implementation.
PostgreSQL/OPA and local HTTP integration exercise all three controls, verify
the durable record exists before requests, check replay, and inject an uncertain
patch response.

### Administrative namespace deletion

Rust now serves `DELETE /v1/admin/instances/{namespace}` through the same
authorized, durable operation path as scaling. It requires exactly one tenant
mapping and holds that mapping steady until the operation finishes.

The handler reads the namespace, commits its UID to the operation record
(migration 066), then sends Kubernetes `DeleteOptions` with that UID as a
precondition and foreground propagation. A namespace replaced between the read
and delete cannot satisfy the precondition. Authorization is rechecked before
both requests. Finalizers are respected; no force deletion is used.

A matching deletion acknowledgement atomically clears the tenant's namespace,
external URL, and internal URL and marks the operation complete. The response
says `Instance deletion accepted`: Kubernetes can still be processing
finalizers. A structured Kubernetes `NotFound` for the exact namespace also
permits cleanup. A generic proxy 404, changed UID, rejected request, or uncertain
response preserves the mapping and leaves the operation blocked for
reconciliation. Completed retries return the recorded result and never send a
second delete.

The Python delete route is removed. PostgreSQL/OPA and local HTTP integration
verify durable UID capture before deletion, exact precondition payloads,
matching acknowledgements, changed-UID rejection, verified absence, generic
404 rejection, permission checks, mapping cleanup, and replay behavior.
See [Kubernetes delete preconditions](https://kubernetes.io/docs/reference/kubernetes-api/definitions/delete-options-v1-meta/)
and [finalizer semantics](https://kubernetes.io/docs/concepts/overview/working-with-objects/finalizers/).

### Native policy-file editor

Rust serves `GET /v1/admin/policy/rbac` and
`PUT /v1/admin/policy/roles/{role_name}` using
`CODETETHER_POLICY_DATA_FILE`, the same source used for startup role names. The editor requires an absolute path.
Both require global `admin:access` and `admin:manage_policies`.
The catalog preserves the UI's role, permission, resource-group, and metadata
fields. Updates normalize permissions, validate names and inherited roles, and
reject self-reference or multi-role inheritance cycles.

Writes preserve other policy data and file permissions. A per-file exclusive
lock serializes cooperating API processes; the replacement file is synced,
renamed atomically, and the directory is synced. Overlapping edits return 409.
After an interrupted editor process, an operator must verify that no writer
remains before removing its `.data.json.codetether-edit-lock` file (the prefix
uses the actual policy filename). Read-only or mounted symlink policy sources
can be inspected; symlink targets cannot be replaced through this API.

The native runtime uses the OPA sidecar rather than Python's in-process policy
cache. Saved changes require reloading/redeploying the sidecar, and the API must
restart to load newly introduced role names. The response explicitly reports
`changes_apply_immediately: false` and `reload_required: true`.
No update is falsely reported as already active.

The Python policy catalog and editor routes, their models and editing helpers
are removed. Shared read helpers remain for the not-yet-migrated Keycloak role
management endpoints. Tests cover data preservation, permission normalization,
invalid names/permissions, missing inheritance targets, cycles, write conflicts,
mounted-file reads, API authorization, and startup loading of saved role names.

### Keycloak role catalog

Rust serves `GET /v1/admin/rbac/roles`, requiring both global
`admin:access` and `admin:manage_users`. It uses the existing
`CODETETHER_KEYCLOAK_ADMIN_GATEWAY_ADDR` /
`CODETETHER_KEYCLOAK_ADMIN_GATEWAY_TOKEN` binding and
`CODETETHER_POLICY_DATA_FILE`.

Realm selection uses an explicit `realm_name` query parameter, then the verified
identity's realm, then `KEYCLOAK_REALM`. Invalid paths, unknown query fields, and
duplicate realm parameters are rejected. Tenant metadata is resolved from the
database for the selected realm rather than borrowing a tenant ID from a
different realm's identity. RLS metadata reflects the role-snapshot table's
actual database setting.

The native Keycloak reader uses the standard
[realm roles API](https://www.keycloak.org/docs-api/latest/rest-api/index.html)
with 200-role pages, a 10,000-role bound, and a 15-second scan budget. It rechecks
authorization before each page, rejects repeated role IDs/names and malformed
responses, and never forwards upstream error bodies or role attributes.
The response preserves the UI's OPA-role list, Keycloak-role list, missing-role
list, and metadata fields.

The Python role-catalog route and its response model are removed.
Role assignment is served by the native durable handler described below. Tests cover native
HTTP pagination/repeated-page rejection, permission denial, realm precedence,
cross-realm tenant lookup, unmapped realms, and response filtering.


### Keycloak role synchronization

`POST /v1/admin/rbac/roles/sync?realm_name=...` creates missing realm roles
from `CODETETHER_POLICY_DATA_FILE` through the configured Keycloak admin gateway.
It uses the same realm selection and `admin:access` plus `admin:manage_users`
checks as the role catalog. Authorization is rechecked before every request.
Existing roles are preserved; this endpoint does not assign roles to users.

Each attempted creation is verified by an exact-name GET. Only a 201 response
with successful verification is reported as `created`; a role found after a
conflict or uncertain write is reported as `existing`. Unconfirmed results are
returned in `failed` without upstream error bodies. Writes are never blindly
retried. Repeating synchronization lists the realm again and skips existing
roles. Work stops starting new creations after a 30-second budget, in addition
to the bounded initial catalog scan and per-request timeout.

The Python synchronization route and response model are removed. Tests cover
creation verification, conflicts, upstream failures, mismatched results,
permission denial, realm selection, and repeated synchronization.

### Keycloak user listing and role snapshots

`GET /v1/admin/rbac/users` now uses native Rust to fetch Keycloak users and
their direct realm roles. It retains `realm_name`, `search`, `limit` (1–200),
and `offset` (0–1,000,000). The realm defaults to the verified identity's realm,
then `KEYCLOAK_REALM`. The response total is the returned page size, matching
the existing UI contract. Only explicit profile fields and role names are
returned; arbitrary Keycloak attributes are excluded.

Both admin permissions are required, and authorization is rechecked before
every Keycloak request and before committing snapshots. A failed or malformed
user/role lookup fails the whole request without overwriting stored roles.
The read phase has a 30-second work budget plus the in-flight request timeout.

For a mapped tenant, the handler compares the previously stored OPA roles,
then commits all page snapshots in one tenant-scoped PostgreSQL transaction.
`db_synced` describes that prior comparison; `metadata.postgres_synced`
reports whether this request committed snapshots. Unmapped realms return
null comparison status and do not persist snapshots. Role snapshots remain
observations, not an authorization substitute for verified identity and OPA.

The Python user-list route, response models, snapshot-read helper, and unused
Keycloak user-list/role-read methods are removed. Native tests cover permission
denial, malformed identities, pagination/search, profile filtering, durable
snapshots, repeat reads, and upstream failure without snapshot replacement.

### Native role-assignment transport

`keycloak_role_assignment::assign` implements the Keycloak Admin REST write
sequence without third-party Rust libraries. It accepts a policy-owned set of
managed roles and a requested subset, resolves missing role IDs before writing,
and preserves directly assigned roles outside that managed set. Client roles,
group membership, and inherited composite roles are outside this operation.

The transport rereads mappings before the first mutation to detect changes
during planning. Each DELETE or POST is followed by a fresh mapping read and
an exact comparison of role names and IDs. Only a matching observed state
counts as success, including when an upstream write response was uncertain.
It does not retry writes. Authorization is checked before every request, with
a 30-second work budget plus the current request timeout. Keycloak does not
provide a transactional compare-and-swap here: another writer can still race
a verification, so callers must serialize local operations and retain their
attempts durably for reconciliation.

This transport is tested for no-op assignments, unmanaged-role preservation,
wrong role resolution, concurrent mapping changes, failed removal/addition,
uncertain writes, and revoked authorization. The native durable HTTP handler described below supplies the operation record
and PostgreSQL snapshot commit around this transport.

### Durable admin role assignments

`PUT /v1/admin/rbac/users/{user_id}/roles` is implemented by the native
`admin_role_assignment` handler. The body retains `roles`, optional
`realm_name`, and `sync_missing_roles` (default true). Requested roles must
exist in the configured policy file. Both admin permissions are required;
Keycloak writes use the configured authenticated local gateway.

Migration 067 records each assignment before external work begins. An optional
`Idempotency-Key` selects an operation; otherwise the API generates one and
returns it in `X-CodeTether-Operation-Id`. Repeating a completed operation with
the same actor, realm, user, policy roles and request returns its saved result.
A changed request with the same key returns 409. An unresolved operation blocks
new assignments for the same realm/user, including after a server restart.

After Keycloak verification, the tenant role snapshot and completed operation
result commit in one PostgreSQL transaction. Unmapped realms receive no tenant
snapshot. Failed or uncertain operations remain `unknown` (or `running` if the
process dies), requiring operator reconciliation with Keycloak before another
assignment is admitted. No automatic write retry or administrative reconciliation
endpoint is provided yet. Listing users can still refresh observed snapshots;
it does not clear unresolved assignment operations.

The legacy `a2a_server/admin_api.py` module and its now-unused Keycloak role
service methods are removed. Workload-identity administration still has a
separate Python router awaiting migration. Integration tests cover the default
role synchronization step, pre-write durable records, verified assignment,
snapshot commit, cached replay, key conflicts, and uncertain-write blocking.

### Native workload-identity provisioning

`POST /v1/admin/agent-identities` now runs entirely through native Rust. The
request retains `provisioning_id`, `persona_id`, `display_name`, `realm_name`,
`realm_roles`, and `groups`; successful creation and completed replay return 201
with the existing response fields, including `forgejo_identity_id`.

Both `admin:access` and `admin:manage_users` are required. Authorization is
rechecked before external requests, binding persistence, and completion.
Persona names never imply authority: roles and groups are explicit, normalized,
and deduplicated; roles must exist in the loaded policy catalog. Agents cannot
receive `admin` or `a2a-admin`. The requested realm must match the managed realm.

The orchestrator performs these steps in order:

1. Admit an operation with its actor, original request, policy snapshot, resolved
   namespace/SPIFFE ID, and gateway addresses.
2. Create or verify the owned Kubernetes service account, recording its UID.
3. Create or verify the owned Keycloak confidential client, update its service
   account profile, and converge its managed realm roles and exact groups.
4. Build the receipt and persist the immutable SPIFFE/Keycloak/OPA binding.
5. Record publication intent, publish to Forgejo, save the acknowledged ID,
   and mark the operation complete.

Migration 068 supplies ordered checkpoints and retained artifacts. Concurrent
admission and changed actor/request/policy/target retries conflict. An exact
completed replay returns the saved result without external writes. Failures
retain an `unknown` operation; a process crash can leave it `running`. Both
states block external replay. If the `published` checkpoint already contains the
Forgejo acknowledgment, the same authorized request can finish locally: the
stored receipt must match the request, workload, policy, and publication intent,
and the receipt ID must be valid. No external calls are repeated. Earlier
incomplete operations still require operator reconciliation. Existing
external objects and bindings are not rolled back after a later step fails.

Configure all three dedicated authenticated loopback gateways:

| Setting | Purpose |
|---|---|
| `CODETETHER_IDENTITY_KUBE_GATEWAY_ADDR` / `_TOKEN` | Kubernetes endpoint and bearer credential |
| `CODETETHER_IDENTITY_KEYCLOAK_GATEWAY_ADDR` / `_TOKEN` | Dedicated Keycloak provisioner endpoint and bearer credential |
| `CODETETHER_IDENTITY_FORGEJO_GATEWAY_ADDR` / `_TOKEN` | Forgejo SPIFFE bridge endpoint and token credential |
| `KEYCLOAK_AGENT_REALM` | Only realm permitted for workload provisioning |
| `SPIFFE_TRUST_DOMAIN` | Validated trust domain for deterministic workload IDs |
| `AGENT_IDENTITY_NAMESPACE` | Namespace; falls back to `KUBERNETES_NAMESPACE`, then `a2a-server` |
| `CODETETHER_POLICY_DATA_FILE` | Absolute path to the raw OPA catalog; read once per request, bounded to 1 MiB |

Each `_ADDR` is a loopback socket address such as `127.0.0.1:18081`.
Each `_TOKEN` is the full corresponding variable name, for example
`CODETETHER_IDENTITY_KUBE_GATEWAY_TOKEN`. Gateways provide upstream TLS and
scoped credentials. The Rust crate adds no third-party dependencies and does
not fall back to human passwords or general-purpose administrator credentials.
This endpoint does not install or configure those gateways.

Kubernetes uses the [core/v1 ServiceAccount API](https://kubernetes.io/docs/reference/kubernetes-api/core/service-account-v1/).
Ownership annotations must match exactly. Metadata patches include the observed
UID and resource version; unmarked, replaced, or terminating accounts are
rejected. Token secrets, automount settings, and Kubernetes RBAC are unchanged.

Keycloak uses its [Admin REST API](https://www.keycloak.org/docs-api/latest/rest-api/).
Clients must be confidential, enabled, service-account-enabled, and marked with
the exact SPIFFE ID; interactive and direct-grant flows remain disabled. Profile
updates contain only email, verification, display name, and enabled state.
Managed realm roles are verified by name and ID. Group lists are paginated;
requested names resolve to top-level paths, and undesired memberships are
removed without deleting group objects. Writes are reread and verified without
blind retries. Group and role scans have explicit bounds and work budgets.

Names and receipt hashes retain the Python algorithms, including sorted compact
JSON, ASCII escaping, Unicode surrogate pairs, and numeric formatting. The
binding writer verifies all unique identity coordinates in one transaction and
rejects changed authority or tenant mappings. Unmapped realms retain a null
tenant and do not thereby gain native SPIFFE tenant access.

Forgejo publication uses the existing `POST /api/v1/spiffe/identities` extension,
not a new protocol. Only receipt fields are transmitted; 200/201 must acknowledge
a positive integer ID, while 409 is a conflict. No independent Forgejo read-back
is assumed by this contract.

Native tests cover Python receipt compatibility, ownership refusal, pagination,
conditional writes, uncertain results, profile/role/group convergence, immutable
bindings, concurrent operation admission, ordered checkpoints, and publication.
The PostgreSQL/OPA integration also exercises the whole successful sequence,
cached replay, denied requests, and failed publication retaining an unknown
operation. External services are simulated in these tests; no live provisioning
or deployment was performed.

The Python provisioning API, orchestration, external clients, and replaced tests
are removed. The Python binding reader/cache remains for legacy authentication
until that remaining server path is retired. Its obsolete writer, write SQL,
receipt conversion helpers, and writer-only test have been removed; native
binding tests cover insert and replay semantics. Other Python application areas and
the overall executable cutover remain under migration.

Recovery tests simulate a crash after the publication checkpoint with both
`running` and `unknown` status, verify authorization and local completion, and
reject an invalid stored acknowledgment. Failures before an acknowledged
publication continue to block external retries.

Automation task history is served natively by `GET /v1/automation/tasks` and
`GET /v1/automation/tasks/{task_id}`. Both require a verified tenant, `tasks:read`,
and a run owned by the verified user whose tenant matches the parent task.
Tenantless, mismatched, and other users' runs are excluded. Detail returns the
latest owned run with deterministic ID ordering for equal creation timestamps;
list returns run history with `tasks`, `total`, `limit`, and `offset`. Counts and
pages use one repeatable-read snapshot. Limits are 1–200 (default 50), offsets
0–1,000,000, and responses at most 1 MiB. Query parameters cannot override identity.

These reads enforce 60 requests per rolling minute per verified tenant/user,
with `X-RateLimit-*` and `Retry-After` headers. The limiter is process-local,
bounded to 4,096 active subjects, and fails closed at capacity. Multiple API
instances need a shared gateway limit for a deployment-wide quota. The replaced
Python read handlers and list model are removed. Task dispatch is also native,
as described below.

`DELETE /v1/automation/tasks/{task_id}` now uses native cancellation. It requires
`tasks:write`, matching tenant and ownership of the latest run, and exactly one
active run. Queued or running work is cancelled atomically with the parent task;
ambiguous or terminal state returns 409. The task lock serializes this with
worker claims, renewal, and completion. Cancellation clears the run's lease,
settles decision audit records, and publishes the committed task plus loop
feedback. A publication failure is reported in a response header; it does not
undo the cancellation. An uncertain commit returns 503 without automatic retry.
This revokes execution authority; it does not forcibly kill an external process.
The replaced Python cancellation handler is removed.

Automation discovery (`GET /v1/automation/`, also without the trailing slash)
and the OAuth connection test (`GET /v1/automation/me`) are native. Discovery
retains the existing model aliases, agent types, and integration metadata, and
corrects the old claim that task authentication was optional. `/me` projects
only ID, email, name (falling back to username), and `authenticated` from the
native verified Keycloak identity. It accepts users without a tenant for OAuth
connection testing, but does not accept workload identities. Authentication
uses the configured native verifier, including signature, issuer, audience,
and expiry checks; `/me` no longer makes a separate Keycloak UserInfo request.
Profile fields therefore reflect token claims, not a freshly fetched profile.
The Python discovery and UserInfo handlers and response model are removed.

`POST /v1/automation/tasks` now creates a pending task and queued run in one
PostgreSQL transaction. It preserves the automation model aliases, priorities,
optional callback URL/email, and global-task default. Named workspaces require a
current write grant and matching tenant/path. Admission checks the tenant budget
and user task/concurrency limits under locks, then rechecks authorization before
commit. Events publish only after a confirmed commit; workers can also discover
the persisted queue entry through existing polling.

Migration `069_automation_creation.sql` stores idempotency records scoped to the
verified tenant, user, and `Idempotency-Key`. Equivalent retries return the saved
response (HTTP 200); changed input conflicts (409), and concurrent equivalent
requests create one task/run. Records persist across restarts. Supply a stable
key for retries; a generated key is returned in `X-CodeTether-Operation-Id` when
none was supplied. A lost commit acknowledgement returns 503 and can be resolved
with the same key. Replays do not consume another task admission or republish an
event. Creation shares the bounded per-subject rate limiter with history reads.

Callback addresses are validated as bounded ASCII HTTP(S) URLs without userinfo
or fragments, and email uses the native notification address validator. Creation
stores callback settings; delivery uses the notification subsystem. The Python
creation models, global in-memory replay/rate stores, dead signing helpers, and
legacy automation router mounts are removed.

Task dispatch is native at `POST /v1/tasks/dispatch` and
`GET /v1/tasks/dispatch/{task_id}`. It preserves custom agent/model names, review
prompts up to 100,000 characters, metadata, priority, callback URLs, and a timeout
of 60–604,800 seconds. Timeout is now persisted on the run and event rather than
only echoed in the creation response. Global tasks store a null workspace.
Verified tenant/user context replaces any conflicting ownership metadata.

Set `KNATIVE_DISPATCH_ENABLED=false` for the local queue. Creation, quota/budget
checks, the queued run, and the replay response commit atomically. Eligible
connected workers receive the task after commit. Worker polling also discovers
queued global dispatches and automation tasks after a notification gap; named
workspaces still require the polling worker's ownership. Broker-owned tasks are
excluded from this ordinary polling path.

Broker mode remains the default (`KNATIVE_DISPATCH_ENABLED=true`) and requires
`CODETETHER_KNATIVE_GATEWAY_ADDR`, an explicit loopback address. Optionally set
`CODETETHER_KNATIVE_GATEWAY_TOKEN` for its bearer credential and
`CODETETHER_KNATIVE_BROKER_PATH` (default `/a2a-server/task-broker`). The gateway
handles upstream TLS/routing; missing or invalid configuration returns 503 before
admission. The native client has a five-second deadline and does not redirect or
retry. The requester's credential is never forwarded to the broker.

Broker publication follows the released
[CloudEvents v1.0.2 HTTP binding](https://github.com/cloudevents/spec/blob/v1.0.2/cloudevents/bindings/http-protocol-binding.md):
structured `application/cloudevents+json`, wire `specversion: "1.0"`, UTC RFC 3339
time, `codetether.task.created` type, and `codetether:a2a-server` source. No new
protocol was introduced. Consumers still must enforce task/run leases because
[Knative delivery can retry](https://knative.dev/docs/eventing/event-delivery/).

Migration `070_dispatch_operations.sql` journals the verified tenant/user/key,
canonical request, backend/destination, exact event bytes, task/event IDs, timeout,
and result. Admission and task/run creation share one transaction. Supply a
stable `Idempotency-Key`; a generated key is otherwise returned in
`X-CodeTether-Operation-Id`. Equivalent completed retries return 200 with the
saved result; changed input or destination conflicts. Replays do not enqueue,
notify, or send again.

A broker send requires a committed `prepared -> sending` claim. Exactly one
caller receives that claim. A confirmed 2xx records `accepted`; a lost response
or unsuccessful send records `unknown` and returns 503. Neither `sending` nor
`unknown` grants another send or falls back to a second executor. These states
require reconciliation with the broker/worker before any operator-directed
recovery. Queue mode records `queued` with a matching persisted run. Existing
prepared broker operations can resume without creating another task.

Status reads require `tasks:read` and matching tenancy. They expose confirmed
broker event IDs, recorded timeout, and `X-CodeTether-Dispatch-State`, while keeping
internal task metadata private. `dispatched_via_knative` means broker acceptance,
not execution success. Legacy tasks retain the old defaults; missing, foreign,
and tenantless tasks return 404.

Native tests cover queue and broker POSTs, null workspaces, custom agents/models,
owner metadata, persistent timeout, concurrent replay, cross-tenant isolation,
acknowledgement loss without fallback, queue polling, and rollback on enqueue
failure. The Python automation/dispatch module, its obsolete broker publisher,
legacy router mount, and replaced dispatch tests are removed. Other Python
application areas and the overall runtime cutover remain under migration.

The native `knative_event::Event` also builds the session-worker variants:
`session_task_created` preserves `prompt`, the serialized model string, optional
notification address, and the `session`, `taskid`, `agent`, `model`, and `tenant`
CloudEvent extensions. `session_ended` retains the `user_requested` reason.
`session_task_updated` preserves status, result, error, and optional worker ID,
including the `taskstatus` and `workerid` routing extensions. Null result/error
fields remain explicit, and unknown status values are rejected. All use the existing structured CloudEvents transport and require explicit
session and tenant identifiers. The caller must first verify ownership; these
builders do not query authorization or the database. Tenant identity overwrites
request metadata, timestamps are UTC RFC3339, and payload sizes are bounded.
Absent model/agent values remain null in task data and omitted from extensions.
The source is supplied explicitly (the legacy default is `a2a-server`).

The task-created builder is wired to native session-trigger admission and its
durable delivery journal. Session termination/status builders remain available
for subsequent lifecycle wiring. The unused Python `end_session` method,
generic publishers, broker-health helper, and remaining `knative_events.py`
module have been removed. No new protocol or third-party dependency was added.

`knative_worker::lookup` provides the native session-worker status lookup used
for the next agent-trigger migration stage. It reads the existing
`serving.knative.dev/v1` Service resource through an explicit loopback Kubernetes
gateway. Namespace, resource name, session, tenant, and workspace labels must
match the caller's authorized scope. Authorization is checked before the request
and again before returning any result. Only HTTP 404 becomes absence; gateway
errors, denied access, invalid JSON, and malformed resources remain errors.
The Service UID and resource version are retained for subsequent guarded
operations. URLs are display data and are never followed by this adapter.

Readiness uses the Service's Ready condition and requires the controller's
observed generation to match the resource generation. Stale status remains
pending. This follows the [Knative Serving API](https://github.com/knative/serving/blob/main/docs/serving-api.md).
It does not infer pod count or scale-to-zero from Ready. The native trigger and
worker-status endpoints now use these adapters. The superseded Python
`knative_spawner.py` and its garbage collector have been removed.

The worker-template ConfigMap now emits `service-template.json` and
`trigger-template.json`. The legacy YAML entries have been removed; both JSON
entries use shared Helm templates. `knative_worker::template::render` consumes the JSON
entries, substitutes only string values in one pass, and validates the resulting
namespace, names, ownership labels, session/tenant event filters, and subscriber
Service reference. Replacement text is never parsed as JSON or substituted a
second time. Templates are trusted deployment configuration; authorization must
supply the scope, and rendering does not itself provision resources. Persistent
volume placeholders require an explicit claim name. The Python renderer and
worker creation path have been removed. Triggers filter session task events by
tenant as well as session.

Run the chart/native integration check without contacting a cluster:

```sh
cargo test --manifest-path rust-api/Cargo.toml --locked --offline --test knative_templates -- --ignored
```

This requires Helm and covers persistence on/off, Vault configuration,
one-pass substitution, namespace rejection, and missing claims. The Rust
runtime still has no YAML or other third-party dependencies.

`knative_worker::provision::ensure` now creates the rendered Service and Trigger
through the local Kubernetes gateway. The caller must persist its operation ID
and mark the provisioning attempt before calling it. Both resources carry that
ID in an annotation; existing resources are accepted only when their ownership,
operation ID, and requested fields match. Kubernetes-added object defaults are
allowed, but requested arrays must match in length and order. Deleting resources
and templates containing server-assigned identity fields are rejected.

Creation is followed by a read-back check. A concurrent-create conflict also
requires read-back verification, rather than adoption by name. Only a matching
Kubernetes NotFound response permits a create. Authorization is checked around
reads and before writes. Lost acknowledgements, post-write verification failures,
and failure of the second provisioning stage remain uncertain outcomes for the
caller's journal. No retries, replacement, or rollback deletion occur here.
The result contains verified Service and Trigger UIDs. The executor below connects this adapter to PVC provisioning and the durable
journal and public trigger API. The Python creation path has been removed.

`knative_worker::volume` provides persistent workspace claim creation and reuse
through the same verified Kubernetes read/create/read-back path. The trusted
configuration supplies the existing claim name, canonical storage quantity
(such as `20Gi`), access modes, and optional storage class. A missing class uses
the cluster default; an explicitly empty class disables default class selection,
as described by [Kubernetes persistent volume documentation](https://kubernetes.io/docs/concepts/storage/persistent-volumes/).
Claims require exact tenant/workspace and managed-by labels plus matching
requested spec fields. They are shared across sessions of that workspace and
are not tied to an individual session's provisioning ID. Names are never
silently sanitized or changed, so a conflicting existing claim is rejected
rather than replaced with an empty volume. The caller must retain the returned
name/UID in its durable operation record.

This adapter accepts filesystem claims and does not resize, delete, or wait for
binding. Successful creation is not proof that a storage provider has bound the
claim. Use canonical quantity strings: server normalization to a different
spelling currently requires reconciliation rather than relaxed size matching.
The PVC adapter is connected to native trigger admission and execution. Python
workspace persistence configuration, PVC creation, and their superseded tests
have been removed. Native volume and Helm tests cover the replacement.

`knative_worker::configmap::load` reads the deployed JSON worker templates from
one named ConfigMap through the explicit local Kubernetes gateway. The caller
selects the namespace and ConfigMap from trusted configuration and supplies an
authorization check. Both templates come from the same response; the snapshot
retains the ConfigMap UID and resource version for the future durable operation
record. Rendering is restricted to that namespace. Missing JSON entries, invalid
JSON, deleting ConfigMaps, failed reads, and authorization changes fail closed.
There is no YAML parsing, cached-template fallback, or automatic retry. Response
size is limited to 1 MiB and each JSON template to 512 KiB. This connects deployed
Helm templates to the native renderer and the public trigger request-to-plan
construction described below.

Migration `071_agent_trigger_operations.sql` adds the durable journal for the
remaining agent-trigger orchestration. Admission is composed with task creation
in one transaction, verifies the user/workspace tenant binding, and records the
first task/session IDs, request intent, and resolved plan. Replays return that
original plan. Changed intent conflicts; a different scope cannot read or
advance the record. The caller must authorize the exact scope before every
journal operation and include relevant configuration in the intent.

Stages advance in order: admitted, provisioning, provisioned, publishing, and
published. Compare-and-set updates allow only one caller to claim a stage, and
require the task to exist in the same tenant/workspace. Provisioned receipts
require Service and Trigger UIDs; published receipts require a 2xx broker status.
The caller records attempt stages before external I/O and verified receipt
stages afterward. An unknown outcome halts advancement. A result can be finalized
from published state, including recovery after a failed final database write,
but must match the stored task/session IDs. This journal is tested against
PostgreSQL and connected to provisioning through the executor below. Public
trigger endpoint integration is still pending.

`postgres::agent_trigger_execute` connects the stored trigger plan to native
PVC/Service/Trigger provisioning and broker delivery. It reads the admitted plan,
checks gateway addresses against trusted runtime clients, verifies event owner
and session fields, and rejects PVC references that differ from the planned
claim. It persists the provisioning stage before any cluster operation and the
publishing stage before sending the exact stored CloudEvent bytes. Failures
after a claimed stage mark the operation unknown; a concurrent request cannot
claim the same stage or replay an uncertain send. Publication also requires the
durable task to remain pending or queued. Completed requests return their stored
result without contacting either gateway. A recorded published acknowledgement
can finalize the response without sending again.

The executor is a native orchestration component, not yet mounted as the public
workspace-trigger endpoint. That endpoint still needs request validation,
transactional task admission and plan creation, and runtime configuration wiring.

The executor uses a stable, hashed ownership marker derived from namespace,
tenant, workspace, and session for the worker resources. Later task operations
can therefore reuse the same session worker; per-task journal keys remain
separate. A different tenant or workspace produces a different marker and
cannot adopt that worker merely by sharing its Kubernetes name.

`agent_trigger_input` now normalizes the public workspace-trigger payload,
including prompt, agent/model selection, files, personality, notifications, and
metadata. It bounds request sizes, rejects path traversal in file references,
and prepares tasks through the existing native routing policy. Preparation
stamps the verified tenant/user/workspace/session and the `workspace-trigger`
source, removes trusted-automation metadata, and gives the explicit notification
address precedence over metadata. Raw normalized input remains the idempotency
comparison input; caller metadata cannot grant automation privileges.

`agent_trigger_admit` composes the operation journal with the existing native
task store and a queued task run in a single transaction. Tenant budget and user
quota checks apply to new admissions; a replay returns the original record.
It rechecks authorization before committing and before returning a replay.
The caller must supply an authorized session, validated plan, stable IDs, and
a configuration fingerprint, and revalidate the same identity/workspace in the
callback.

`POST /v1/agent/workspaces/{workspace_id}/trigger` now connects this pipeline
for Knative workers. It authorizes task creation and workspace/session access,
loads the JSON worker ConfigMap, renders tenant-bound resources, and admits the
session, task, run, and operation together. Supply `Idempotency-Key` to replay a
request; the response includes `X-CodeTether-Operation-Id`. Repeating a completed
request returns its stored response without contacting Kubernetes or the broker.
Changing the request or routing/deployment configuration with the same key
returns 409. Uncertain delivery returns 503 and is never automatically republished.

Enable `KNATIVE_ENABLED=true` and configure explicit loopback gateways:
`CODETETHER_KNATIVE_KUBE_GATEWAY_ADDR` for Kubernetes and
`CODETETHER_KNATIVE_GATEWAY_ADDR` for the CloudEvents broker. Each supports the
corresponding `_TOKEN` variable. Upstream TLS and credentials belong to those
gateways. `KUBERNETES_NAMESPACE`, `KNATIVE_TEMPLATE_CONFIGMAP`,
`CODETETHER_KNATIVE_BROKER_PATH`, and `KNATIVE_CE_SOURCE` select the deployment.
Workspace persistence uses the `KNATIVE_WORKSPACE_PERSISTENCE_*` settings plus
`KNATIVE_WORKSPACE_PVC_PREFIX`; mount/base paths use `KNATIVE_WORKSPACE_MOUNT_PATH`
and `KNATIVE_WORKSPACE_BASE_PATH`. No Kubernetes SDK or Rust dependency is added.

With `KNATIVE_ENABLED=false` (the default), the same endpoint commits a queued
operation, session, task, and run atomically using migration 072. It notifies
eligible connected workspace owners through the existing SSE worker registry;
workers can also discover the task through pending-task polling and claim its
existing run. Tenant and workspace ownership, routing constraints, quota, and
budget checks apply in both modes. Caller metadata cannot enable Knative.

Queued responses retain `task_status` and `workers_notified`: these describe
notifications made by that request, not execution acknowledgment. A replay
returns the original durable admission response and sends no new notifications.
If notification delivery fails after commit, the task remains available to
polling workers and the response includes `X-CodeTether-Publication-Errors`.
An invalid backend setting or failed Knative delivery never falls back to the
queue. The workspace trigger endpoint now belongs to Rust; other Python worker
lifecycle callers still need replacement before the full application cutover.


`GET /v1/agent/workspaces/{workspace_id}/status` reads durable workspace state
and the ten latest stored messages for its current session. It requires both
`codebases:read` and `sessions:read`. Session and worker joins enforce tenant
ownership; a stale or cross-workspace session pointer contributes neither its ID
nor messages. Responses are uncached and capped at 1 MB. The endpoint makes no
requests to ports or addresses stored in workspace data. Messages reflect the
latest synchronized transcript, not a direct live-agent query.

Trigger admission updates the workspace's current session in the same transaction
as its task and run. Idempotent replays do not overwrite a newer session pointer.
The former Python status route and its bridge method have been removed.

Native watch controls are available at
`/v1/agent/workspaces/{workspace_id}/watch/start`, `/watch/stop`, and `/watch/status`.
Start and stop use POST; status uses GET. Start accepts an optional JSON
`{"interval":5}` with an integer from 1 to 3600 seconds. The interval is stored as
worker polling configuration; this endpoint does not launch a process or change
an already running worker's polling timer. A registered worker remains necessary
for execution, whether that worker runs locally or remotely.

Migration 073 persists watch intent independently of editable workspace metadata.
Start/stop requires `codebases:write`; status requires `codebases:read`. An explicit
stop hides queued workspace tasks from pending-task polling and rejects their
new claims with 409. Existing running leases may finish or renew. The workspace
lock serializes pause changes with claims, so an in-flight claim either wins
before the pause or sees the paused state. Starting again allows durable queued
work to be discovered. Without an explicit setting, existing worker polling
continues; status distinguishes this using `configured:false`.

Watch status reports durable pending/running counts, the stored interval, and
whether an active worker is registered. Workspace agent status reads the same
watch settings. All Python watch routes and the local polling/execution loop have
been removed. Queued work now requires a registered worker, including for local
execution. Enabling watch mode does not implicitly launch a local agent. This is
an intentional consolidation of execution onto the worker claim/lease protocol.
The unused Python trigger implementation and its Knative dispatch path have also
been removed; Rust trigger admission owns queue and Knative dispatch.

To enable the existing Rust local-agent supervisor at API startup, set
`CODETETHER_LOCAL_AGENT_CONFIG` to an absolute JSON file path:

```json
{
  "executable": "/opt/codetether/bin/codetether",
  "bearer_file": "/run/secrets/local-agent-token",
  "first_port": 4096,
  "last_port": 4127,
  "startup_timeout_seconds": 10,
  "environment": {
    "HOME": "/var/lib/codetether",
    "PATH": "/usr/local/bin:/usr/bin:/bin"
  }
}
```

The JSON file is limited to 64 KiB. Executable and credential paths must be
absolute. The port range may contain at most 1024 ports; startup timeout is
1–60 seconds. Unknown keys and invalid values stop API startup. Credentials are
loaded once, never accepted in HTTP request bodies, and not included in error
messages. The child inherits only the configured environment plus the supervisor's
`CODETETHER_AUTH_TOKEN` and `NO_COLOR`; include any necessary provider configuration
explicitly. Omitting the setting leaves local process startup disabled.

A local session resume can now start the configured binary through the existing
`serve --hostname 127.0.0.1 --port ...` contract. Workspace/port reservations,
readiness checks, monitoring, and cleanup stay with the Rust supervisor.
`POST /v1/agent/workspaces/{workspace_id}/stop` requires workspace-write authority
and stops only this runtime's owned child. It never kills a PID loaded from the
database or adopts a process owned by another API replica. `process_stopped`
distinguishes stopping a child from an already-stopped/not-owned result;
`success` also requires successful ownership-checked database cleanup.

This activates local session-resume supervision. Queued task execution uses
registered workers separately from the supervised interactive session process.
The superseded Python workspace stop route has been removed; bridge shutdown
cleanup remains until its other Python callers are migrated.

The configured local supervisor uses the current native session HTTP contract
from `codetether-session-http`: `GET /api/session/{id}` and
`POST /api/session/{id}/prompt` with `{"message":"..."}`. It verifies the returned
session ID and `metadata.directory` before sending a prompt. Resuming requires
that native session to exist; it does not create a different session under a new
ID. A prompt response must identify the same session and carry a text result.
Dropped or malformed acknowledgments remain uncertain and are not retried.

The current blocking prompt route cannot change agent or model settings. A
requested override must match the stored native session; otherwise the adapter
rejects it before execution. Native session lists are filtered by directory, and
history comes from the verified session document. Legacy `/session` transport
remains only for callers explicitly constructed with the older adapter; the
configured supervisor does not fall back to it. The local process test fixture
now rejects legacy routes and checks bearer authentication on native session
requests. This corrects the earlier fixture's overly permissive 200 responses.

`POST /v1/agent/workspaces/{workspace_id}/message` now forwards a follow-up through
the shared native resume handler. Its JSON body is `{"message":"...","agent":"build"}`;
`agent` is optional and defaults to `build`. The message must be nonblank and at
most 512 KiB. The endpoint resolves the current session from tenant-owned database
state, verifies its workspace binding, and checks the tenant budget before
resuming. Missing or foreign current-session pointers return 409 without sending.

The resolved session is fixed for that request; switching the workspace's active
session concurrently does not silently retarget the message. Local delivery uses
the configured native agent transport. Remote delivery persists the user message
and creates the existing resume task for the owning worker. Responses retain the
resume handler's delivery/error details and include both `workspace_id` and
`codebase_id` on success. Repeated POSTs are separate user messages; uncertain
local delivery is not automatically resent.
The Python workspace-message route, request model, and bridge send method have
been removed.

`POST /v1/agent/workspaces/{workspace_id}/interrupt` performs a hard interrupt of
this API runtime's owned local-agent process. It uses the same authorized
stop-and-reap path as `/stop`, clears the owned port reservation, and reports
`mechanism:"owned_process_termination"`. Persisted conversation history remains;
a subsequent resume can start the configured agent again. In-flight requests to
the killed process lose their connection and retain the existing uncertain-result
handling rather than being automatically replayed.

This operation does not claim to cancel a remote worker. When the runtime owns
no local process for the workspace, interrupt returns 501; when local supervision
is disabled, it returns 503. The current native session HTTP API has no interrupt
endpoint, and worker lease-renewal errors are not execution-stop acknowledgments.
Remote interruption still needs an execution-side cancellation/acknowledgment path.
The integration fixture includes a blocked native prompt to verify that the hard
interrupt actually terminates execution and releases the waiting connection.
The acknowledgment covers the directly owned agent process. It is not a
process-group or remote-worker termination acknowledgment; independently spawned
tool processes require their own lifecycle handling.
The Python workspace interrupt route and bridge interrupt method have been removed.

The agent also exposes `/api/realtime/session/{id}` over WebSocket. Its existing
`{"type":"cancel"}` command cancels the turn started on that same connection.
A new connection must begin with a prompt, so this is not a cross-connection
interrupt endpoint and cannot cancel a turn submitted through the HTTP prompt
route. The API supervisor still uses owned process termination for that case.

`GET /v1/agent/sessions/{session_id}/worker-status` is now served by Rust.
It requires `sessions:read` and a session whose recorded workspace belongs to
that tenant. An explicit conflicting session tenant is rejected; legacy null
session tenants inherit the recorded workspace owner. Missing or foreign
sessions return 404 without contacting Kubernetes. Query parameters and request
bodies are rejected. The response is uncached.

With `KNATIVE_ENABLED=true`, the endpoint uses
`CODETETHER_KNATIVE_KUBE_GATEWAY_ADDR`, optional
`CODETETHER_KNATIVE_KUBE_GATEWAY_TOKEN`, and `KUBERNETES_NAMESPACE` (default
`a2a-server`). No broker configuration is required for this read. It verifies
Service identity and labels, checks observed generation before reporting ready,
and rechecks session ownership and authorization before returning the result.
Kubernetes 404 reports `not_found`; transport errors and invalid observations
return 503 rather than appearing as absence. The Service URL is display data
only. With Knative disabled it reports `disabled` for an authorized session.
Created/activity timestamps come from the persisted session. The former Python
worker-status route and response model have been removed.

`knative_worker::delete` adds the deletion primitive for native worker garbage
collection. Its caller supplies a persisted Service or Trigger UID and an
authorization callback that must recheck session ownership, inactivity, and
outstanding work. Before deletion it reads and verifies the namespace, resource
name/kind, session/tenant/workspace labels, and expected UID. The DELETE uses
both UID and resourceVersion preconditions with foreground propagation, as
specified by Kubernetes [DeleteOptions](https://kubernetes.io/docs/reference/kubernetes-api/definitions/delete-options-v1-meta/)
and [Preconditions](https://kubernetes.io/docs/reference/kubernetes-api/definitions/preconditions-v1-meta/).

A 200/202 DELETE acknowledgment alone does not mean cleanup is complete. A
follow-up read must return a named Kubernetes NotFound response before this
adapter reports `Absent`. Remaining resources, including those with finalizers,
report `Pending`. Ownership changes, version conflicts, gateway failures, and
lost acknowledgments are retained as errors or uncertain outcomes, with no
automatic retries or name-based replacement deletion. Delete the Trigger and
confirm absence before deleting the Service; persistent workspace volumes are
outside this adapter. It does not remove finalizers or force deletion.

The Rust application owns worker cleanup. The Python collector, remaining
Python Knative spawner, Python startup/shutdown hooks, and `kubernetes_asyncio`
dependency have been removed. The rest of the Python application migration is
still in progress. Older deployments running the Python collector must stop it
before enabling Rust cleanup against the same workers.

Enable cleanup explicitly for a deployment using native execution paths:

```sh
export CODETETHER_KNATIVE_GC_ENABLED=true
export CODETETHER_KNATIVE_GC_DISCOVER_LEGACY=true
export CODETETHER_SERVICE_TOKEN_FILE=/run/secrets/codetether-service-token
export KUBERNETES_NAMESPACE=a2a-server
# Configure the actual loopback Kubernetes gateway and its bearer credential:
# CODETETHER_KNATIVE_KUBE_GATEWAY_ADDR
# CODETETHER_KNATIVE_KUBE_GATEWAY_TOKEN
```

The service token must authorize `admin:access`; its verified tenant is the
cleanup scope. One configured identity does not grant cross-tenant cleanup.
The gateway address must be an explicit loopback socket address with a nonzero
port. Startup rejects invalid configuration or denied initial authorization.
The runtime rechecks identity and OPA permission during each cycle and request;
authorization loss stops polling. The runtime owns and joins the timer at
shutdown, interrupting its wait and preventing subsequent gateway requests.

| Setting | Default | Range / meaning |
| --- | --- | --- |
| `CODETETHER_KNATIVE_GC_ENABLED` | `false` | Enable the Rust cleanup timer |
| `CODETETHER_KNATIVE_GC_DISCOVER_LEGACY` | `false` | Also inspect Service inventory and database references |
| `CODETETHER_KNATIVE_GC_INTERVAL_SECONDS` | `3600` | 1–86400 seconds |
| `CODETETHER_KNATIVE_GC_INITIAL_DELAY_SECONDS` | `30` | 0–86400 seconds |
| `CODETETHER_KNATIVE_GC_IDLE_SECONDS` | `86400` | 60–31536000 seconds |
| `CODETETHER_KNATIVE_GC_BATCH` | `16` | 1–64 candidates per pass |

The former Python `GC_ENABLED`, `GC_INTERVAL_MINUTES`, and `GC_MAX_IDLE_HOURS`
settings no longer start a collector. Convert minutes/hours to seconds when
configuring the Rust timer. Running only the Python API no longer runs Knative
cleanup.

Each cycle first recovers journaled cleanup and native provisioning receipts.
With discovery enabled it then runs two additional bounded passes: Kubernetes
Service inventory and stale database session references. These only admit work;
new admissions execute on a subsequent cycle. Reports retain considered,
admitted, pending, progressed, completed, failed, discovered, and adopted counts.
Runtime status retains the cycle count, latest report, and latest error.

Inventory uses Knative Serving v1 and verifies namespace, tenant/session labels,
resource identity, UID, generation, and timestamps. Each page has at most 128
items; a scan has at most 128 pages / 16,384 workers. Continuation tokens are
encoded, and duplicate sessions/tokens, changing collection versions, oversized
responses, and malformed resources fail the scan. HTTP 410 requires a fresh
snapshot, following Kubernetes [list continuation semantics](https://kubernetes.io/docs/reference/using-api/api-concepts/).
Inventory admissions use a deterministic key containing tenant, namespace,
workspace, session, Service UID, and gateway. Reference discovery uses fresh
operation keys and skips sessions with active cleanup records. It accepts only
canonical session Service names and observes both resources even when the
Service is missing from inventory.

Migrations 074–079 provide the durable cleanup journal, interactive-operation
exclusion, gateway binding, orphan status, and nullable resource UIDs. The
journal pins tenant, workspace, session, namespace, gateway, and observed UIDs.
Reusing an operation key with different resource identity conflicts. NULL UIDs
mean verified absence; a resource appearing later blocks cleanup and is never
deleted by that absence record. Older records without a gateway binding require
explicit reconciliation before execution.

Admission serializes with native task/trigger creation using the workspace
lock. It checks session ownership and idle age and excludes unfinished tasks,
provisioning, and active/uncertain interactive operations throughout the
workspace. A terminated session with a recorded Service reference bypasses the
age requirement, but not these exclusions. Reactivation restores the idle
requirement. Native resume and follow-up requests record interactive operations
before execution; failed responses and crashes retain uncertainty until
reconciled. Direct agent clients outside this admission path are not coordinated
by the database exclusion.

Cleanup advances through `admitted`, `trigger_deleting`, `trigger_absent`,
`service_deleting`, and `completed`. A deleting marker commits before external
I/O. Recovery after that marker is read-only: it observes the pinned resource
rather than repeating a possibly completed DELETE. An uncertain outcome retains
the exclusion until confirmed absence. A crash before the DELETE can therefore
require explicit reconciliation if the resource remains. Both resources must
be confirmed absent before completion atomically marks the session worker
terminated and clears its Service reference. Persistent volumes and finalizers
are not forcibly removed.

Orphan cleanup requires global absence of the session and rejects a surviving
workspace owned by another tenant. It retains Kubernetes identity checks and
excludes unfinished workspace work. Existing journal records can be promoted to
orphan cleanup when their session disappears, preserving UIDs, phase, and
uncertainty. A recreated session blocks execution regardless of age or tenant.
Because absent rows cannot be row-locked, each orphan admission/execution stage
acquires `SHARE ROW EXCLUSIVE` locks on `workspaces` and `sessions`, with a
five-second acquisition timeout. Ordinary reads continue; writes to those
tables wait during the bounded stage. Orphan completion updates only the journal.

`GET /v1/agent/tasks/stuck` now runs in Rust with verified tenant scope and OPA
`tasks:read`. It lists running tasks whose `started_at` precedes the request
snapshot by `timeout_seconds` (default 300, range 1–604800). This is an inspection
view, not evidence that a worker has stopped heartbeating, and does not mutate
or requeue tasks. The Python listing endpoint is removed. Native manual and
scheduled recovery are documented below.

Responses retain `timeout_seconds`, `count`, and `tasks`, and add `limit`,
`offset`, and `has_more`. Pagination defaults to 100, allows at most 200 rows,
and uses `started_at,id` ordering. Offset is bounded to 1,000,000. Unknown,
duplicate, or invalid query parameters return 422; oversized rows/pages return
413. Stored malformed attempt counts fall back to 1 instead of breaking the
whole listing. Results exclude prompts and return `Cache-Control: no-store`.

`POST /v1/agent/tasks/{id}/requeue` now runs in Rust under tenant-scoped
`tasks:write`. It accepts no body or query parameters. Only running or failed
tasks can be retried; missing/foreign tasks return 404 and conflicting states
return 409. Active Knative cleanup blocks new execution. Tenant spending checks
and a final authorization check run before commit.

Supply `Idempotency-Key` to retry the same request safely; otherwise an operation
key is generated. `X-CodeTether-Operation-Id` reports the key. Migration 080
records the response atomically with the task transition. Reusing a key for
another task conflicts; replay returns the same run ID without resetting a task
that has since started again. An uncertain commit returns 503 and must be
reconciled by repeating the same key, rather than issuing a fresh retry.

Requeue cancels the old active run and clears its lease, creates a fresh queued
run, and resets the task to pending with an incremented attempt count. Old-run
completions cannot complete the new attempt. This fences persistence; it does
not forcibly stop the old worker's external process. The new run retains the
previous owner, automation/template, routing/model, timeout, priority, and
notification settings. Checkpoints/results remain in the old run history;
manual requeue starts a fresh attempt. A task without run history receives a
new queued run. Multiple active runs, conflicting tenants, or malformed attempt
metadata are rejected instead of being silently overwritten. Notifications
occur only after confirmed commit; failures are reported in the response header.

The Python manual-requeue handler is removed. Automated recovery uses the
shared Rust sweep documented below.

`POST /v1/agent/tasks/stuck/recover` now executes a bounded Rust recovery sweep
under tenant-scoped `tasks:write`. It accepts no body or query parameters.
`TASK_STUCK_TIMEOUT_SECONDS` defaults to 300 (1–604800), `TASK_MAX_ATTEMPTS` to 3
(1–100), and `TASK_REAPER_BATCH` to 100 (1–100). Invalid operator configuration
returns 503. The Python manual-recovery handler and background reaper are
removed. GitHub failure-comment integration remains to be migrated.

Candidate selection is advisory. Each independent transaction locks the worker
before the task, then rechecks task age, last task update, worker heartbeat,
active run lease, and run heartbeat. A fresh heartbeat or lease prevents
recovery. If the worker disappears between observation and locking, recovery skips that
attempt and re-observes on a later sweep. Lock acquisition has a five-second
timeout. Multiple active runs or inconsistent ownership are
rejected. Revoked authorization rolls back the current task transition.

Below the attempt limit, recovery checks workspace ownership, cleanup exclusion,
and tenant spending permission before creating a fresh queued run. Existing
routing, ownership, timeout, and notification settings are retained. A checkpoint
within its original execution deadline is copied together with that deadline;
`resume_attempt` increments without extending the original timeout. Otherwise
the retry starts fresh. The old active lease is revoked. At the attempt limit,
the task and its active run become failed and pending decision audits settle.

The response retains `success` and `stats`, adding skipped counts and an
`uncertain` flag. A confirmed transition is published only after commit. Each
task commits separately, so earlier successes survive later failures. Unknown
commit outcomes stop the sweep and return 503; reconcile stored state before
further recovery. This endpoint does not itself start the periodic reaper.

Set `CODETETHER_TASK_REAPER_ENABLED=true` and an absolute
`CODETETHER_SERVICE_TOKEN_FILE` to start the Rust periodic reaper. The verified
service identity must have `tasks:write`; its tenant and user remain pinned
throughout the worker's lifetime. `TASK_REAPER_INTERVAL_SECONDS` defaults to 60
and accepts 1–86400 seconds. The first sweep waits 10 seconds. Recovery timeout,
retry limit, and batch size use the settings documented above. Invalid settings
or initial authorization fail application startup. The Python startup/shutdown
hooks and `task_reaper.py` have been removed; this is the sole recovery daemon.

Manual and scheduled recovery share one sweep implementation. Shutdown
interrupts the timer's wait and denies subsequent mutations; the runtime joins
the worker. Revoked/changed credentials or uncertain commits halt polling while
retaining the last report. Other failures remain visible and may retry on the
next tick.

`GET /v1/agent/reaper/health` is now served by Rust under `tasks:read`. It reports
only the caller tenant's reaper in the current process, including active/running
state, interval, timeout, retry limit, cycle count, and last-run statistics. A
missing worker reports `not_running`, rather than claiming a global reaper is
healthy. The Python health handler and background reaper have been removed.
GitHub task-failure comments are an outstanding integration gap: removing the
old daemon also removes its call to the Python GitHub terminal hook. The
GitHub App workflow has not cut over and must supply a Rust completion path
before the full application migration can be declared complete.
Failure recovery now creates a terminal run when no active run exists, including
legacy tasks without run history. A valid email destination from the latest run
or task metadata is persisted in the same transaction for the durable Rust email
worker. Invalid destinations are omitted; they do not block recovery. Repeating
recovery does not create another terminal run. For an existing active run,
failure starts a fresh email/webhook notification event and invalidates claims
from earlier needs-input events. Existing destinations are preserved, missing
email destinations fall back to task metadata, and legacy null tenant IDs are
bound to the locked task's tenant. GitHub/Forgejo completion hooks remain to be
migrated.


Forgejo publication bindings can opt into standalone terminal lifecycle with
`"terminal_lifecycle": true` alongside `tenant_id`, `task_id`, `repository`, and
`remote_task_id` in `CODETETHER_FORGEJO_PUBLICATION_FILE`. It defaults to false.
After publishing the transcript, the Rust worker rechecks current ownership and
requires `tasks:write` before PATCHing completed, failed, or cancelled status,
result, and error to the bound Forgejo task. Nonterminal tasks still publish only
session linkage. Tasks marked `temporal_orchestrated` retain workflow-owned
status even when this option is enabled. Only an absent or boolean false marker
permits standalone lifecycle publication; malformed markers fail closed.
This implements lifecycle projection, not the remaining review/fix handoffs,
Temporal terminal signals, or issue comments.

The Rust Forgejo comment transport (`forgejo::comments`) preserves the existing
`codetether-forgejo-terminal:<task-id>` marker. It scans numbered pages through
an empty page rather than treating a short page as complete; Forgejo can cap the
requested page size. Scans are bounded to 100 pages and reject repeated IDs,
multiple matching markers, malformed responses, and failed requests. Each
request invokes the caller's authorization check. POST requires a 201 response
with a positive comment ID and the exact submitted body; ambiguous results are
reported as `OutcomeUnknown` without an automatic retry.

This follows [Forgejo's pagination contract](https://forgejo.org/docs/latest/user/api/usage/).
The transport requires durable delivery tracking. Its caller must
persist delivery intent and serialize attempts before posting: scanning alone
cannot guarantee duplicate-free delivery across concurrent writers or an
uncertain prior POST. Review/fix handoffs remain migration work.

`postgres::forgejo_terminal::deliver` now wraps the comment transport with a
PostgreSQL delivery record (migration 081). It locks and verifies the terminal
task, repository, remote task, issue, tenant, and standalone workflow ownership.
The caller must verify its service identity and authorize `tasks:write` through
the supplied callback. Destination, gateway, and body are immutable for each
tenant/task delivery. Intent commits before remote I/O; only that first invocation
may POST. A repeated invocation can recover a visible marker or replay a confirmed
receipt, but an absent marker after an uncertain attempt remains uncertain.
Authorization is checked again before every remote request and receipt write.
Set `"terminal_issue": 9` on a Forgejo publication binding to enable terminal
comments on issue/PR 9. The issue must match the task metadata; the destination
is never taken from a task-supplied URL. The runtime verifies the service identity
and `tasks:write` before reading, sending, and confirming delivery. Comments run
after successful transcript/lifecycle publication. They report completed, failed,
or cancelled status without claiming review, CI, or merge success. Active and
Temporal-owned tasks are skipped. Review/fix follow-ups and Temporal signals
still require migration.

Rust's `temporal::Client` implements Temporal's existing
[`SignalWorkflowExecution` HTTP binding](https://github.com/temporalio/api/blob/main/temporal/api/workflowservice/v1/service.proto).
It targets `/api/v1/namespaces/{namespace}/workflows/forgejo-agent-task-{id}/signal/task_terminal`
and sends the existing Python `ForgejoTaskTerminalSignal` fields as a single
`json/plain` payload with standard Base64 byte encoding. Empty verdicts remain
strings. The transport accepts only terminal statuses and known stage/verdict
values, uses an explicitly configured loopback HTTP frontend/TLS gateway with a
bearer credential, and checks authorization immediately before sending. The
Temporal gRPC port is not an HTTP endpoint.

Callers must persist the request ID and exact payload before sending and reuse
both on retries. The transport makes one attempt; ambiguous responses remain
`OutcomeUnknown`. A successful response means server acceptance, not workflow
processing. Replacement of the Python Temporal workflow/activity workers remains unfinished.

`postgres::temporal_signals::deliver` adds durable terminal-signal tracking in
migration 082. It requires a trusted namespace/gateway, a pinned execution run
ID, and a task projection supplied by the trusted caller. It checks the current
tenant, Forgejo repository/task binding, Temporal ownership, stage, status,
session, head SHA, and PR number. The caller authorizes `tasks:write`; delivery re-derives the complete projection
from current task evidence and rejects mismatches.

The request ID, payload, and destination commit before network I/O. An uncertain
response leaves the signal pending; retry uses the same request ID, payload, and
execution run. Changed projections or destinations conflict instead of silently
changing the event. Accepted receipts replay locally with fresh authorization.
Authorization and task state are rechecked immediately before sending and before
recording acceptance. The runtime worker can project and deliver signals using the binding settings
below. Python workflow/activity execution and the other completion hooks still
require migration.


To enable Temporal signals for a Forgejo publication binding, add:

```json
"temporal": {
  "address": "127.0.0.1:8233",
  "namespace": "default",
  "run_id": "the-existing-temporal-execution-run-id",
  "token_file": "/run/secrets/temporal-token"
}
```

The address must be an HTTP frontend or local TLS gateway, not a gRPC port.
The token file must be absolute; the worker reloads it each sweep. After
successful transcript publication, Temporal-owned terminal tasks are projected
from database fields and delivered using the durable request record. The
existing service credential is reverified and must have `tasks:write` for the
task tenant. Unknown stages, active tasks, and non-Temporal tasks are skipped.
Review verdict parsing preserves explicit-label, line, and fallback precedence;
208 checked-in cases were generated from the Python reference implementation.
Missing verdicts produce an empty string. Prompts, transcripts, and raw review
results are not included in the signal. `review_owner` remains false, matching
the original task-completion hook.

`forgejo::pull_request` reads a PR from the configured repository and validates
its number, state, branch, and 40- or 64-character Git object ID. The request is
read-only and invokes authorization before contacting Forgejo.
`forgejo::review_handoff::prepare` turns a completed code/fix task plus that
snapshot into a review-task draft. It binds the parent, workspace, routing,
repository, PR number, and head SHA, rejects unchanged fix heads, and excludes
unrelated source metadata. Repository title/body are explicitly marked as
untrusted evidence in the prompt. Temporal-owned and review-owner tasks remain
under their existing orchestrator.

This is handoff preparation, not task admission. The admission service below now creates the queued task/run atomically.
Additional review evidence, PR discovery/creation, and review-owner orchestration
still need migration before retiring Python's review-task creation path.


`postgres::forgejo_review_admission::admit` creates a pending review task, queued
run, and migration-083 admission record in one transaction. It serializes tenant
admission, checks the parent and workspace, enforces budget/user quota and cleanup
fences, and verifies a pinned worker belongs to the tenant. Model, priority,
timeout, agent target, and required capabilities are carried into the run.
Identical requests for the same work key return the existing task; changed
requests and unjournaled legacy duplicates conflict. Authorization must cover
the supplied parent/workspace pair and is rechecked before commit. Callers may publish or wake workers only after a confirmed commit.


A Forgejo publication binding can enable Rust review/fix handoffs:

```json
"review": {
  "number": 9,
  "model": "provider:model",
  "priority": 7,
  "timeout_seconds": 3600
}
```

After transcript publication, the worker verifies its pinned service identity,
`tasks:write`, automation permission, and write access to the task workspace.
For a completed standalone code/fix task it reads the configured PR, admits the
review atomically, then publishes the committed task and wakes matching workers.
A completed review requesting changes admits and dispatches a fix against the
same open PR head. A completed fix must advance the head before another review.
A lost wakeup does not lose the queued run; later sweeps replay admission and
retry notification for pending tasks. Temporal/review-owner tasks are skipped.
This currently requires a known PR number and does not create PRs, request human
reviewers, or request review-owner orchestration.


For bindings with review handoff enabled, the publisher follows the chain of
review/fix children recorded in the admission journal. Before each hop, Rust
verifies both tasks and workspace access, PATCHes the bound Forgejo task with
the child ID/head/branch/state, and records the acknowledged gateway in
migration 084. Unknown receipts are retried as the same idempotent handoff.
Multiple children, cycles, invalid stage transitions, chains exceeding 128 hops,
or a changed acknowledged gateway require reconciliation;
they are not silently selected. A queued child without a session is left queued,
with notification retried on later sweeps. Once it has a session, publication
uses the child's transcript and no longer resets the remote task to the parent.

The native fix-handoff draft builder preserves the five-attempt-per-head limit,
requires a completed `CHANGES_REQUESTED` review against the current open PR head,
and rejects active/duplicate fixes and externally owned workflows. It copies
only the routing metadata needed by the next task. The native `admit_fix` entry
point reads that history under the tenant admission lock and creates the build
task, queued run, and admission receipt in one transaction. It shares billing,
quota, worker-ownership, and authorization checks with review admission. The
existing `forgejo_review_admissions` journal stores both kinds of handoff,
distinguished by workflow stage and work key. Retries return the original
attempt; altered review evidence or options conflict. Completed legacy fixes
count toward the five-attempt limit, and active fixes prevent a second review
from starting overlapping work. The publication worker dispatches committed
fixes and follows their sessions on later sweeps. Review-owner orchestration
remains separate migration work.

Native PR review transport now renders the existing review-task marker and
verdict body, pins `commit_id`, and uses Forgejo's `APPROVED`, `REQUEST_CHANGES`,
and `COMMENT` events. It scans bounded pages through an empty page and verifies
matching body, head, and event before accepting an existing review. Creation
requires HTTP 200 and an exact receipt. A confirmed HTTP 422 own-PR rejection
is returned separately so orchestration can persist a switch to `COMMENT`;
transport never automatically repeats a POST after an uncertain response.
Migration 085 records durable review delivery intent, including body, head,
requested and actual event, destination, and receipt. The native delivery path
rechecks task ownership and the rendered review before every request and before
recording acceptance. Retries of uncertain writes only reconcile remote reviews;
absence never authorizes another POST. A confirmed own-PR rejection durably
enables one COMMENT fallback, claimed by a later invocation.

The publication worker now delivers formal reviews before admitting fixes.
It first checks that the configured PR is open at the reviewed head, then
publishes the review with fresh service, policy, and workspace checks. Changes
to the review result or error during publication or admission cause a conflict.
Approved and blocked reviews are also published, but do not start a fix. An
uncertain publication or a pending COMMENT fallback leaves the review task as
the active task for a later sweep; no fix is admitted until delivery is confirmed.

The wire contract was checked against Forgejo's upstream
[review types](https://codeberg.org/forgejo/forgejo/src/branch/forgejo/modules/structs/pull_review.go)
and [review handlers](https://codeberg.org/forgejo/forgejo/src/branch/forgejo/routers/api/v1/repo/pull_review.go).

The native review-owner evidence module now splits UTF-8 diffs without losing
bytes, using the existing 20 MB diff limit, 160 KB chunk limit, and 128-chunk
capacity. Chunk SHA-256 hashes and boundaries are checked against fixtures
produced by the Python implementation. Prompts include the exact chunk and
require its hash in the result. Result validation requires exactly one matching
acknowledgement, a nonempty summary, a supported verdict, and consistent blocking
findings. Duplicate JSON keys and excessive malformed-output scanning fail
closed. Snapshot persistence and owner orchestration still
need to be connected to this module before the Python owner can be removed.

Native diff capture now checks the PR before and after the download, rejecting
drafts, closed PRs, changed heads, and changed base commits. It returns the
complete diff hash, byte count, and validated chunks; failures return no partial
capture. Every request invokes the caller's authorization/pause check. Raw diff
downloads have an explicit 20 MB ceiling, enforced for content-length, chunked,
and connection-close response framing. Other local HTTP calls retain the
existing 1 MiB response ceiling.

Complete review evidence capture now includes the combined CI statuses for the
reviewed commit. The reader scans through an empty page and verifies a stable
total count, matching commit SHA, unique status IDs, and unique contexts. It
rejects partial or inconsistent pages. CodeTether's own status contexts are
excluded only after validation and counting. A final PR check rejects head or
base changes during CI capture. The returned context preserves the Python
review-owner fields, including complete diff hash/size and CI evidence.
This uses Forgejo's existing
[combined-status handler](https://codeberg.org/forgejo/forgejo/src/branch/forgejo/routers/api/v1/repo/status.go);
no new wire protocol is introduced.

Native review snapshots now use the existing `forgejo_review_snapshots` format
with an explicit tenant binding added by migration 086. Existing rows inherit
their owner task's tenant; unbound rows cannot be read through the native path.
Save/load lock and authorize the current owner and verify repository, PR number,
head, sequential chunk indices, byte counts, every chunk hash, and the complete
diff hash. Each chunk is transferred separately within one transaction, so a
20 MB snapshot does not require increasing the PostgreSQL value limit. Repeated
saves must match the immutable context and chunks exactly. A cancelled owner
cannot create a new snapshot. CI refresh belongs in current owner metadata, not
in the immutable snapshot. Review-owner activities still need to use this path.

The native review preparation service now joins capture and snapshot storage.
It waits for competing legacy review/recovery tasks in the same tenant, requires
an explicitly configured safe-review worker, and rechecks the owner before each
remote request. First preparation persists complete evidence before checkpointing
the owner. Repeated preparation reuses the immutable diff, refreshes CI between
PR-head checks, and records current context plus a compact chunk manifest in
owner metadata. Tenant admission locking protects the final active-work check
and checkpoint; stale attempt numbers are rejected. The service requires a caller
that supplies verified authorization and pause checks. Runtime activity wiring,
chunk dispatch, and aggregate completion are still pending.

Native chunk admission now creates a prepared review task, queued run, and
migration-087 deduplication record atomically. The admission identity is the
owner, attempt, chunk index, and immutable chunk hash. It checks the stored
snapshot and prepared context, tenant/user/workspace ownership, billing, quota,
and the configured worker's `review-readonly` capability. Tasks use the existing
`plan` agent type, four-step metadata limit, and 1,800-second timeout. At most two
chunk tasks may remain active per owner. Concurrent retries return the same
committed task/run; changed request details conflict. Post-commit wakeup and
runtime activity wiring remain separate work.

The runtime now exposes authenticated `prepare_forgejo_owner` and
`dispatch_forgejo_chunk` entry points for native owner activities. Both pin and
reverify the signed service identity, enforce task policy and workspace write
permission, and honor `FORGEJO_AUTOMATION_PAUSED_PRS` on authorization checks.
Chunk dispatch also checks the current PR head, binds the billed user to the
verified identity, and rechecks the owner attempt before post-commit publication
and worker wakeup. Failed wakeup leaves the committed run queued; retries reuse
the same task/run and retry notification. These are internal runtime methods;
owner scheduling, cancellation, and aggregation still need to call them.

Native chunk observation now validates the current owner attempt, admission
record, tenant, repository, PR, chunk index, and immutable snapshot hash before
accepting a result. Only a completed task with a valid exact-hash acknowledgement
can yield APPROVED or CHANGES_REQUESTED. Failed, cancelled, malformed, or unknown
outcomes are BLOCKED; active tasks remain pending. Valid output is checkpointed
transactionally, and stale cached output is removed when the current result no
longer validates. The runtime entry point also checks the live PR head, operator
holds, and permissions on both owner and chunk. Aggregate review completion and
owner scheduling still remain to be connected.

Native aggregate evaluation now derives the required chunk set from the immutable
snapshot and current-attempt admission journal. It locks the owner and each
child while reauthorizing access, checks ordered complete coverage, and reparses
live results against the stored hashes. Missing, unfinished, or invalid results
produce BLOCKED; cached output cannot supply approval. Valid BLOCKED verdicts
take precedence over CHANGES_REQUESTED, which takes precedence over APPROVED.
The report includes the covered task IDs, complete diff hash, and findings.
Oversized aggregate findings block the report instead of being silently dropped.
This evaluates evidence only; owner finalization and remote aggregate publication
remain separate work.

Native `stage_forgejo_review` now binds a decision to the tenant, owner,
attempt, repository, PR, and head after checking the live PR and permissions.
The decision and complete evidence summary are committed atomically; identical
retries are accepted, changed decisions conflict, and authorization revoked at
commit time leaves no decision. Chunk admission stops for a staged attempt.
The owner remains working with a pending decision until remote publication is
implemented and acknowledged. Owner scheduling and final publication remain
unfinished.

Native `publish_forgejo_owner_review` publishes the frozen aggregate as a
Forgejo COMMENT review with the existing owner-and-attempt marker. It persists
the gateway and posting intent before network writes, rechecks authorization
and the bound PR head before each review request, and records the exact remote
receipt. An ambiguous POST is reconciled by a complete paginated read; absence
does not authorize another POST. Confirmed receipts replay without network
traffic, while cancelled owners and changed destinations are rejected.
Evidence over the review body limit is rejected rather than truncated.

This completes the owner review-comment delivery step only. The decision stays
pending and the owner stays working until commit-status delivery and final
owner completion are implemented; scheduler integration also remains.

Native `finish_forgejo_owner` now completes a staged owner after its review
receipt exists and the matching commit status has been acknowledged. It uses
the existing `CodeTether / Harvester Review` context: APPROVED maps to success;
CHANGES_REQUESTED and BLOCKED map to failure. The status intent and target URL
are durable. Lost responses are reconciled against the current combined status,
never superseded history. Completion atomically records the status receipt,
published decision, owner result, verdict metadata, and terminal state.
BLOCKED owners fail with `review_blocked`; the other two verdicts complete.
Current PR head, gateway binding, tenant, owner attempt, and authorization are
checked throughout. Completed attempts can replay their receipt locally.

The status transport follows Forgejo's
[status handler](https://codeberg.org/forgejo/forgejo/src/branch/forgejo/routers/api/v1/repo/status.go)
(POST returns 201) and
[API schema](https://codeberg.org/forgejo/forgejo/src/branch/forgejo/templates/swagger/v1_json.tmpl)
(request `state`, response `status`). Owner activity entry points now cover
preparation through finalization; scheduling, cancellation, and pending-status
publication still need integration before removing the Python owner workflow.

Native `cancel_forgejo_owner` now cancels current-attempt chunk tasks from the
admission journal, rather than trusting caller-supplied IDs. Owner and child
scope checks, active run cancellation, lease revocation, decision invalidation,
and the owner transition share one transaction. Completed/failed chunks remain
unchanged. A keep-owner cancellation leaves the owner available to publish a
blocked result; both cancellation modes fence further chunk admission for that
attempt. Full cancellation marks pending decisions cancelled. Published terminal
owners are not overwritten.

The authenticated runtime checks permissions on the owner, workspace, and every
chunk. An automation pause does not prevent an authorized cancellation. Task
notifications happen after commit, and retries can re-send them if publication
failed. Local cancellation does not claim a remote status was posted; the
owner progression worker publishes and reconciles that status separately.

Native `advance_forgejo_owner` now connects the owner activities into one
restartable progression tick. It derives progress from the immutable snapshot,
admission journal, live chunk results, and staged decision. It prepares missing
evidence, drains each batch before admitting at most two more chunks, retries
pending-task notifications, cancels remaining chunks after a blocked result,
then stages, publishes, and finalizes the decision. Staged publication resumes
without dispatching more work; completed owners return their recorded verdict
without network writes. Caller credentials and resource permissions are
rechecked by each activity.

This is the progression entry point, not a background scheduler. Owner creation,
scheduled ticks, durable deadlines, retry signals, pending/cancelled commit
statuses, and legacy-workflow cutover still remain.

Native `ensure_forgejo_owner` now verifies the live PR head and creates the
aggregate owner under the authenticated tenant and workspace. Concurrent
deliveries attach to one record; retries preserve its current status. A matching
legacy identifier already bound to a different tenant or workspace is rejected,
not reassigned. Authorization is checked before insertion and again before
commit. The progression integration now starts from this entry point instead of
a manually inserted owner.

Task and workflow identifiers retain the Python derivation: URL-namespace UUIDv5
for the task and the existing SHA-256 workflow suffix. UUIDv5 follows
[RFC 9562 section 5.5](https://www.rfc-editor.org/rfc/rfc9562.html#section-5.5);
the private SHA-1 implementation is only for identifier compatibility, not
authentication. Python-generated ASCII and Unicode fixtures verify parity.
Owner creation does not yet schedule ticks, enforce repository opt-in, or cancel
older heads; those remain responsibilities of the pending scheduler integration.

Native progression now requires an acknowledged pending commit check before
dispatching chunks. The check retains the existing context and description
(`CodeTether / Harvester Review`, `Complete diff review in progress`).
Its intent, bound gateway/head/target, and receipt are durable per attempt.
Uncertain writes are reconciled against the current combined status; an absent
receipt never authorizes a blind second POST. Replays verify the live PR head,
then reuse the recorded receipt. Cancelled attempts and staged decisions reject
pending publication. The application worker schedules these progression ticks.

Owner progression now persists preparation and execution start times per attempt.
Repeated ticks and process restarts do not extend the 30-minute preparation/wait
budget or three-hour execution budget. Preparation expiry stages a fixed
`review_legacy_drain_timeout` blocked decision even when no snapshot exists;
execution expiry cancels the owner and admitted work. The preparation timeout
path never accepts arbitrary error text or creates an approval. Timestamps begin
when the native progression first handles the attempt. Staged publication is
allowed to finish independently of these execution budgets.

The application worker enforces deadlines, activates retry signals, cancels
older heads, and publishes cancellation status for the current open head.

Native retry requests now persist a monotonically increasing requested epoch.
Activation consumes that epoch once and starts the next attempt only after the
owner is terminal and no child task or run remains active. Concurrent activators
cannot start duplicate attempts. Previous decisions, receipts, deadlines, chunk
journals, and the immutable diff snapshot remain intact. The owner returns to
preparation with completion fields cleared so CI context is refreshed before
new chunks are admitted.

Both retry runtime entry points verify the current PR head and permissions.
The progression integration covers a second attempt reusing the original diff.
The scheduler also handles settled CI retries, the retry window, older-head
cleanup, and current-head cancellation status.

The application-owned Forgejo worker can now schedule review owners directly.
Add `review_owners` to the file selected by
`CODETETHER_FORGEJO_PUBLICATION_FILE`:

```json
{
  "address": "127.0.0.1:3000",
  "forgejo_token_file": "/run/secrets/forgejo-token",
  "service_token_file": "/run/secrets/review-service-token",
  "interval_seconds": 15,
  "bindings": [],
  "review_owners": [
    {
      "tenant_id": "tenant-id",
      "workspace_id": "workspace-id",
      "repository": "owner/repository",
      "pr_number": 9,
      "worker": "read-only-review-worker",
      "model": "provider:model"
    }
  ]
}
```

These entries explicitly enroll PRs. Each serial tick reads the current PR,
cancels obsolete live owners within the configured tenant/workspace, creates or
attaches to the current owner, activates an eligible retry, and advances review
work. Closed PRs cancel live owners in that scope. Empty publication bindings
are allowed when owner jobs exist. Duplicate PR enrollment and overlapping
legacy review jobs are rejected.

Credentials are reloaded between jobs; service identity is pinned at startup
and revocation stops the worker. A deferred PR does not prevent other enrolled
PRs from receiving ticks. Shutdown uses the existing worker wakeup and join.
The existing application startup loads this configuration after migrations.

This supplies background scheduling for explicitly enrolled PRs. Recovery
coding workflows still require migration before removing the Python
review-owner integration.

Scheduled owner reviews now use the existing
`FORGEJO_AUTO_MERGE_REQUIRED_CHECKS` repository mapping to trigger CI-based
retries. Missing or malformed policy disables automatic CI retries. CodeTether
checks are excluded; every remaining required check must be settled
(success, failure, error, or warning). Pending, skipped, missing, or duplicate
checks do not trigger a retry.

Only failed BLOCKED owners qualify, and an active recorded recovery writer
defers the retry. The current result must differ from the CI evidence already
reviewed. A durable per-owner result signature and the retry signal commit
together, preventing a crash between deduplication and enqueueing from losing
the retry. A previously signaled result is not signaled again. Live PR binding
and authorization are rechecked around the complete status scan.

Recovery coding workflows remain to be migrated.

Review retry eligibility now expires seven days after the owner's recorded
completion time. Finalization records that time atomically with the result;
reconciliation and CI-history updates do not extend it. Explicit retry requests
outside the window are rejected, while scheduled activation and automatic CI
retry checks leave expired owners unchanged. A new attempt clears the previous
completion time.

The migration fills missing completion timestamps only for existing terminal
review owners, using their last update/creation time. Existing completion times
are preserved; records with no usable time are not treated as freshly completed.

The native owner worker now publishes an error check after full owner cancellation,
including execution timeout: "Review cancelled; no approval issued". Pending and
cancelled checks have separate durable receipts for each attempt. An uncertain
POST is reconciled by reading Forgejo and is never blindly repeated. Publication
requires the same open, ready PR head, current attempt, cancellation fence, and
current authorization; completed reviews cannot be overwritten through this path.
Cancelling chunks while keeping their owner active does not publish cancellation:
that owner still proceeds to its blocked review result.

Signed review-event intake now has a native runtime entry point,
`accept_forgejo_review_event`. It follows the existing
[Forgejo webhook protocol](https://forgejo.org/docs/latest/user/repository/webhooks/):
HMAC-SHA256 over the exact request body, with Forgejo or Gitea signature/event
headers. Duplicate or conflicting headers are rejected. It supports review
creation/synchronization, explicit review requests, and closure; bot-authored
review requests are ignored.

The endpoint binding supplies the tenant, repository, workspace, worker, and
model. Intake verifies service identity and automation/workspace authorization
before atomically persisting enrollment and an immutable event receipt. Receipt
identity uses the signed body digest, so replacing an unsigned delivery ID cannot
trigger another retry. Replays return the existing receipt; changing the binding
for an enrolled PR requires explicit reconciliation instead of silently moving
its work.

The Rust HTTP runtime exposes this intake at `POST /v1/webhooks/forgejo`.
The review scheduler consumes these receipts when the repository is configured
as described below. Other Python webhook workflows still require migration.

Set `CODETETHER_FORGEJO_WEBHOOK_FILE` to an absolute path containing:

```json
{
  "signing_secret_file": "/run/secrets/forgejo-webhook",
  "service_token_file": "/run/secrets/codetether-service",
  "repositories": [
    {
      "tenant_id": "tenant-id",
      "repository": "owner/repo",
      "workspace_id": "workspace-id",
      "worker": "safe-reviewer",
      "model": "provider:model"
    }
  ]
}
```

The route reloads configuration and credential files on every request, allowing
rotation without restarting the process. Configure the matching webhook secret
in Forgejo. Duplicate repository bindings, relative secret paths, and unknown
configuration fields are rejected. An absent configuration returns HTTP 503;
invalid signatures return 401; unenrolled repositories or rejected service
permissions return 403. HTTP 200 with `accepted: true` means the event was durably
queued, not that review execution finished. Exact replays return
`duplicate: true`. Other signed event types are acknowledged as ignored; issue
mentions, status events, and agent-control routing are not migrated by this
review-intake endpoint.

To schedule webhook-enrolled PRs, add `review_repositories` to the file selected
by `CODETETHER_FORGEJO_PUBLICATION_FILE`:

```json
{
  "address": "127.0.0.1:3000",
  "forgejo_token_file": "/run/secrets/forgejo-api",
  "service_token_file": "/run/secrets/codetether-service",
  "interval_seconds": 15,
  "bindings": [],
  "review_repositories": [
    {
      "tenant_id": "tenant-id",
      "workspace_id": "workspace-id",
      "repository": "owner/repo",
      "worker": "safe-reviewer",
      "model": "provider:model"
    }
  ]
}
```

These bindings must match the inbound webhook configuration. The scheduler scans
persisted enrollments in pages of 50, advances through PR numbers, and wraps to
the beginning after the final page. It checks the current Forgejo PR before
creating an owner or cancelling an older head. An enrollment remains scheduled
after its triggering receipt is consumed, including across process restarts.

Each open-head tick consumes at most 100 receipts. Receipt completion and any
explicit retry signal commit together. Duplicate receipts cannot request another
attempt. A retry request only queues a new attempt for a terminal, non-approved
owner within its seven-day retry window; active owners continue their current
attempt. Closed PRs cancel live owners and drain receipts without starting
another review. Per-PR failures are deferred independently. Static
`review_owners` and repository enrollment scheduling cannot overlap for the same
repository in one configuration.

The native recovery planner now ports the review-owner recovery decision rules.
Only terminal blocked/changes-requested reviews are candidates; infrastructure
and empty-diff failures are classified for operator input. A blocked chunk must
have freshly validated blocked evidence before it can justify a repair.

Planning requires the existing managed issue request, matching tenant, native
request ID, fix operation, issue number, current PR branch/head, and same-repository
head. Cancelled requests, active or duplicate recovery attempts, and the
three-recovery limit prevent a new draft. The writer workspace comes from the
managed source and may differ from the reviewer's workspace; admission must
authorize it independently.

Drafts retain the existing recovery work key and persistent-workspace capability.
Feedback is encoded as a JSON string, bounded after encoding, and kept separate
from the repair instructions. Credentials and arbitrary API destinations are not
copied from source metadata. This planner is not yet wired to recovery admission:
live source lookup, native execution ownership, atomic task/run creation,
dispatch, and outcome reconciliation still require migration.

Recovery writer observation now uses the existing native Forgejo task endpoint.
It reads the current PR, reads the configured native task, then reads the PR
again. The native ID, fix operation, issue number, branch, and task state must
match; both PR snapshots must be open, ready, from the same repository, and at
the same expected head and base. Each request rechecks the caller's authorization.
The resulting observation can feed the recovery planner, which independently
checks its managed source and tenant binding.

This observation does not acquire native execution ownership and is not a
dispatch receipt. Recovery admission must still acquire ownership and revalidate
the observations before committing a coding task.

Native recovery admission now has a transactional issue-ownership helper,
`forgejo_execution_ownership::run`. It uses the existing
`forgejo-inbox:{api_base}:{repository}:{issue}` PostgreSQL advisory-lock key.
The transaction lock conflicts with the Python inbox's session lock, and is
released by commit, rollback, or connection loss. Admission effects must use
the supplied connection; external dispatch happens only after confirmed commit.

For retries after the first attempt, the helper rejects requests superseded by
a newer actionable native inbox receipt. Ordering retains the existing
`received_at, delivery_id` tie-break, and an absent own receipt cannot bypass a
newer actionable request. Authorization and pause checks remain mandatory
callbacks before locking, before admission, and before commit.

Migration 098 preserves the native issue inbox schema previously created lazily
by Python. This helper does not yet connect the recovery planner to task/run
admission or replace the Python ownership call sites.

Recovery admission context can now be loaded from PostgreSQL under the caller's
ownership transaction. It selects the latest managed native source within the
owner's tenant and PR, authorizes the source and related tasks, and checks prior
recovery tasks and active runs before returning planning inputs. The same owner
attempt returns its existing recovery instead of planning another writer.

For chunk-blocked reviews, the loader re-reads the immutable diff snapshot,
admission records, and live child results and checks their chunk hashes. Cached
validated-output metadata is not sufficient. Missing or invalid blocked evidence
returns an infrastructure diagnostic. This context loader still requires wiring
into atomic recovery task/run creation and dispatch.

Native recovery admission now combines issue ownership, tenant/user admission
locks, managed-source and live-evidence checks, workspace authorization, budget
and quota checks, and persistent-workspace worker capability checks. It commits
the build task, queued one-hour run, deduplication record, and owner recovery
checkpoint in one transaction. An authorization failure before commit rolls
back all four.

Replaying the same owner attempt returns its existing task/run. The journal
freezes the model, service user, native request, API origin, prompt, workspace,
and routing metadata; conflicting replays are rejected. Infrastructure and
writer-binding failures record a needs-input diagnostic without creating a
coding task. The persisted legacy state name `dispatched` means admission here;
the returned result does not claim that a worker was notified.

The admission control callback must revalidate the current writer/PR observation,
source authorization and pause controls, including while ownership is held.
Runtime integration, post-commit notification, and recovery outcome verification
are connected by the optional scheduled recovery configuration below.

The authenticated runtime now exposes `start_forgejo_recovery`. It discovers the
managed native request from the tenant-scoped source, checks task and workspace
permissions, and re-reads the PR/native writer binding before and during the
ownership transaction. Both the PR and originating issue respect automation
pause controls. The service identity is pinned for the entire operation.

After a confirmed admission commit, the runtime rechecks the writer and
permissions before publishing the task and notifying a worker. Notification
failure returns `notified: false` with the durable task/run IDs; another call
reuses that admission. A cancelled native request prevents further dispatch.
The recovery scheduler calls this entry point after processing existing repairs.

Native recovery progress observation now checks Forgejo evidence independently
of the coding task's result. For a changed head, it uses the current
[Forgejo comparison API](https://codeberg.org/forgejo/forgejo/src/branch/forgejo/routers/api/v1/repo/compare.go)
with file information enabled. It requires a bounded, count-consistent commit
set, affected files, and a parent chain from the proposed head back to the
reviewed head. Duplicate commits, cycles, and disconnected mentions of the old
head do not establish progress.

For an unchanged head, all configured required checks must now succeed and the
review's previous CI evidence must differ. CodeTether's own review check is
excluded. Both paths re-read the same-repository PR and reject a changed branch,
head, or base during observation. The authenticated recovery runtime connects this verifier to
durable recovery outcome records and the next-review transition.

Recovery outcomes now have an immutable PostgreSQL receipt keyed by tenant and
recovery task. Recording the receipt, both owner/task checkpoints, and any
same-head validation retry happens atomically. Replays return the existing
receipt; a different outcome cannot overwrite it. Failed or cancelled recovery
tasks record an operator-input outcome instead of claiming progress, and active
run leases prevent premature completion.

A verified new-head outcome requires the corresponding deterministic review owner
to already exist in the same tenant and review workspace. A same-head validation
outcome queues one next-attempt signal within the existing seven-day retry
window. `Runtime::reconcile_forgejo_recovery` verifies the native request and
remote progress, creates the deterministic next-head owner in the review
workspace, and records the outcome. It rechecks authorization and remote evidence
through the recording transaction. Saved outcomes replay without requiring the
old remote head, while still requiring access to both local tasks. Native request
cancellation records an operator-input outcome and creates no next review.
The recovery scheduler calls the cancellation watcher before reconciliation.

Recovery cancellation now has a native transaction that validates the recovery
owner, attempt, admission receipt, and bound run. It cancels the task and clears
its active run lease together, settling pending decision audit work before
commit. Authorization failure rolls back both changes. Already-cancelled tasks
remain available for notification retries; a completed task with an active run
is treated as a conflict rather than silently accepting inconsistent state.
`Runtime::watch_forgejo_recovery` checks PR closure, native request cancellation,
and PR/issue automation pauses, with authorization and binding checks throughout
the transaction. Worker notification follows the commit; cancelled tasks support
notification retries even when the remote service becomes unavailable.


To enable scheduled repairs, add `"recovery_api_base": "https://forgejo.example"`
to the existing `CODETETHER_FORGEJO_PUBLICATION_FILE` JSON configuration. This
operator-owned value identifies the native inbox ownership lock and must match
the inbox's API base. HTTP requests still use the configured loopback `address`;
task metadata never chooses a network destination. Omitting the value leaves
repair creation disabled. It applies to configured `review_owners` and
webhook-enrolled `review_repositories` jobs, using each job's model.

Each recovery tick scans at most 128 unreconciled repairs in the configured
tenant, repository, PR and review workspace, including repairs for older heads.
It checks cancellation before verifying outcomes. Failed cancellation
notifications keep the repair available for a later tick. It then considers a
terminal review owner for the current remote head for repair admission. Existing
receipts prevent duplicate tasks and outcomes. Service credentials retain the
review worker's identity pinning and reload behavior. The Python recovery implementation and its dispatch hooks have been removed.
Enable the Rust worker and `recovery_api_base` to run repair automation; the old
`FORGEJO_REVIEW_RECOVERY_REPOS` environment variable no longer starts it.

Pre-admission recovery blockers are also durable. Infrastructure/scope blockers
and a missing managed writer source are recorded on the review owner as
`recovery_state=needs_input`, with `recovery_blocker` and `recovery_domain`.
Recording rechecks task authorization under the owner lock and rejects an
observation made before the owner's metadata, status, workspace, or result
changed. Repeated identical diagnostics do not change `updated_at`.


The remaining Python Temporal activities only attach to a Rust-admitted repair
or a review named by its durable recovery receipt. They do not perform repair
admission, verify progress, or create another recovery review. A missing receipt
remains retryable, and an operator-input outcome stops the legacy activity.
These adapters remain until the enclosing Temporal orchestration is migrated.


The Python review-owner periodic reconciler and settled-CI retry loop have been
removed, including their startup hook. Configure `review_owners` or
`review_repositories` in the Rust publication worker for periodic review
progression, missed-event reconciliation, and CI retries. PR review deliveries must now target the Rust API; the retired Python PR
webhook branch returns HTTP 410 instead of starting a legacy workflow.

A recovery record that fails validation no longer aborts processing of later
repairs in the same PR. The scheduler services those repairs, then reports the
first deferred error and skips new repair admission for that tick. Revoked
service identity or review-workspace access still stops the entire scan.


The Python `ForgejoHeadReviewWorkflow`, review capture/chunk execution activities,
state publisher, and evidence implementation have now been removed. The Python
Temporal worker no longer registers the head-review workflow. Rust owns the
review snapshot, bounded chunk execution, result validation, publication,
timeouts, cancellation and retry progression.

Route PR webhook deliveries to the Rust `/v1/webhooks/forgejo` endpoint configured
with `CODETETHER_FORGEJO_WEBHOOK_FILE`. Configure the matching
`review_repositories` (or explicit `review_owners`) in
`CODETETHER_FORGEJO_PUBLICATION_FILE` to run the review scheduler. The old Python
endpoint returns HTTP 410 for PR events. Its other webhook types are still part
of the remaining migration.

Legacy workflow callers retain a read-only current-head review lookup and task
snapshot activity. The lookup requires an existing Rust-created owner with a
tenant, workspace, and matching head/workflow identity; a missing owner is
retryable and does not create a Python workflow. `FORGEJO_SINGLE_REVIEW_REPOS`
still selects this lookup for legacy callers, but does not start review workers.

The native `forgejo::merge_gate` now evaluates remote auto-merge prerequisites:
current open/non-draft PR, same-repository issue branch, default target branch,
merge-commit support, successful complete CI evidence, the matching native fix
request, and no outstanding substantive request for changes. Merge policy
retains CodeTether's required review check; it does not reuse the retry policy
that excludes self checks. Latest substantive reviews are selected by reviewer
and review ID, independent of response order.

The resulting plan uses Forgejo's existing head-pinned merge request fields
(see the [Forgejo merge handler](https://codeberg.org/forgejo/forgejo/src/branch/forgejo/routers/api/v1/repo/pull.go)).
It disables force merge, deferred merge, and branch deletion. A plan is not an
execution authorization: the runtime additionally checks tenant-owned publication
and review receipts and serializes delivery through a durable journal.

`Client::observe_merge` now collects merge evidence read-only from its configured
Forgejo destination. It fetches repository settings, complete commit-bound CI
statuses, the configured native request, and up to 1,000 reviews, requiring an
empty pagination terminator and rejecting duplicate review IDs. Each request
rechecks authorization. After evaluating eligibility, it re-reads the PR and
rejects changed heads, bases, or readiness. No merge is sent by this method;
the runtime supplies local ownership/approval checks and durable merge execution.

`postgres::forgejo_merge_context::load` now provides the local merge proof under
transaction-held row locks. It selects only a matching tenant-owned publication
for the repository, issue, PR and native task, requires a writer workspace, and
rejects an already-terminal publication. With native review enabled, it requires
the deterministic current-head owner in the configured review workspace, an
approved published decision, delivered review/status receipts from the configured
gateway, and no outstanding next-review signal. Authorization is rechecked for
the source and owner before returning. This complements remote eligibility.

The native merge transport now submits one head-pinned request, with force merge,
deferred merge and branch deletion disabled. It requires a matching closed,
merged PR and a valid merge commit SHA on read-back before reporting success.
Connection loss, unexpected status, mismatched head/repository, and failed
read-back remain outcome-unknown. Separate read-only reconciliation distinguishes
open, closed-unmerged, and confirmed merged state; it never repeats a POST.
The caller must persist intent and hold merge ownership before submission.

The PostgreSQL merge journal now persists intent before submission while holding
the shared Forgejo merge lock across tenants. Only a newly committed intent
permits a first POST; an existing intent requires read-only reconciliation.
The journal binds the exact head, native task, issue, gateway, review workspace
and caller-supplied authorization proof, and stores an immutable confirmed
receipt. Authorization is rechecked before writes commit. An uncertain commit
makes the handle unusable, requiring a fresh connection and reconciliation.
The explicit scheduler configuration below enables automatic merges.

The authenticated Rust merge runtime now combines local publication/review proof,
complete remote eligibility checks, the merge journal and head-pinned submission.
It rechecks the service identity, task permission and workspace write permission,
and repeats eligibility after committing intent, immediately before the POST.
Existing intents take a read-only recovery path, including when the remote PR is
still open: an uncertain submission is never retried automatically. A confirmed
merge receipt and the source publication's terminal marker commit together.
The publication worker calls this runtime for explicitly configured merge jobs.
The Python auto-merge implementation and startup hook have been removed.

To schedule automatic merges in Rust, add an explicit `auto_merge` array to
`CODETETHER_FORGEJO_PUBLICATION_FILE`. For example:

```json
{
  "address": "127.0.0.1:3000",
  "forgejo_token_file": "/run/secrets/forgejo-token",
  "service_token_file": "/run/secrets/codetether-service-token",
  "interval_seconds": 60,
  "bindings": [],
  "auto_merge": [{
    "tenant_id": "your-tenant",
    "workspace_id": "writer-workspace",
    "repository": "owner/repo",
    "review_workspace_id": "review-workspace",
    "api_base": "https://forgejo.example/api/v1",
    "required_checks": ["CI"]
  }]
}
```

The loopback address is the configured Forgejo gateway. Set `api_base` to the
canonical Forgejo API base (the legacy `FORGEJO_API_URL` value when migrating);
it identifies shared merge ownership, not a task-controlled transport URL.
The worker scans only managed publications in the named tenant and writer
workspace, in pages of 50. Each failed record advances the cursor so it cannot
starve later work. Credentials are reloaded between ticks and the service
identity remains pinned for the worker's lifetime.

`review_workspace_id` is mandatory: a workspace requires a delivered native
approval for the exact head; explicit `null` disables that local approval
requirement. A merge entry cannot disable or change a native review workspace
configured for that repository in the same file, or overlap a legacy review
binding. Remote reviews and required CI checks still apply in either mode.
Missing or empty `auto_merge` disables scheduled merging; malformed or empty
required-check policies reject configuration. The older
`FORGEJO_AUTO_MERGE_REQUIRED_CHECKS` environment mapping still supplies CI retry
policy to review/recovery jobs, but does not enable Rust auto-merge.

On restart the worker uses any existing intent's recorded head and performs
read-only reconciliation. It never submits that intent again, including when
the PR still appears open. Successful receipt recovery also finishes the source
checkpoint atomically. PR/issue automation pauses and source cancellation block
new submissions; authorized receipt recovery can still record a merge that
already happened.

Finite Kubernetes Job orchestration now runs in Rust. The Python controller,
its startup hook and its superseded controller tests have been removed.
`a2a_server/task_jobs.py` retains only the routing adapter required by the
remaining Python dispatch caller. The Job template also selects the Rust worker supervisor.

Rust review and fix follow-ups use the same `task_jobs` configuration to route
new tasks. Only an exact tenant, repository, and workspace match enables Job
routing. Admission replaces the previous worker target with a name derived from
the new work key, adds the `task-job` capability, and saves the task and queued
run atomically. Both use a timeout capped at 7,200 seconds. Retries return the
existing admission; a changed routing configuration conflicts with an existing
admission rather than silently retargeting its task.

Review-owner chunks also use an exact configured tenant, repository, and
workspace match, including owners discovered through repository enrollment.
Their Jobs carry both `review-readonly` and `task-job` capabilities, a unique
work-key-derived target, and the existing 1,800-second timeout. They use the
read-only Job pool and do not require a persistent reviewer to be registered.
The two-active-chunk limit, immutable snapshot checks, authorization,
cancellation, and atomic task/run admission still apply.

Enable scheduling through `CODETETHER_FORGEJO_PUBLICATION_FILE`. The legacy
`HARVESTER_JOB_REPOS` setting still controls Python dispatch routing, but no
longer starts a Python controller. Configure matching Rust scheduler scopes:

```json
{
  "address": "127.0.0.1:3000",
  "forgejo_token_file": "/run/codetether/forgejo-token",
  "service_token_file": "/run/codetether/service-token",
  "interval_seconds": 15,
  "bindings": [],
  "task_jobs": [{
    "tenant_id": "tenant-id",
    "workspace_id": "workspace-id",
    "repository": "owner/repository",
    "address": "127.0.0.1:3001",
    "namespace": "a2a-system",
    "template": "codetether-task-job",
    "token_file": "/run/codetether/kubernetes-token",
    "coding_limit": 4,
    "readonly_limit": 4,
    "retained_limit": 16,
    "ttl_seconds": 900,
    "temporal_workflows": [{
      "remote_task_id": 7,
      "run_id": "actual-temporal-run-id",
      "address": "127.0.0.1:8233",
      "namespace": "default",
      "token_file": "/run/codetether/temporal-token"
    }]
  }]
}
```

`temporal_workflows` is optional for standalone tasks. Each entry pins a native
Forgejo task to its actual Temporal run and trusted gateway; missing bindings
defer Temporal notification rather than guessing a run. Optional
`allowed_nodes` and `excluded_nodes` arrays constrain Job placement.
Gateway addresses must be loopback, credential paths absolute, capacities
positive and scopes unique. Gateways provide upstream TLS and authentication.
The worker pins its service identity and reloads credentials between scope
scans. Missing or rejected service credentials stop the worker.

Each scope has separate cleanup, read-only, coding and failure-notification
cursors, bounded to 40 tasks per lane per pass. Cursors advance before processing,
so malformed work does not starve later tasks. Discovery is tenant, workspace
and repository scoped; runtime actions recheck task and workspace permissions.
Failure notifications remain eligible after cleanup has finished.

Routing preserves the legacy `ct-task-<SHA-256 prefix>` identity and separate
read-only review classification. Admission combines complete Kubernetes Job
listings with unresolved database launch reservations, counts visible Jobs
only once, preserves independent review capacity and excludes overlapping
writer workspaces. Migration 101 stores launch intents under the existing
`codetether-task-job-launch` advisory lock. Only a newly committed intent permits
one creation POST; existing intents permit read-only recovery.

Job manifests preserve SPIRE initialization and SVID configuration, append
workspace preparation, bound ephemeral storage and execution deadlines, and
apply separate review resources. Coding preparation checks repository ownership
and the expected PR head, then checks again before submission. Closed PRs,
foreign PR repositories and changed heads fail the task and active runs
atomically before admission. Once an intent exists, uncertainty must be
reconciled instead of erased by a later rejection.

The Kubernetes adapter uses `batch/v1` Jobs and core `v1` ConfigMaps/Pods.
Complete listings follow the [continuation and resource-version contract](https://kubernetes.io/docs/reference/using-api/api-concepts/);
expired cursors, changed collection versions, duplicate objects and partial
snapshots fail the scan. Pod observations require an exact controlling Job UID.
Lost creation responses never cause another POST. Matching legacy Jobs can be
adopted with an atomic receipt/checkpoint and no creation request.

Terminal evidence, task failure and active-run termination commit together.
Job termination never manufactures task success or overwrites a completed task.
Cleanup preserves uncertain coding work: successful coding tasks need a clean
local audit and independent Forgejo reachability proof for every recorded local
branch. Failed coding work needs proof that initialization failed before the
worker started. Read-only terminal work and confirmed absence can release
retention. Missing Jobs settle only terminal tasks without uncertain posting
intents.

Cleanup eligibility commits before a TTL patch. The patch includes the observed
Job UID and resource version, following the Kubernetes conditional update
contract. A matching response commits the cleanup checkpoint; a lost response
is recovered by observing the existing TTL, without another patch.

Controller failures in standalone `code`, `fix` and `review` stages update native
lifecycle and use durable terminal comments. Pre-session failures omit the
session field instead of inventing a link. Tasks with sessions use the existing
transcript publisher. Temporal-owned `prepare`, `code`, `fix`, `review` and
`remediate` stages publish the existing terminal signal with a persisted request
ID and pinned run. They never overwrite workflow-owned native status. Other
stages, including review chunks, leave their persisted outcome for the owning
workflow to reconcile and do not emit standalone lifecycle updates.
`job_failure_notified` is saved only after the applicable handling succeeds.

Validation includes native routing/manifest tests, Kubernetes transport tests,
remote Git audit tests, PostgreSQL transaction/rollback tests and a scheduler
integration test. The integration covers launch and cleanup across restarts,
legacy adoption, absent Jobs, rejected heads, malformed-task isolation,
foreign-tenant exclusion, revoked credentials, lost comment recovery and
Temporal retries with the same request ID/run. The remaining Python routing
adapter and GitHub terminal hooks retain their regression tests.

### Ralph run logs

`GET /v1/ralph/runs/{run_id}/logs` is served by the Rust runtime. It requires
an authenticated tenant and OPA `ralph:read` permission. Missing, unowned and
other-tenant runs return 404. The response remains a JSON array in stored order,
filtered by the exclusive `since` timestamp string before taking the last
`limit` entries (default 100, range 1–1000). This preserves the legacy polling
comparison; it does not reinterpret stored timestamps in another timezone.
Unknown or duplicate query parameters, invalid encoding and request bodies
return 422. Malformed stored logs fail closed; records above 900,000 encoded
bytes return 413. Responses are not cacheable. Ralph execution and its legacy
aggregate SSE stream are separate migration work; this endpoint does not start
or advance a run.

`GET /v1/ralph/runs` and `GET /v1/ralph/runs/{run_id}` use the same
`ralph:read` authorization and tenant boundary. Lists return the existing JSON
array shape, newest creation time first, with ID as a deterministic tie-breaker.
`status` accepts pending/running/completed/failed/cancelled; `limit` defaults to
50 and accepts 1–200. Single-run reads reject query parameters. Unknown or
duplicate filters and request bodies return 422. Missing, foreign and unowned
runs return 404 on individual reads and are excluded from lists.

Responses preserve PRD aliases (`branchName`, `userStories`,
`acceptanceCriteria`), story-result defaults and the legacy `codebase_id` field,
now sourced from the persisted `workspace_id`. Internal columns and unknown
PRD/story fields are excluded. Malformed stored values fail closed with 503;
SQL bounds the combined encoded page at 900,000 bytes before transport, and the
public projection is checked again before sending. Oversized pages return 413;
callers can lower the list limit. These routes do not mutate run state.

`GET /v1/ralph/runs/{run_id}/stream` now uses durable PostgreSQL data. It
emits `status`, `log`, `story`, `output`, and terminal `done` events. Output
includes the task's durable `cursor`, `task_id`, `story_id`, text, timestamp,
and optional structured event. Completed child-task output is drained too;
`done` waits for the run and its referenced tasks to be terminal. Task output
requires its own tenant ownership and `tasks:read` permission in addition to
`ralph:read`. Credentials, run ownership and output authorization are rechecked
before delivery. Revocation, deleted data, storage errors or rewritten log
history close the connection without a false `done` event.

This aggregate stream replays history from the beginning on reconnect, as the
legacy stream did. It does not advertise SSE event IDs or a composite resume
cursor; `Last-Event-ID` and query parameters are rejected. Use the individual
task-output stream for cursor-based resumption. Connections last at most 15
minutes, poll idle runs once per second, and rotate between tasks with pending
output. Run snapshots use the existing 900,000-byte bound, frames are bounded
at 2 MiB, and streams accept at most 1,000 referenced stories and 4,096 distinct
task cursors over their lifetime. A changed terminal snapshot closes rather
than acknowledging stale completion. The Python cache is not read or written.

### Native Ralph execution core

`postgres::ralph_execution::advance` implements the existing sequential and
parallel scheduling rules. Sequential mode uses `max_iterations` as a total
attempt budget and retries the first unfinished story. Parallel mode admits
each story once and caps active tasks at `max_parallel`. Both finish normally
with `completed` even if some stories failed, matching the previous loop;
per-story results retain those failures. A completed task passes unless its
result contains `STORY_BLOCKED` without `STORY_COMPLETE`.

`postgres::ralph_tick::tick` serializes a transition under the workspace and run
locks. It reconciles existing task IDs before creating work, verifies each
child's tenant/workspace/run/story binding, and commits new tasks and their
story-result IDs together. Its authorization callback runs before transition
work and before commit. Only confirmed commits publish worker notifications.
Concurrent ticks and restart reconciliation reuse recorded tasks; a missing or
unbound active attempt fails closed rather than dispatching a duplicate.

The Python execution loop and its manual recovery handler are removed. Startup
runs the native managed worker for explicitly configured workspaces, as described
below. PRD chat submission and session discovery are also native.

The runtime can now own a Ralph poller through `start_ralph_worker(identity,
workspace, options)`. There is one poller per workspace in a runtime; duplicate
starts fail. `loops.ralph_status(workspace)` exposes tick, dispatch, failed-run,
publication/notification failure counters and any halted run/error.
`loops.stop_ralph(workspace)` and runtime shutdown stop and join the thread.

Each sweep has a fixed creation-time cutoff, reads at most 100 runs per page,
and advances by run ID so a still-running first page cannot starve later runs.
Invalid/conflicting run records are counted and skipped; identity, ownership,
storage or uncertain-commit failures halt the worker. Restarting reconciles the
stored child IDs before dispatch. Every page and commit rechecks live authority;
budget admission runs before the transaction. Committed tasks use the shared
worker notifier and event publisher. The remaining control endpoints still need
wiring before full Python execution retirement.

### Ralph startup recovery

Configure the native server to recover and advance existing Ralph runs:

```sh
export CODETETHER_RALPH_WORKSPACES=workspace-id
export CODETETHER_SERVICE_TOKEN_FILE=/run/secrets/codetether-service-token
```

The workspace setting accepts up to 64 unique comma-separated IDs. The token
file path must be absolute. Startup verifies the service credential and its
Ralph, task, automation, and workspace permissions before opening the listener.
The token file is reread by the live identity verifier, so atomic token rotation
is supported and expiry or revocation stops dispatch. Each workspace gets a
managed poller with a two-second interval and a 100-run page limit. Pending and
running rows are recovered from PostgreSQL; no Python startup hook is used.
Without this workspace setting, no Ralph poller starts. Invalid scope or token
configuration fails startup rather than silently disabling recovery.

Run the executable startup/expiry/permissions check with:

```sh
cargo test --manifest-path rust-api/Cargo.toml --locked --offline --test postgres_wire executable_ralph_uses_live_signed_service_identity -- --ignored --exact
```

### Creating Ralph runs

`POST /v1/ralph/runs` now creates a durable run in Rust and returns the existing
200 JSON run response. Send `application/json` with `codebase_id` naming an
owned workspace and a `prd` object containing `project`, `branchName`,
`description`, and `userStories`. Story objects contain `id`, `title`, and
`description`, plus optional `acceptanceCriteria` and `priority`. The snake-case
PRD aliases remain accepted. Optional run settings are `model`,
`max_iterations` (1–50, default 10), `run_mode` (sequential/parallel), and
`max_parallel` (1–10, default 3).

Creation requires a running managed Ralph worker for that workspace and live
Ralph/task/automation/workspace write authority. An unconfigured or halted worker
returns 503 without admitting a run. A valid run is stored as pending under the
verified tenant; the worker dispatches it on a subsequent sweep. There is no
implicit global-workspace fallback. Request bodies are limited to 256 KiB,
story IDs must be unique, and unknown top-level fields are rejected.

Creation is not automatically retried. If commit acknowledgement is uncertain,
the 503 response contains `error: run_commit_unknown` and the generated
`run_id`; reconcile it with the run-detail endpoint before submitting again.

### Cancelling Ralph runs

`POST /v1/ralph/runs/{run_id}/cancel` requires live Ralph, task, automation,
and workspace write authority. It works even when the managed worker has
stopped. Cancellation locks the run against dispatch, verifies each child's
tenant/workspace/run/story association, then cancels active child tasks and
revokes their active execution leases in the same transaction. Completed and
failed child tasks retain their results. Missing historical child records do
not prevent stopping the run; conflicting ownership or multiple active leases
abort the transaction.

The response remains `{"status":"cancelled","run_id":"..."}`. Repeating
cancellation is safe and does not append another cancellation log. A completed
or failed run returns 400; missing or foreign runs return 404. Requests with
bodies or query parameters return 422. No cancellation event is published
before confirmed commit. This fences later worker completion in storage;
process termination still follows the worker's cancellation contract.

`DELETE /v1/ralph/runs/{id}` now uses the native transaction with
`ralph:delete` and live workspace authorization. Active child tasks are cancelled
and their execution leases revoked atomically with removal of the run. Completed
child tasks and their history are retained. Repeated deletion returns 404; an
uncertain commit returns 503 and publishes no cancellation events. The Python
deletion endpoint is removed.

`POST /v1/ralph/recover` now reconciles through the same native transactions as
the managed worker. It requires `ralph:write`, authorizes each affected workspace,
and requires its poller to be active before starting recovery. The request has
no body or query parameters. Only the caller’s tenant is inspected. A sweep
processes up to 100 active runs in each of at most 100 workspaces; larger
workspace scopes return 413 before mutation. Additional pages remain with the
managed pollers and return 202 (`recovery_scheduled`). A fully inspected sweep
returns 200 (`recovery_complete`); this means reconciliation completed, not that
the underlying development tasks have finished. Invalid run records report 503
(`recovery_incomplete`) with a failure count. Inactive workers and dependency
failures also return 503. Repeating recovery reuses recorded child tasks.

`GET /v1/ralph/chat/sessions/{workspace_id}` now reads PRD chat sessions in
Rust. The response retains the UI's `codebase_id` field while storage uses
`workspace_id`. It requires `ralph:read` and current workspace read permission;
viewers can list their own workspace's chats. Session records must belong to
that workspace and tenant (legacy null-tenant sessions inherit workspace
ownership). Orphaned and conflicting links are excluded before counting
messages. Results use descending update time and ID, with `limit` defaulting to
50 and restricted to 1–200. The Python listing endpoint is removed; PRD chat
submission also runs natively.

Ralph sweeps skip a candidate deleted since page selection; this no longer halts
the workspace poller. A still-existing run with conflicting ownership continues
to fail authorization.

`POST /v1/ralph/chat` submits PRD chat through the native task queue. It keeps
`message`, `history`, `conversation_id`, `codebase_id`, `model`, and `worker_id`
and the existing `{task_id, status}` response. The PRD prompt is unchanged.
Workspace chats require session-write authorization in addition to `ralph:write`
and `tasks:write`. Global chats remain supported without a workspace session.
Explicit worker IDs must belong to the caller's tenant. Model selection uses the
server's routing configuration; notifications use the existing worker contract.

Migration 124 adds a durable conversation key to PRD session links. Concurrent
submissions for the same workspace and conversation reuse one session. Existing
links without a key remain readable; they are not guessed into a conversation.
Session creation, the user message, and task creation commit together. Notifications
follow a confirmed commit. An uncertain commit returns 503 with the generated task
ID for reconciliation; retrying a submission is not automatically idempotent.
Requests are bounded to 256 KiB, 1,000 history entries, and a 512 KiB assembled
prompt. The Python Ralph API module is removed.

Successful PRD task completion now appends the assistant reply in the same
transaction as the task and execution-run result. The stored session must still
belong to the task's workspace and tenant. Failed, cancelled, global chats without
a session, and empty-result completions do not append a reply. Session and PRD
link timestamps advance with the reply. Lease fencing rejects a repeated
completion before another message can be inserted; an insertion or commit failure
rolls back the task result as well. The former Python completion hook and unused
Ralph/PRD storage functions are removed.

Native MCP discovery now includes `ralph_get_run` and `ralph_list_runs` alongside
the task tools. Calls use the same verified MCP identity and the native Ralph
read handlers directly, including `ralph:read` and tenant filtering. There is no
loopback HTTP request or separate credential context. Run IDs are encoded as a
single path segment. Listing accepts an optional status and a limit of 1–200
(default 20); its structured result is `{runs: [...]}`. Missing/foreign runs are
reported as tool errors without exposing another tenant's run. The corresponding
Python tool definitions, dispatch branches, and HTTP read adapters are removed.
Other legacy MCP tools remain to be migrated.

MCP `ralph_cancel_run` now uses the native cancellation transaction and the
verified MCP caller. It enforces `ralph:write` and current workspace permissions,
cancels active child tasks, and revokes their leases before publishing updates.
The tool keeps the `run_id`, `status`, `success`, and `message` success fields.
Uncertain commits remain explicit tool errors containing
`cancellation_outcome_unknown`; they are not converted into success or hidden by
a generic transport error. Confirmed cancellations with publication failures
include `publication_errors`. The Python cancellation adapter is removed.

MCP `prd_chat` and `prd_list_sessions` now invoke the native PRD handlers with
the verified caller. Chat retains the legacy success fields and accepts the
native optional history, model, and worker parameters. Workspace chats reuse
the durable conversation mapping; global chats submit tasks without creating
workspace history. Uncertain commits remain tool errors with the generated
`task_id` for reconciliation. Listing requires an explicit `codebase_id` and
supports limits of 1–200 (default 20); there is no implicit global history.
The two Python HTTP adapters and tool definitions are removed.

MCP `ralph_create_run` now uses native run admission. Legacy `project`,
`branch_name`, `description`, `user_stories`, and `acceptance_criteria` fields
map to the same PRD structure used by the UI. Missing story IDs become `US-1`,
`US-2`, and so on. The native validator checks limits and duplicate IDs; model,
run mode, and parallelism overrides are also supported. The workspace must be
explicit and have an active authorized Ralph poller. MCP does not inherit the
Python server's process-wide active workspace. Success retains the legacy run
summary fields, while uncertain commits retain the generated `run_id`. The
Python Ralph creation adapter is removed.

MCP `list_models` now reads only the authenticated tenant's registered workers,
with `workers:read` authorization. It keeps `models`, `providers`, `total`, and
`by_provider`, supports case-insensitive provider/search filters, and merges
worker names for repeated model IDs. More recent worker advertisements determine
a duplicate model's display metadata; output providers and models are sorted.
String-only legacy advertisements remain supported with an `unknown` provider.
This is an advertised-model catalog, not a live availability guarantee. Reads
are bounded to 4,096 workers and a 900 KiB encoded catalog; oversized or invalid
stored catalogs fail rather than returning a misleading empty list. The Python
MCP model-discovery adapter is removed.

MCP `list_codebases` and `get_codebase` now use native workspace reads with
`codebases:read` authorization and the authenticated tenant. They retain the
legacy `codebase_id`, `name`, `path`, `worker_id`, `status`, and `description`
fields; detail responses also include `created_at`. Listing returns `codebases`
and `count`, keeping separate registrations even when paths match. Workspace
IDs are encoded as single path segments, including the reserved ID `list`.
Foreign or missing details return a tool error without workspace data. Listing
is bounded to 4,096 registrations, and encoded tool results to 900,000 bytes.
The Python discovery registrations and list implementation are removed. Its
internal detail helper remains temporarily for the legacy active-workspace tools.

MCP `create_codebase` now queues native workspace registration with the caller's
`codebases:write` and `tasks:write` permissions. It accepts `name`, `path`,
`description`, and an optional `worker_id`. A selected worker must belong to the
caller’s tenant and have a recent active heartbeat; otherwise registration is
rejected. Without a selection, the most recently seen active tenant worker is
used. The workspace reservation and validation task commit together.

Creation returns `success`, `pending`, `workspace_id`, `task_id`, and `message`.
Unlike the old Python adapter, specifying a worker does not bypass remote path
validation: the workspace stays `pending_registration` until that worker
confirms it. Publication/notification errors remain visible, and uncertain
commits return both IDs in a tool error for reconciliation. The Python creation
adapter and tool registration are removed.

MCP `get_queue_stats` and `list_task_runs` now use the native PostgreSQL queue
reads. Global statistics require `admin:access`, retain the `success`/`stats`
wrapper, and report queued/running counts across all ages. Completed/failed
counts and average completed runtime cover the last 24 hours; average wait
covers all queued runs. `users_with_running_tasks` counts distinct non-null user
IDs with running work. The native administrator HTTP summary also exposes the
runtime average and user count in its `queue` section.

Run history requires `tasks:read` and is scoped to the authenticated user and
tenant, with the task's tenant checked as well. Optional `user_id` must match
that user; it cannot select another user's runs. Status filtering and limits
from 1 to 100 are supported (default 100). Responses retain `success`, `runs`,
`count`, and the legacy run fields, including `user_id`; notification addresses
are omitted. Results larger than 900,000 encoded bytes fail instead of silently
truncating. The two Python queue-read adapters are removed.

MCP `search_tools` and `get_tool_schema` now use the same native definitions as
`tools/list`, including the base execution tools and native extensions. Search
matches names/descriptions case-insensitively or selects an available category
(`tasks`, `workspaces`, `ralph`, `prd`, `models`, `agents`, `discovery`). Only categories
present in the catalog are returned. An explicit empty query lists everything;
`name_only`, `summary` (default), and `full` control the returned detail. Summary
descriptions truncate at 200 Unicode characters with an ellipsis.

Schema lookup returns the exact advertised tool definition. Unknown tools return
an MCP tool error; malformed arguments are rejected. Queries and names are
bounded to 512 bytes without control characters, and encoded results to 900,000
bytes. Both operations use the existing authenticated MCP endpoint without a
database read. The Python discovery methods, static categories, and outdated
Python workflow examples are removed; the compatible `examples` response field
is an empty array until maintained examples are available.

MCP `get_agent_card` now uses the same immutable A2A card that the application
listener publishes at `/.well-known/agent-card.json`. Startup copies the card
into the MCP configuration after validating the bound address and `A2A_BASE_URL`.
The response preserves `name`, `description`, `url`, `provider`, `capabilities`,
and `skills`, and includes the complete native wire representation under
`agent_card`. The legacy URL comes from the first advertised interface;
`push_notifications` maps from the native `pushNotifications` capability.
An unspecified provider is null, rather than an invented organization.

The operation uses normal MCP authentication and rejects arguments. A runtime
without a configured card fails unavailable instead of guessing a public URL.
The native catalog includes the tool under `agents`; the Python card adapter
and its tool registration are removed.

The native Redis agent registry now supports `Registry::for_tenant`. Agent
hashes, discovery indexes, role indexes, and both lifecycle event channels use
a tenant-specific namespace. Tenant IDs are encoded without delimiter ambiguity;
empty, blank, oversized, and control-character IDs are rejected. Applications
must derive the tenant from verified identity and enforce OPA before using this
storage API. Registry records do not establish workload identity.

Stale-cleanup evidence is bound to its originating tenant namespace, and a newer
heartbeat still wins over an older scan. `Registry::new` retains the legacy
global namespace for migration compatibility; scoped reads never fall back to
it. Existing global records therefore require an explicit ownership-aware
migration before becoming tenant-visible. The native MCP registration and discovery handlers described below use this
verified tenant scope.

MCP `register_agent`, `unregister_agent`, `get_agent`, and
`refresh_agent_heartbeat` use the
native tenant-scoped Redis registry. Configure exactly one of
`CODETETHER_REGISTRY_REDIS_ADDR` (a loopback `host:port`) or
`CODETETHER_REGISTRY_REDIS_SOCKET` (Unix socket path). Optional
`CODETETHER_REGISTRY_REDIS_DATABASE` selects a database; `REDIS_USERNAME` and
`REDIS_PASSWORD` supply ACL credentials. A configured registry is pinged during
startup and failure aborts startup. Without an endpoint these tools return
unavailable, while other API features remain configurable independently.

Registration requires `card`, a complete validated A2A card with explicit
`supportedInterfaces`, protocol versions, capabilities, modes, and skills.
Optional `role`, `instance_id`, and `models_supported` retain routing metadata.
This replaces the old name/description/URL-only registration payload, which
could not declare protocol compatibility. Cards are bounded to 256 KiB and model
advertisements to 256 bounded strings. Registration returns `success`, `name`,
`description`, `url`, and `agent_card`; lifecycle events use the scoped registry
channel. Registering metadata is not identity verification or a reachability
check.

Lookup takes `agent_name`, requires `agent:read`, and returns the same summary
and full-card format as `get_agent_card`. Registration and heartbeat require
`agent:write`. Both the policy input and storage namespace use the verified
tenant. Lookup and heartbeat return tool errors for missing agents; heartbeats never create records or
reactivate inactive registrations. Write failures return
`agent_registry_write_unconfirmed` with the agent name for reconciliation,
without retrying. The three Python adapters are removed.

`unregister_agent` takes only `agent_name` and requires `agent:write`.
It marks the caller's tenant registration inactive, removes its general and
role discovery entries, retains its card, and publishes `agent.unregistered`
on that tenant's registry channels. It does not stop a process or revoke
credentials. Repeating the operation leaves the registration inactive but
publishes another event; unregistering an unknown name creates an inactive
record, matching the existing broker behavior. A later heartbeat cannot
reactivate it; explicitly register the card again to restore discovery.
Legacy Python broker lifecycle callers and their implementation are removed.
The old global `/agents` route is retired; use authorized MCP discovery.

With `CODETETHER_API_ADDR` and `CODETETHER_API_TOKEN` configured, use the
native MCP client from the repository root:

```bash
cargo run --manifest-path rust-api/Cargo.toml --locked --offline --example mcp_tools -- \
  call unregister_agent '{"agent_name":"reviewer:workstation"}'
```

MCP `discover_agents` now combines the caller's scoped Redis registrations,
connected-worker snapshot, and durable worker rows. It requires both `agent:read`
and `workers:read`; all sources use the verified tenant. Entries retain the
legacy `agent_registry`, `sse_worker_registry`, and `workers_table` source labels,
with `agents`, `count`, and `routing_note` in the result. Registered agents retain
their full A2A card. Connected workers expose their role and current workload;
database-only pools have no direct URL or role and explicitly report
`routing_supported: false`.

Deduplication uses registered role/instance pairs for connected workers and
instance IDs for database pools. `A2A_AGENT_DISCOVERY_MAX_AGE` defaults to 120
seconds; nonpositive values disable age filtering. Known-stale agent registrations
and stale/inactive database pools are excluded, while live connected workers
remain visible. Discovery does not mutate stale registry entries.

Registry scans reject more than 4,096 candidates or 8 MiB of stored fields;
worker reads retain their 4,096-row bound and the combined encoded result is
limited to 900,000 bytes. Missing configuration, unavailable dependencies, and
oversized results fail explicitly rather than returning a partial list. The
Python combined-discovery adapter and tool registration are removed.

MCP task reads and cancellation now use the native `get_task`, `list_tasks`,
and `cancel_task` handlers exclusively; the Python tool definitions and
dispatch branches are removed. Native results expose execution records under
`structuredContent.task` or `structuredContent.tasks`. Reads enforce tenant
and resource authorization; cancellation accepts pending or assigned tasks and
rejects running or terminal tasks. Listing validates filters, orders by priority
and creation time, and reports truncation at 1,000 authorized records.

The REST reads at `GET /mcp/v1/tasks` and `GET /mcp/v1/tasks/{task_id}`
now share the native execution repository and authorization checks. Their
Python routes and private read helpers are deleted. Detail responses retain
`task_id`, `description`, and the legacy `working` label for running tasks;
list responses retain `{tasks, count}` with the underlying status labels.
`updated_at` reports the stored update timestamp rather than the creation time.

These reads accept the native pagination contract: default limit 100, maximum
200, and offset up to 4,096, with count describing the returned page. Lists
accept status, codebase_id (or workspace_id), and worker_id; `working` is an
alias for the running filter. Invalid or duplicate filters are rejected.
Authorization and dependency errors fail closed. The native creation path and
retirement of the mismatched generic status setter are described below.

MCP `create_task` and `POST /mcp/v1/tasks` now use the native task-submission
transaction, workspace authorization, routing selection, and worker notifications.
The Python creation tool, HTTP route, and helper are removed. Both entry points
require `codebase_id` and `title`; `description` becomes the execution prompt,
falling back to the title when omitted or empty. There is no implicit global
workspace. Optional fields are `agent_type`, `priority`, `model`, `model_ref`,
`worker_personality`, and `target_agent_name`.

The native contract rejects unrecognized fields, including arbitrary metadata,
identity overrides, and the old template/automation enqueue arguments.
Verified tenant and user identity supply routing metadata. Workers claim the
persisted task through the native execution lifecycle; submission does not
independently enqueue a second legacy task run. The response contains `task_id`,
`success`, task details, and `run_id` (null unless submission reserved a run,
for example to carry a claim deadline).
HTTP returns 201; MCP returns the same data as structured content. Notification
and publication failures remain visible as HTTP headers or MCP result fields.
An uncertain commit returns `creation_outcome_unknown` and its generated task ID;
MCP retains that failure as an error result so callers can reconcile without
blindly resubmitting. The existing `/v1/agent/tasks` submission contract is unchanged.

The Python `PUT /mcp/v1/tasks/{task_id}` setter is removed. It updated the
separate `a2a_tasks` store, whereas the companion reads and creation used
execution `tasks`. Rust returns HTTP 410 with `task_status_setter_removed`
and replacement operation paths after identity, tenant, and `tasks:write`
authorization. This response does not look up or mutate either task store,
does not assert that a task exists, and has `Cache-Control: no-store`.

There is no arbitrary status assignment in the execution API. Workers use
`POST /v1/agent/tasks/{task_id}/claim` and `/complete` with workload identity
and lease validation. Users can cancel pending/assigned work through `/cancel`
or manually retry running/failed work through `/requeue` with an idempotency
key. Requeue revokes old leases atomically. Existing terminal results are not
rewritten by a generic status update.

MCP `get_task_updates` now reads the native tenant-scoped execution repository;
its Python registration, dispatcher branch, and helper are removed. Optional
`task_ids` selects up to 1,000 distinct task IDs; an omitted or empty array means
all authorized tasks. `since_timestamp` is an exclusive cutoff applied to the
stored `updated_at`, with explicit timezone offsets normalized to UTC. Naive
stored timestamps are interpreted as UTC. Invalid filters fail before storage
access, and authorization outages fail rather than returning a partial list.

Responses retain `success`, `updates`, and `total`, with the legacy `task_id`,
`description`, and `working` status fields. `updated_at` is now the durable update
time instead of a copy of creation time. Rows are ordered by newest update first,
then task ID. The returned snapshot is capped at 1,000 rows and includes
`truncated`; `total` counts returned rows. If truncated, narrow the task-ID
selection before advancing a polling cutoff. This is a current-state snapshot,
not an event history. More than 4,096 source records or an encoded result above
900,000 bytes fails explicitly.

MCP `get_messages` now reads persisted session history through the native web
history implementation. Its Python monitoring-buffer adapter is removed.
`codebase_id` and `conversation_id` are required; the latter is a native session
ID. Each call verifies workspace access and session ownership against the same
database used for the read. Missing sessions return MCP tool errors; identity,
permission, and dependency failures retain their explicit error handling.

The result includes `success`, `total`, `messages`, `session_id`, and source
metadata. Message objects retain the canonical session-history format (`role`,
`info.content`, `time`, model, cost, and token data), rather than synthetic
monitor-event fields. Results are chronological, oldest first, with a default
limit of 50 and an accepted range of 1–1,000. Invalid limits and additional
arguments are rejected. Encoded results above 900,000 bytes fail explicitly.
There is no implicit global monitoring feed or process-local history fallback.

MCP `send_message` now uses the native session-resume lifecycle; its Python
handler and monitor-buffer logging are removed. It requires `codebase_id`,
`conversation_id` (an existing native session ID), and a nonblank `message`.
Optional fields are `agent`, `model`, `model_ref`, and `worker_personality`.
Messages retain their supplied whitespace. Unrecognized fields, implicit global
scope, and invented conversations are not accepted.

The authoritative workspace selects remote-worker or local-agent execution.
Remote submission persists the prompt, queues a session-resume task, and returns
its `task_id`; local execution retains the native local-agent response behavior.
The returned `conversation_id` can be used with `get_messages` to read the same
persisted session. A queued task is not a completed agent response.

MCP results preserve resume failure details, including `prompt_committed`,
`task_id`, and `outcome_unknown` when supplied by the underlying operation.
Notification/cache errors remain visible. No automatic write retry is added;
callers must reconcile a potentially committed prompt/task before resubmitting.
The native named-agent submission contract is described below.

MCP `send_message_async` now shares the explicit workspace/session/message
contract of `send_message`, using the native queue-only resume entry point.
It validates a remote-worker target before creating an admission record, then
rechecks routing before execution. A local-agent or unassigned workspace returns
`async_requires_remote_worker`; no local process is started or contacted.
The task write rechecks workspace, session, tenant, and worker ownership.

Success returns the queued `task_id`, `conversation_id`, `status: queued`,
and `run_id: null` (execution begins when a worker claims the task). Submission
persists the prompt and dispatches the resume task using the same notification
and commit-outcome handling as native session resume. The Python async handler
and tool registration are removed. The old optional priority, email notification,
and arbitrary metadata fields are not part of this session-resume contract.

MCP `send_to_agent` now queues through the native task-creation pipeline.
Required fields are `agent_name`, `codebase_id`, and `message`; optional fields
are `priority`, `model`, `model_ref`, `worker_personality`, `deadline_seconds`,
and `notify_email`. The exact target
name is persisted in routing metadata and returned as `target_agent_name`.
An offline recipient can remain pending; eligibility is enforced again at worker
claim time, rather than treating a notification as authorization. Results use
the native creation shape, including `task_id`, status, and the optional `run_id`.

The Python named-agent adapter and its now-unused global workspace resolution,
model-catalog validation, and legacy queue imports are removed. Native routing,
workspace authorization, notification delivery, and commit-outcome reporting
are shared with `create_task`. Titles truncate message previews on Unicode
character boundaries; the complete prompt is preserved.

Caller-supplied arbitrary metadata is also rejected.
The old generated conversation label is not exposed as a persisted session;
use `send_message` or `send_message_async` with an existing session for
conversation continuity. These contract changes must be considered during the
full migration completion audit.

Native claims now honor existing `task_runs.deadline_at` values for queued runs.
The deadline is exclusive: a claim at or after it is rejected, and the extended
claim candidate query excludes that run. A run already started before its
claim deadline may resume; this deadline is distinct from its execution timeout.

The existing bounded recovery/reaper sweep also selects pending or assigned
tasks with expired, unleased queued runs. Recovery locks the parent task and
active runs, rejects ambiguous or cross-tenant run state, and atomically marks
both task and run failed. It records the routing failure, clears stale
notification/webhook receipts, settles the decision audit, and rechecks
authorization before commit. Existing sweep publication and completion feedback
then report the committed failure. Unknown commits halt the sweep as before.

MCP `send_to_agent`, `create_task`, and the native/legacy HTTP task-creation
routes accept `deadline_seconds` as an integer from 1 through 604,800 (7 days).
The server computes the absolute deadline from its trusted submission timestamp.
A deadline reserves a queued run in the same transaction as the task; target
agent, model, priority, tenant, and an existing same-tenant user are copied from
the authorized task. No task is published before that combined commit succeeds.

The task metadata records the generated `initial_run_id`; MCP and the legacy
creation response expose it as `run_id`. That ID reserves a queued run and does
not mean execution has begun. Without a deadline or notification email, the existing lazy run-creation
behavior is retained. Invalid durations fail before storage, and an uncertain
commit still returns the task ID for reconciliation. There is no automatic
retry that could create duplicate task/run pairs.

Task submission also accepts `notify_email` on both HTTP creation routes and
MCP `create_task` / `send_to_agent`. The address must pass the same validation
as native email delivery; null, empty, malformed, and non-string values fail
before storage. An email request reserves a queued run even without a deadline.
The run, its destination, and the task commit together; an unknown commit is
reported with the task ID for reconciliation. The existing native notification
worker handles eligible completion/failure messages, including expired queued
runs, using its durable delivery receipts and retry policy. Submission itself
does not send email. Delivery requires the notification worker and provider
configuration.

The Python MCP global workspace defaults are retired. `set_active_codebase`,
`get_active_codebase`, and `get_current_codebase` are not native tools. Clients
use tenant-scoped `list_codebases` / `get_codebase` and pass the selected
`codebase_id` explicitly to task and session operations. A server process
working directory or another caller cannot silently change that selection.
The Python implementations, class-wide default state, unused workspace-read
adapter, and voice-agent current-workspace wrappers have been removed.

`postgres::workspace_remove` supplies the transactional storage phase for
workspace removal. It locks the workspace and dependent tasks/sessions, checks
that tenant ownership agrees, rejects nonterminal tasks/runs, leases, recorded
agent ports, runtime configuration, Knative services, and unfinished lifecycle
operations, and rechecks authorization before commit. It explicitly removes
`task_runs` (which lack a task foreign key), then lets schema cascades remove
tasks, sessions, messages, outputs, run audits, and workspace watch controls.
An unconfirmed commit returns `OutcomeUnknown`; the caller must reconcile it.

The native `DELETE /v1/agent/workspaces/{id}` route and MCP `delete_codebase`
now invoke this storage phase after checking `codebases:delete` and workspace
write access. They stop a local agent only when the configured runtime owns it.
Deletion requires an empty body and no query parameters; MCP takes only
`codebase_id`. Success removes stored history, not source files. Missing or
foreign bindings fail closed with 403. Active work or recorded runtime resources
return 409; unknown commits return the workspace ID for reconciliation, including
in MCP tool errors. There is no forced-deletion flag or automatic retry.

The Python workspace DELETE route, MCP deletion adapter, bridge unregister
methods, and unused Redis deletion helper have been removed. Native workspace
reads use PostgreSQL rather than the old in-memory/Redis registry.

Remote/VM teardown remains a migration gap. The current branch has no Python
VM provisioner implementation: its fallback deletion method returned false,
while the old route still deleted the workspace record. Rust retains the record
and returns 409 while runtime resources are recorded. This intentionally changes
that failure behavior; it does not implement VM teardown. Runtime configuration
or a Knative service must not be manually cleared to bypass cleanup.

`marketing::spotless` now contains the request planner for all 27 legacy
Spotless marketing MCP tools, plus a bounded executor over explicit upstream
clients. The planner retains oRPC field names, defaults, GET request bodies,
and string/structured automation graphs. Its 55 request fixtures were captured from
`a2a_server/marketing_tools.py` using in-memory upstream stubs (no external
requests). Inputs follow the advertised schemas, reject unknown keys, bound
payloads/collections, and percent-encode zone IDs in query strings.

Automation creation and activation are separate outcomes. If activation fails
or permission is revoked after creation, the created automation response is
retained and activation is not reported as successful. Transport failures have
an unknown outcome and are never retried automatically. Credentials and upstream
addresses belong to configured clients, not tool arguments.

All 27 tools are registered in native MCP. Structured automation steps accept
`type`, `name`, and `config`; string steps retain the legacy shorthand behavior.

The Spotless adapter now has explicit account configuration and live policy
checks. `marketing::spotless::config::Config::load` reads a bounded,
deployment-owned JSON file with this shape:

```json
{
  "bindings": [{
    "tenant_id": "tenant-one",
    "account_id": "spotless-account-one",
    "orpc_address": "127.0.0.1:8081",
    "rust_address": "127.0.0.1:8080",
    "orpc_bearer_file": "/run/secrets/spotless-orpc",
    "rust_bearer_file": "/run/secrets/spotless-rust",
    "timeout_seconds": 30
  }]
}
```

Addresses must be explicit loopback socket addresses; an authenticated gateway
is responsible for any remote TLS connection. Credential paths must be absolute.
The operator must supply credentials scoped to the named upstream account.
Duplicate tenants and duplicate account/address combinations are rejected.
There is no default account or fallback to another tenant. Credentials are loaded
once and are not included in configuration errors or debug representations.

`spotless::access::authorize` verifies the caller through `IdentityVerifier`,
selects that tenant's binding, and asks OPA about the configured account resource.
The 11 reporting/recommendation tools require `proactive:read`; the 16 mutation,
generation, sync, and event tools require `admin:access`, consistent with the
existing marketing playbook executor. Policy denial and policy outage both
prevent access. Reauthorization is required before every upstream stage.

Set `CODETETHER_SPOTLESS_CONFIG_FILE` to the absolute path of this file before
starting the native server. Startup loads it once and rejects invalid settings.
Without this configuration, marketing calls return unavailable; there are no
implicit localhost account credentials. The old `MARKETING_TOOLS_ENABLED` and
`SPOTLESSBINCO_*_URL` variables do not configure the Rust adapter.

Migration `125_spotless_operations` and `postgres::spotless_operation` add durable
marketing mutation records keyed by verified tenant, subject, and operation key.
Admission stores the configured account, tool, and normalized request and commits
before returning a private execution receipt. A replay returns the stored record
without a receipt; a changed account, tool, or request conflicts. Attempt tokens
are excluded from returned records.

Creation and activation have separate journal states. The initial outcome and
activation request must commit before activation can begin. Activation rechecks
authorization and atomically claims its stage, so concurrent callers cannot both
claim it. A failed or uncertain activation preserves the original creation
result. Unknown commits and interrupted attempts require reconciliation; they
do not authorize automatic upstream retries. Recording an upstream result uses
the original private receipt, so a later policy revocation does not erase what
already happened.

Native MCP routes mutations through this journal before upstream I/O. Every
mutation takes an additional required `operation_key` (1–512 bytes), stable for
one logical operation. Reusing it returns the stored result with `replayed: true`
and sends no upstream request. Using it with a different request conflicts.
Read-only tools do not accept this key or create journal entries.

Responses contain `phase`, `initial_outcome`, and optional `activation_outcome`;
mutations also return `operation_key`. Outcomes include `state`, `body`, and
`http_status`. MCP marks failed, forbidden, incomplete, and unknown outcomes as
tool errors. If journal persistence is uncertain, the response retains the key
and any known upstream result. This response envelope replaces the old raw
upstream body. Inspect the stored outcome rather than resubmitting with a new
key after a timeout. Reauthorization occurs before each upstream stage.

The Python `marketing_tools.py` implementation and its legacy MCP registration
have been removed after native request, authorization, transport, journal, and
MCP integration checks. The captured Python fixtures remain as static JSON;
there is no Python dependency in the native marketing implementation.

## Tenant DNS and tunnel provisioning

`cloudflare::{setup,remove}` implements the tenant CNAME and ingress operations
through an explicitly configured loopback HTTPS gateway. `Config::new` requires
zone, account, tunnel, base domain, origin service, and origin TLS-verification
settings; it has no built-in production account IDs or ambient credentials.
The caller supplies the gateway's `LocalClient` and a live authorization callback
that runs before every request. The gateway forwards `/client/v4` to Cloudflare
and handles remote TLS using the deployment's normal trust configuration.

The implementation uses the existing [DNS records API](https://developers.cloudflare.com/api/resources/dns/subresources/records/)
and [tunnel configuration API](https://developers.cloudflare.com/api/go/resources/zero_trust/subresources/tunnels/subresources/cloudflared/subresources/configurations/methods/update/).
No custom protocol or third-party Rust crate is needed. Setup reads the exact
hostname first and reuses only a proxied CNAME with the expected target and
`Tenant: <id>` comment. Conflicting records and ingress rules are rejected.
Unrelated tunnel configuration fields and ingress ordering are preserved, and
the final catch-all is required. Removal updates ingress before deleting the
matching tenant-owned record; an uncertain ingress write stops deletion.

Results distinguish invalid configuration, denied authorization, conflicting
ownership, HTTP rejection, and unknown outcomes. A tunnel failure retains the
confirmed DNS record ID. HTTP rejection is not proof that an upstream write had
no effect. Nothing is retried automatically, including connection failures or
malformed success receipts.

The configured native signup route uses the journaled coordinator described
below. Every writer must share its coordination convention: Cloudflare's update
replaces the configuration, and the transport adapter alone provides no locking
or compare-and-set guarantee. Unknown outcomes require reconciliation before
another write. The Python provisioning caller and DNS module remain while their
legacy workflow and deployment cutover are still in use. The native loopback
integration tests cover setup, record reuse, removal, ownership conflicts,
permission revocation, uncertain writes, and preservation of unrelated settings.

`postgres::tenant_provision::create_and_link` provides the database stage of
instance provisioning. Given an existing active/pending user, a stable tenant
ID, confirmed realm name, display name, and authorized plan, it creates the tenant and links
the user in one transaction. It locks the user first, rejects reassignment or
adoption of another existing tenant, and checks authorization before admission
and commit. A concurrent/repeated identical call returns the existing tenant
with `created=false`; a changed tenant, realm, display name, or plan conflicts.
Suspended/deleted users and missing users cannot create tenants.

The orchestrator must authorize the complete user/tenant/realm binding and
retain the intent before calling. A commit failure returns `OutcomeUnknown`;
replaying that same intent reconciles whether creation committed. There is no
unconditional unlink/delete compensation that could erase another attempt's
state. Real PostgreSQL integration tests cover concurrent replay, revoked
permission, foreign-tenant conflicts, and deferred commit failure without an
orphan tenant or partial user link. Keycloak realm provisioning, Kubernetes
provisioning, and their durable orchestration still need to be connected before
the Python instance-provisioning service can be removed.

`identity::tenant_realm::Import` builds a full Keycloak realm import with SPA,
API, and mobile clients, an initial admin user, and its `admin` realm-role
mapping. It uses the existing [Keycloak Admin REST API](https://www.keycloak.org/docs-api/latest/rest-api/#_realms_admin)
`POST /admin/realms`, rather than a sequence of partially completed client/user
creation calls. The caller supplies stable tenant/operation/admin IDs, secret
values from its secret store, and explicit redirect URLs and web origins.
Tenant and operation IDs are recorded as realm attributes. The import is not
Debug/Clone or publicly serializable because it contains credentials.

Public clients use authorization code flow with S256 PKCE. Password and
implicit grants are disabled, consistent with [OAuth security guidance](https://www.rfc-editor.org/rfc/rfc9700.html#section-2.4).
The API client supports service accounts and has no browser redirects. All
three clients include the API client audience in access tokens. Wildcard
redirects/origins are rejected; HTTP redirects are limited to loopback, and
mobile callbacks may use the explicit `codetether` scheme. Email verification
is enabled for the realm; the caller explicitly supplies whether the initial
user's email has already been verified. This intentionally replaces the Python
service's password grants, wildcard redirects, and blanket verified-email flag.

A fresh authorized `LocalClient` carries the admin bearer through the loopback
HTTPS gateway. `send` checks authorization immediately before its one request;
201 returns the accepted realm/admin IDs, 409 conflicts, and a network failure,
redirect, or unexpected response leaves the outcome unknown. It never retries,
changes realm names, or deletes an existing realm. The orchestrator must reserve
and retain the operation and reconcile uncertain outcomes before sending again.
This is not yet connected to the native tenant-provisioning workflow. Admin
credential acquisition, durable reconciliation scheduling, deletion, client-secret retrieval,
and browser-login validation remain to be migrated/connected before removing
`a2a_server/tenant_service.py`.

The optional live import test starts its own disposable Keycloak 26.1.4, checks
clients and admin-role mapping, and obtains an API service-account token to
check the audience. It uses Docker by default; alternatively set
`CODETETHER_KEYCLOAK_TEST_HOME` to an unpacked Keycloak distribution with a
compatible Java runtime. The test copies it into a temporary directory and
uses an empty development database, never an existing server. Run:

```sh
cargo test --manifest-path rust-api/Cargo.toml --locked --offline \
  --test tenant_realm real_keycloak_import_creates_clients_admin_mapping_and_api_audience \
  -- --ignored --exact
```

`Import::inspect` now provides read-only reconciliation evidence for a retained
import intent. It checks the tenant/operation attributes and configured realm
settings, each exact client ID, redirects, PKCE flags, audience mapper, API
secret, initial user profile, admin role definition and assignment, and password
credential presence. Authorization is checked before and after every read.
Client UUIDs and user IDs are encoded as path components. Unexpected, ambiguous,
or changed resources fail explicitly; missing realms return `None` and never
trigger an import or a new name. The final realm read rechecks ownership markers.

The result is an observation, not a transaction across Keycloak resources or
proof of the user's plaintext password. Keycloak does not expose that value.
Concurrent external changes can still happen between reads. The caller must
retain the original durable operation and secret references, and must not treat
absence or mismatch as automatic permission to resend, overwrite, or delete.
Live tests also change client grant policy, remove the admin role mapping, and
rotate the API secret to verify these no longer match the original intent.

`postgres::tenant_provisioning::run` connects realm import/inspection to atomic
local tenant creation. Migration 126 records one initial provisioning operation
per user, with unique tenant and realm names. Admission locks the existing user,
checks active/pending status and the current tenant link, reserves the import,
and commits before any Keycloak request. Replays must match the complete
non-secret realm configuration, display name, operation ID, and secret version
references. The trusted secret-store adapter must resolve an immutable version
to the same value; plaintext passwords and client secrets are stripped from the
journal and never returned in workflow results.

A confirmed import advances to `realm_confirmed`, then creates/links the local
tenant and records `completed`. If local creation fails, replay resumes that
database step without another import. An unresolved import is inspected only;
an absent realm remains an unknown outcome and does not authorize resending.
An explicit upstream refusal is retained as `rejected` for operator resolution.
If authorization fails inside `Import::send` before any network I/O, the journal
returns to `ready`; a later authorized call can reserve that unsent attempt.
Changing permissions during admission rolls back the reservation. Completed
results still require current authorization and the same active user binding.

This coordinator performs no DNS/Kubernetes provisioning yet and is not mounted
as a signup route. The caller supplies live authorization for the entire
user/tenant/realm binding, a current Keycloak admin client, and immutable secret
versions. It is the first two stages of the native provisioning workflow, not a
claim that the Python signup service can already be deleted.

The focused PostgreSQL test exercises durable admission, secret redaction,
intent conflicts, user unlinking, an accepted realm followed by a failed local
commit, uncertain imports, explicit rejection, and authorization revoked before
sending. It uses a disposable database and loopback Keycloak responses:

```sh
cargo test --manifest-path rust-api/Cargo.toml --locked --offline \
  --test postgres_wire tenant_provisioning_journals_imports_and_recovers_database_failures \
  -- --ignored --exact
```

`identity::keycloak_service_account::exchange` obtains a provisioning credential
using Keycloak's [client credentials grant](https://www.keycloak.org/docs/latest/server_admin/#_service_accounts).
It posts a percent-encoded form to the configured realm's token endpoint through
the loopback TLS gateway. The operator supplies the client ID and secret, and
must configure the service account's required admin roles and role scopes.
There is no admin username/password grant, ambient credential lookup, refresh
fallback, or automatic retry in this production adapter.

Authorization is checked before issuance and before releasing the returned
token. Token type, header safety, and integer lifetime are validated; a monotonic
deadline starts before the exchange, with a 30-second safety margin. Tokens and
account inputs are not printable/serializable. `Token::client` produces an
explicit bearer client; callers retaining that client must still check
`Token::is_valid` before every request. Refresh tokens are not retained.

`tenant_provisioning::run_service_account` connects this exchange to the durable
provisioning coordinator. It gets a fresh token per workflow invocation and
couples token validity to the authorization callback throughout import,
inspection, and database admission. Secret-store configuration and signup-route
startup wiring remain unfinished. The local Keycloak test bootstraps only its
isolated fixture using an admin login, then uses the native service-account
exchange for realm creation, recovery inspection, and the tenant API token.

In the tested Keycloak 26.1.4 instance, the token minted before realm creation
did not expose the newly created realm's full management representation.
Obtaining a fresh service-account token before recovery resolved this without
weakening inspection or broadening the client's role scopes. The coordinator
wrapper obtains a fresh token for each invocation for this reason as well as
normal token expiry.

## Versioned provisioning secrets

`vault::Store` implements the existing [Vault KV v2 API](https://developer.hashicorp.com/vault/api-docs/secret/kv/kv-v2)
through an explicitly configured loopback TLS gateway. The operator supplies a
Vault token and mount; it does not read ambient credentials. Vault authentication
uses `X-Vault-Token`, separately from any gateway bearer. The caller's authorization
callback must bind the requested key/version and check token validity as needed.

Writes always include compare-and-set: version zero creates a previously absent
key, and a positive version requires that exact current version. Success must
return the expected next version. A transport error or malformed receipt is an
unknown outcome, never an invitation to overwrite without CAS. Reads require an
exact version and reject mismatched metadata; missing or deleted versions never
fall back to the newest value. Version references are canonical Vault read paths
and can be stored in the provisioning journal without their secret contents.
Deletion soft-deletes only the selected version, preserving other history.

Secret data is bounded to 64 KiB. Secret/token containers have no Debug or
serialization implementation; the application accesses secret data explicitly.
Read authorization is checked before the request and before exposing the result.
The adapter performs no automatic credential refresh, retries, or key listing.
Vault authentication lifecycle, provider-key endpoints, signup configuration,
and secret retention/cleanup remain to be connected before replacing the Python
Vault client. Existing version retention must preserve secrets needed by active
provisioning attempts.

`cargo test --manifest-path rust-api/Cargo.toml --locked --offline --test vault`
runs loopback transport/error tests. Add `-- --include-ignored` to run the live
KV test with a local Vault binary (optionally selected by
`CODETETHER_VAULT_TEST_BINARY`). It starts an isolated in-memory server on a random
loopback port, disables writing the development token to the user's token file,
and stops the process afterward. Verified with Vault 1.15.4; no live deployment
or existing Vault data is used.


`postgres::tenant_provisioning_secrets::run` connects these versioned reads to
realm provisioning. Supply a public tenant profile, exact password/API-secret
versions, and operator-owned Keycloak service configuration with its own exact
secret version. Each KV object stores the credential under the string field
`value`. The wrapper validates the public profile before fetching credentials,
checks request authorization and access to all three versions throughout the
workflow, and obtains a fresh Keycloak service token. Missing, deleted, malformed,
or forbidden versions stop provisioning; it never substitutes another version.
The durable journal contains canonical password/API-secret references, never
credential values. The caller must bind authorization to the supplied user,
tenant, profile, and versions. Public signup intake and secret creation/retention
are still separate integration work.

Run `cargo test --manifest-path rust-api/Cargo.toml --locked --offline --test tenant_provisioning_secrets`
for denied, invalid, missing, and revoked credential checks. The focused PostgreSQL
provisioning test above also exercises Vault reads through token exchange and
realm import to the committed tenant link, verifying the journal excludes secrets.

### New-user enrollment

`postgres::tenant_provisioning_secrets::signup` adds local enrollment to the same
Vault-backed workflow. It requires the local user ID to equal the Keycloak admin
subject ID and rejects `email_verified=true`. After resolving the pinned secrets,
`tenant_signup::prepare` atomically creates an unverified local user and a `ready`
provisioning operation. The local password field is disabled (`!`); the credential
is used only for Keycloak. Migration 127 records signup provenance so an existing
user or a provisioning operation from another path cannot be adopted by signup.

Concurrent identical enrollment attempts converge on the same record. Changed
intent, duplicate email, foreign tenant links, and inactive users are rejected.
Authorization is checked before the transaction and before committing. A failed
commit is treated as uncertain, and the same retained intent can be replayed.
The normal coordinator then reserves and sends the realm import and links the
tenant. Enrollment and realm provisioning are separate durable stages; failure
after enrollment retains the pending user for recovery.

The configured native HTTP route uses this service through the retained-bundle
workflow described below. The Python signup route remains while dedicated
instance provisioning and deployment cutover are unfinished.
The focused PostgreSQL provisioning test covers enrollment rollback, concurrent
replay, account conflicts, and the complete Vault-backed signup service flow.

### Signup request preparation

`tenant_signup::Input::parse` accepts the registration UI's JSON fields
`org_name`, `admin_email`, `admin_password`, and optional `plan`. It bounds the
payload and credential sizes, validates the organization/email, and accepts
`free`, `pro`, or `enterprise` (missing/null defaults to `free`). Calling
`new_attempt` creates stable operation, user, and tenant IDs, the organization
slug, and an API client secret from OS entropy. Failure to obtain entropy returns
an error. Credential-bearing input and attempt types do not implement Debug or
serialization; access to their secrets is explicit.

The attempt must be retained durably, with credentials in Vault, before starting
external provisioning. Reconstructing a new attempt is not a retry; the native
HTTP intake recovers the original reservation before provisioning.

Provisioning requests now carry a typed plan through enrollment, the operation
journal, and tenant creation. The authorization callback must authorize that
plan as part of the full intent. Parsing a plan does not establish payment or
entitlement. A retry cannot change the plan. Migration 128 adds `free` to older
native operation intents, matching the behavior they originally used.

### Durable signup attempts

`tenant_signup::storage` retains a complete attempt in one Vault KV v2 record:
validated input, generated operation/user/tenant IDs, slug, and both credentials.
`reference` computes `signup-attempts/<operation-id>?version=1` under the configured
mount before any network request. The intake layer must durably retain that
reference before calling `save`. Save uses CAS 0 and never replaces an existing
attempt. The bundle has an internal versioned schema; it is not a new network
protocol.

After a lost write receipt, `load` reads only the retained version and reconstructs
the same attempt. It validates identifiers, the slug's relationship to the tenant,
the input, and the record's binding to its Vault path. Missing/deleted records
return no attempt; malformed or mismatched records fail. No retry generates fresh
IDs or falls back to a newer version. Callers must authorize access to the exact
reference; the reference alone grants no signup authority. Credential-bearing
bundles stay in Vault and are not included in the provisioning journal.

The storage round-trip and lost-response recovery tests are in
`tests/tenant_signup_storage.rs`; the existing isolated live Vault test also covers
complete signup bundles, duplicate creation, path substitution, permission
revocation, and deletion. Native HTTP intake retains the reference and invokes
the stored-attempt provisioning service.

### Provisioning a stored signup

`postgres::tenant_signup_stored::run` accepts the retained bundle version,
operator-owned service configuration, and realm domain/redirect configuration.
It loads the validated attempt, resolves the pinned Keycloak service credential,
enrolls the local user, and runs the durable realm/tenant workflow. No new IDs or
credentials are generated while resuming. The bundle's user ID becomes the
Keycloak subject ID, the selected plan is retained, and email starts unverified.
Both password and API-secret references in the journal point to the immutable
bundle version; their values remain outside the journal.

The secret callback authorizes the exact bundle before loading it. After loading,
the attempt callback must authorize its full identity, plan, and configured realm.
Both callbacks are checked throughout subsequent operations, including service
credential loading and the existing coordinator's commit/network boundaries.
A denied attempt cannot enroll a user or request a Keycloak token. Missing or
malformed bundles do not fall back to another version.

The focused PostgreSQL provisioning test exercises bundle creation, loading,
service-token exchange, realm import, tenant linkage, and replay. It asserts a
single realm import, preserved subject/plan, denial before enrollment, and no
credential values in the journal. The native HTTP intake uses this service path.

### Retaining the initial Vault reference

Migration 129 adds `signup_intakes`. `postgres::signup_intake::reserve` atomically
binds a retry key to the first proposed attempt's operation/user/tenant IDs, exact
Vault reference, and public signup input. It stores no password or API secret.
It performs no Vault I/O. Request authorization runs before the transaction and
before commit; callers must bind it to the retry key and submitted signup intent.

Only a confirmed initial commit returns `initial=true`, granting the caller the
initial bundle-write claim. Concurrent or later calls with the same public input
return the original reference and `initial=false`, even if they propose freshly
generated IDs. They must load that reference rather than write another bundle.
Changed public input or identifier collisions conflict. A commit failure is an
unknown outcome and never grants a write claim.

Before resuming, the intake layer must check `Reservation::matches` against the
recovered bundle and verify the submitted credentials against it. Public input
matching alone does not authenticate a retry. If a reservation exists but its
bundle is missing after a crash, the outcome remains unresolved; this primitive
does not infer permission to resend a potentially completed write. The HTTP
handler returns an unavailable outcome with instructions to retain the same key.

The focused PostgreSQL provisioning test covers concurrent claims, replay with
new proposals, authorization revocation, deferred commit failure, collisions,
and absence of credentials in the retained row.

### Signup HTTP adapter

`postgres::tenant_signup_http::handle` implements `POST /v1/tenants/signup` with
JSON input and a required, single `Idempotency-Key` header (16–128 ASCII letters,
digits, hyphens, or underscores). The registration form retains a key in memory
for retries of the same payload. A changed payload receives a new key; neither
password nor retry fingerprint is persisted to browser storage.

The handler reserves the initial reference, saves only on the initial claim,
and invokes stored-attempt provisioning. A replay must match the original
identifiers, public input, and password before it can request a service token or
resume provisioning. Invalid/duplicate headers are rejected. Responses use
`Cache-Control: no-store`, omit secrets, and provide the expected tenant, realm,
SPA client, and login URL fields. Unknown write/commit outcomes return 503 and
instruct callers to retry with the same key.

The runtime mounts this adapter with the configuration below. The handler's
repeated policy callback is for authorization; admission counts a request once.
Dedicated instance deployment remains separate. Without DNS configuration, success reports
`identity_ready` with null instance fields. Confirmed DNS setup returns the shared
URL and `shared` status. The focused
PostgreSQL test exercises the handler's complete flow, identical replay, password
mismatch, and invalid HTTP headers using mock Vault/Keycloak transports.


### Enabling the native signup route

Set `CODETETHER_SIGNUP_CONFIG_FILE` to an absolute operator-owned JSON file.
Without it, `/v1/tenants/signup` returns 503 `signup_disabled`. Invalid configuration
fails startup. The file configures local TLS gateways, token-file paths, an exact
Vault service-credential version, permitted public plans, and a shared request quota:

```json
{
  "vault_address": "127.0.0.1:8200",
  "vault_token_file": "/run/secrets/signup-vault-token",
  "vault_mount": "secret",
  "keycloak_address": "127.0.0.1:8080",
  "keycloak_gateway_token_file": "/run/secrets/keycloak-gateway-token",
  "service_secret_version": "/v1/secret/data/service/keycloak?version=1",
  "service_realm": "master",
  "service_client": "provisioner",
  "domain": "example.test",
  "public_keycloak_origin": "https://auth.example.test",
  "web_redirects": ["https://app.example.test/api/auth/callback/keycloak"],
  "web_origins": ["https://app.example.test"],
  "mobile_redirects": ["codetether://callback/app"],
  "allowed_plans": ["free"],
  "requests_per_minute": 10
}
```

The Vault service record must contain its credential in the string field `value`.
The configured gateways must supply TLS to their upstream services. Token files
are read at startup and never included in diagnostics. Plan parsing does not
establish payment: only explicitly listed plans may use this public route.

OPA checks the existing `auth:register` action at each authorization boundary
using an explicit anonymous subject and a signup resource. Request claims never
supply roles or an authenticated identity. Denial or an unavailable OPA blocks
provisioning. The configured origin list rejects foreign browser origins and
permits preflight only for POST with Content-Type and Idempotency-Key. Responses
for an allowed browser origin include CORS headers, including errors.

Migration 130 adds a single database-backed quota shared by all API processes.
It uses the database clock and counts POST requests once before the handler;
exhaustion returns 429 with `Retry-After: 60`. Preflights do not consume quota.
This is a deployment-wide limit, not a client-IP limit; it makes no trust
assumptions about forwarded IP headers. Database failures deny admission.

Validation covers configuration rejection, disabled routing through the real
application host, configured signup with mock OPA/Vault/Keycloak, CORS preflight,
policy denial, shared quota concurrency, expiry, and commit failure. This does
not complete dedicated instance provisioning or the deployment switch from Python.

### Recoverable tenant DNS setup

`cloudflare::inspect` reads the tenant-tagged CNAME, validates the exact expected
tunnel rule, and rereads DNS to detect a change during inspection. It reports
complete or partial state without modifying either resource. Foreign ownership,
conflicting routes, malformed tunnel configuration, and revoked permission fail
inspection. These separate reads do not constitute an atomic provider snapshot.

`postgres::tenant_dns::setup` journals the exact zone/account/tunnel, hostname,
service, and TLS settings in migration 131's `tenant_dns_operations` table before
network writes. A dedicated PostgreSQL connection holds a session advisory lock
for the shared account/tunnel across reservation, remote work, and receipt
recording. Every writer to that tunnel must use the same coordination convention
and database; it cannot fence external Cloudflare writers.

An initial confirmed reservation runs setup once. Replays of unresolved work only
inspect: complete matching state records confirmation, while absent or partial
state remains an unknown outcome. Unresolved work blocks new operations on that
shared tunnel to avoid overwriting a potentially pending configuration write.
Confirmed identical operations return their retained receipt; changed intent
conflicts. This is operation recovery, not continuous drift monitoring.

Cloudflare transport tests cover read-only inspection, and the focused PostgreSQL
provisioning test covers concurrent identical setup, failed reservation commits,
unknown writes, partial recovery, shared-tunnel blocking, and eventual read-only
confirmation. The configured signup route invokes this stage before advertising its shared
tenant URL. No live DNS was changed during validation.


### Optional signup DNS configuration

Add a `dns` object to the signup configuration to enable the journaled Cloudflare
stage after identity provisioning. Omitting it or setting it to null leaves DNS
disabled. Every configured field is required; no production identifiers or
credentials are inferred:

```json
"dns": {
  "address": "127.0.0.1:8090",
  "token_file": "/run/secrets/cloudflare-gateway-token",
  "zone": "configured-zone-id",
  "account": "configured-account-id",
  "tunnel": "configured-tunnel-id",
  "domain": "example.test",
  "service": "https://ingress.local:443",
  "no_tls_verify": false
}
```

The loopback gateway must authenticate and protect its Cloudflare upstream.
The DNS domain may differ from the identity realm domain. OPA receives the
configured DNS intent alongside the signup resource, and its decision is
rechecked during DNS work. Secrets are not included in policy input.

Only a confirmed DNS/tunnel operation produces `instance_url` with the tenant
hostname and `provisioning_status: "shared"`. This URL targets the configured
shared service; it does not mean a dedicated Kubernetes instance was created.
An uncertain DNS write returns an error without advertising a URL. Retrying the
same signup key reuses the existing identity and inspects the DNS operation;
it does not recreate the realm or repeat uncertain DNS/tunnel writes.

The PostgreSQL HTTP integration test runs with DNS disabled, enabled, and an
injected lost tunnel-write response. It checks exactly one realm import, CNAME
creation, and tunnel update, followed by read-only recovery of the lost receipt.

## Native dedicated-instance manifests

`tenant_instance::render` builds the namespace, apps/v1 Deployment, core/v1
Service, and external route for a dedicated tenant instance. It accepts an
operator-owned JSON pod spec rather than inferring an image, database credential,
identity setup, or gateway. The pod must include exactly one `a2a-server`
container. Rendering binds its TENANT_ID and USER_ID and applies the same free,
pro, agency, and enterprise CPU/memory/replica values as native instance scaling.
It preserves sidecars, arguments, volumes, secret references, security settings,
and resource quantities other than the tier-managed CPU/memory fields.

The namespace and Kubernetes resource names derive from the stable tenant ID;
the public hostname uses the organization slug. This avoids overflowing the
namespace name when a valid long organization name becomes a signup slug.
Service selectors bind both the application name and tenant label. The configured
service port targets the pod's supplied server/gateway on that numeric port.
The pod template must arrange a reachable listener; the renderer does not change
the Rust API's loopback transport boundary.

Routing is explicit: Gateway API `gateway.networking.k8s.io/v1` HTTPRoute attaches
to an operator-selected Gateway namespace/name/listener, or
`networking.k8s.io/v1` Ingress preserves compatibility with existing ingress
controllers and cert-manager ClusterIssuer configuration. Kubernetes recommends
[Gateway API](https://kubernetes.io/docs/concepts/services-networking/gateway/)
for new routing and documents [Ingress as frozen but supported](https://kubernetes.io/docs/concepts/services-networking/ingress/).
The Gateway and TLS listener, including permission for tenant-namespace routes,
are infrastructure prerequisites; the tenant renderer does not create them.

Rendering performs no cluster writes, secret copying, or readiness claims.
Authorized secret/service-account provisioning, durable resource creation,
readiness observation, and signup integration remain to be implemented before
this replaces the Python Kubernetes provisioner. Tests cover all four tiers,
configuration preservation, matching selectors/backends, both routing formats,
long slugs, and invalid scopes/templates.

`tenant_instance::api::prepare` now wraps rendering in immutable, operation-bound
resource intents. `Prepared::create` sends one POST; it neither retries an
uncertain write nor adopts an object on conflict. `Prepared::lookup` is read-only
and verifies the operation annotation, tenant labels, desired configuration,
UID, and resource version. Only an exact Kubernetes NotFound status counts as
absence. Server-defaulted object fields and canonical whole-core CPU quantities
are accepted; changed desired fields or extra array entries are rejected.
Authorization is checked before and after network I/O. Loss of authorization or
an invalid receipt after a write reports an uncertain outcome.

Callers must durably retain the operation and full intent before each creation,
reconcile uncertain writes by lookup, and provide namespace prerequisites before
creating dependent resources. This adapter does not yet supply that journal,
secret/service-account provisioning, readiness checks, or signup orchestration.
Mock-server tests cover creation and lookup of all resource types, conflicting
ownership, missing resources, authorization revocation, and CPU normalization.

The adapter also offers read-only controller observations:

- `Prepared::rollout` requires the Deployment controller to have observed the
  current generation, with every desired replica updated, ready, and available.
  A current failure condition reports `Failed`; stale status remains `Pending`.
- `Prepared::route_acceptance` requires current `Accepted=True` and
  `ResolvedRefs=True` conditions for the configured HTTPRoute parent and an
  explicit expected controller name. Missing or ambiguous status stays pending.

Both verify resource ownership and authorization before returning an observation
with its UID and resource version. These are controller observations, not proof
of public DNS, Gateway programming, TLS, or application health. Ingress readiness
and the final end-to-end signup readiness gate still need orchestration.

`postgres::tenant_instance_resources::ensure` adds the per-resource durable
journal (migration 132). Callers supply a stable cluster key shared by every
writer, the tenant, and a prepared resource intent. A session advisory lock
serializes that cluster/resource path. The full intent is committed before any
POST. Replays use GET, verify the intended ownership/configuration, and reject a
changed UID after confirmation. A missing object after an uncertain write stays
uncertain; it does not trigger automatic recreation. An explicit pre-send
permission failure releases the reservation because no write was attempted.
Confirmed resources are re-read rather than accepted solely from saved state.

The caller must authorize the cluster and complete intent, provision namespace
prerequisites in order, and retain the original operation/configuration across
retries. Pod configuration in the journal should use secret references rather
than inline credentials. This primitive does not yet orchestrate the complete
instance or attach it to signup. Disposable-PostgreSQL tests cover concurrent
calls, changed intents/UIDs, admission and receipt commit failures, lost HTTP
responses, missing resources, and read-only recovery.

`postgres::tenant_instance_provisioning::run` coordinates the complete rendered
resource set. Migration 133 retains the whole immutable plan, including the
Gateway controller identity, before admitting individual resource writes. A
cluster/tenant advisory lock serializes attempts. Changed plans conflict even
when an earlier attempt created only some resources. The coordinator then runs
the per-resource journal in namespace, Deployment, Service, and route order.
It reads rollout and route acceptance after creation, checks that the observed
UIDs still match the creation receipts, and returns the hostname, namespace,
resource receipts, and controller states. It does not wait indefinitely or
report public reachability from those controller states.

The same request resumes a partial attempt without repeating an uncertain write;
a confirmed missing resource still requires reconciliation. Referenced secrets,
service accounts, Gateway/TLS infrastructure, and final application health checks
remain operator/orchestration prerequisites. Ingress returns no route-acceptance
state. Native signup can opt into this coordinator as described below. The disposable-PostgreSQL
test exercises plan admission failure, partial creation with a lost Service
response, changed-plan rejection, completion, and a fully read-only replay.

Native public signup now invokes this coordinator when its configuration includes
an optional `instance` object. Existing configurations without it retain the
identity-only or shared-DNS workflow. Example (all values are operator supplied):

```json
{
  "instance": {
    "address": "127.0.0.1:8091",
    "token_file": "/run/secrets/kubernetes-gateway-token",
    "cluster": "development",
    "domain": "example.test",
    "port": 8000,
    "pod": {
      "containers": [
        { "name": "a2a-server", "image": "registry.example/native-api:tested" }
      ]
    },
    "routing": {
      "kind": "gateway",
      "name": "edge",
      "namespace": "networking",
      "section": "https",
      "controller": "example.test/gateway-controller"
    }
  }
}
```

`address` must be a loopback authenticated Kubernetes gateway; the configured
pod must supply a reachable listener, its runtime configuration, and any required
identity/proxy sidecars. No image, credentials, or infrastructure are inferred.
Ingress routing instead uses `{"kind":"ingress","class":"nginx","issuer":"letsencrypt"}`.
When DNS and instance provisioning are both configured, their public domains must
match. Invalid instance settings fail configuration loading before signup.

OPA's signup resource now includes `instance` with the cluster, expected
controller, and complete rendered resources. Policies must authorize that intent.
Successful signup responses include `instance_namespace` and the intended
`instance_url`. `instance_pending`, `instance_failed`, and `controller_ready`
describe observed provisioning state; none asserts successful public TLS or
application reachability. The registration page distinguishes these states.
Retries use the original signup key and immutable operation, and inspect existing
resources. Automatic completion polling, secret and service-account provisioning, and
final application health validation remain. Endpoint persistence is described below.

Migration 134 adds durable instance cluster ownership and controller observation
fields to tenants. The coordinator binds the existing `k8s_namespace`,
`k8s_external_url`, and `k8s_internal_url` fields atomically with initial plan
admission; it refuses to overwrite a different cluster or endpoint binding.
The internal URL uses the namespace-qualified service name and configured port
for in-cluster DNS resolution. Admission sets `instance_pending` and clears the
observation timestamp. A completed controller read records the resulting state
and timestamp in a separate transaction. A failed final commit can be recovered
by repeating the same plan, which re-reads resources without creating them again.

Authenticated `GET /v1/tenants/me` includes `instance_namespace`, `instance_url`,
`provisioning_status`, and `provisioning_observed_at`. These fields can be null for
older tenants or tenants without dedicated provisioning. The internal service
URL and cluster key are not exposed by this endpoint. The status describes an
observation at the supplied time, not a continuously monitored health guarantee.
Native instance deletion clears the binding and records `deleted`. Automatic
reconciliation and final public application reachability checks remain pending.

`postgres::tenant_instance_reconcile::page` resumes unfinished instance plans
without loading signup passwords, Vault bundles, or Keycloak credentials. It
reads at most 25 pending/failed tenants from the configured cluster, recovers the
original scope and resource tier from the saved manifests, and invokes the same
immutable-plan coordinator. The supplied operator configuration must still
match the stored plan. A bad or changed plan is reported per tenant; the cursor
continues past it so it cannot starve later tenants. Successful controller-ready
instances leave the pending scan. Explicitly deleted instances are excluded,
and the coordinator rejects stale attempts that would recreate them.

The caller must authorize the cluster scan and each candidate's full scope and
operator configuration. Permission checks remain live during resource work.
This bounded reconciliation entry point is tested against PostgreSQL, including
pagination, malformed plans, permission denial, receipt-failure recovery, and
explicit deletion. A scheduled worker and its workload identity still need to
be connected; this function alone does not start background polling.

`tenant_instance_reconcile::authorized_page` binds reconciliation to a live
identity verifier and OPA `tenants:write` checks. Scan requests identify the
cluster; per-tenant requests also carry the tenant, original owner, operation,
expected Gateway controller, and rendered resources. It does not reuse anonymous
public-signup authorization.

`signup_runtime::worker::Worker::start` runs those pages at a bounded interval
with an owned thread, cursor, counters, and explicit shutdown. It requires a
verified SPIFFE workload, pins its SPIFFE ID and tenant, and re-verifies it
throughout each page. Identity changes, revocation, and page-level policy failures
halt the worker. Dropping the handle wakes polling and joins the thread; a stop
request is also checked at authorization points within a running page.
Per-tenant provisioning errors remain visible in counters and can be revisited
in a later polling cycle. The integrated test proves that polling reuses existing
resources and stops when the workload identity is revoked.

Application startup can own this worker and supply its live workload verifier
as described below. No background identity or administrative role is fabricated.

To start tenant reconciliation with the API process, configure the existing
signup `instance` settings and SPIFFE trust bundle, then set:

```sh
CODETETHER_TENANT_RECONCILIATION_ENABLED=true
CODETETHER_TENANT_RECONCILIATION_TOKEN_FILE=/run/spire/controller.jwt
CODETETHER_TENANT_RECONCILIATION_INTERVAL_SECONDS=30
CODETETHER_TENANT_RECONCILIATION_PAGE_SIZE=10
```

The token path must be absolute. Intervals are 1–3600 seconds and pages contain
1–25 tenants. Enabling this without both signup instance configuration and a
SPIFFE trust bundle fails startup. The JWT-SVID must have a durable identity
binding and OPA authority for `tenants:write` on the intended cluster/tenants.
The operator's identity delivery service owns atomic replacement of the JWT-SVID
file; the Rust service does not mint credentials or extend their expiration.

`spiffe_service::ServiceIdentity` reloads the token and invokes native SPIFFE
verification for every check, including trust-bundle reload and current database
grants. SPIFFE identity, user ID, tenant, and authentication source stay pinned.
The application runtime owns the worker handle and stops it with its other
background services. Its status is available through
`runtime.loops.tenant_reconciliation_status()`; a halted worker can be stopped
and restarted explicitly. The executable integration test verifies startup and
an authorized scan with a real signed fixture, credential rotation, expired-token
rejection, and live grant changes. Provisioning still requires operator-provided
secret/service-account prerequisites and final public reachability validation.

## Native tenant secret copies

`tenant_instance::secret::Plan` copies an operator-selected `Opaque`,
`kubernetes.io/dockerconfigjson`, or `kubernetes.io/dockercfg` Secret into the
namespace derived from a tenant ID. Source namespace/name, UID, resourceVersion,
type, target name, owner, and operation are explicit. The reference-only intent
contains neither credential values nor hashes of them. Source data is loaded
only after authorization and must still match the selected UID/version/type.

The adapter creates an immutable Secret with tenant and operation ownership
metadata. It copies data and the selected type, not the source's annotations,
owner references, or service-account identity. Read-only inspection requires
exact credential data and ownership; a same-name Secret is not sufficient.
Source rotation conflicts, and an uncertain write is never retried by this
adapter. Authorization is checked around reads and before creation; losing it
after a write reports an uncertain outcome.

The provisioning coordinator still needs to journal this reference-only intent
and execute copies after namespace creation but before dependent workloads.
Until that integration is complete, namespace secret prerequisites remain
operator supplied. The Python provisioner remains in place for its remaining
unmigrated behavior. Mock-server tests cover source rotation, prohibited source
types, copied data, foreign targets, exact absence, and authorization changes.

`postgres::tenant_instance_resources::ensure_secret` now journals secret copies
using the same admission locks, commit checks, and confirmed UID protection as
ordinary instance resources. Its private resource dispatcher accepts only the
native manifest and secret-copy types. Secret journal rows contain the pinned
source reference and intended target metadata; data is fetched inside the
secret adapter after admission and is never passed to PostgreSQL.

Concurrent calls serialize into one creation followed by inspection. Lost write
responses remain unresolved until read-only inspection confirms the owned
copy. An absent target does not authorize another write. Changed source versions
or target UIDs conflict. Permission loss before the target POST releases the
reservation, allowing a later authorized attempt without stranding a copy that
was never made. The PostgreSQL integration test checks these cases and inspects
the stored journal to prove fixture credentials are absent. Configured secret copies are integrated into signup and namespace ordering
as described below.

Native signup and background reconciliation now accept `secret_copies` inside
the configured `instance` object. Each entry contains exactly these references:

```json
{
  "source_namespace": "operators",
  "source_name": "registry-credentials",
  "source_uid": "the-source-secret-uid",
  "source_version": "the-source-resource-version",
  "target": "pull-secret",
  "type": "kubernetes.io/dockerconfigjson"
}
```

Up to 16 copies are permitted, with unique target names. Supported types are
`Opaque`, `kubernetes.io/dockerconfigjson`, and `kubernetes.io/dockercfg`.
Credential values are not accepted in this configuration. The supplied pod spec
must refer to the target Secret where needed, for example through
`imagePullSecrets`, `secretKeyRef`, or a Secret volume.

The complete instance plan includes these references before any cluster write.
The coordinator creates the namespace, journals and verifies every Secret copy,
and only then creates the Deployment, Service, and external route. Failed or
uncertain copies stop dependent creation. Signup and background OPA requests
include the same reference-only copy intents. Reconciliation uses those same
configured references; changing a pinned source or target conflicts with an
existing plan. Existing plans without copies retain their original format.

The combined signup test verifies namespace/Secret/Deployment ordering, one
creation per resource across signup retries and background reconciliation, and
absence of credential data in both policy requests and persisted plans. Managed service-account setup is described below. Final public reachability
validation remains unfinished.

## Managed tenant service accounts

An instance can now request creation of its own namespaced ServiceAccount:

```json
{
  "service_account": { "name": "tenant-runtime", "automount_token": false },
  "pod": {
    "serviceAccountName": "tenant-runtime",
    "containers": [
      { "name": "a2a-server", "image": "registry.example/native-api:tested" }
    ]
  }
}
```

These fields belong inside the existing `instance` configuration. The managed
name must match the pod's `serviceAccountName`; managing the built-in `default`
account is rejected. The token-mount choice is mandatory. Normal Kubernetes pod
settings can override account-level token mounting, so the full supplied pod
configuration remains part of authorization.

The service account is included in the immutable provisioning plan and OPA
resource context. It is journaled and created after the namespace and before
secret copies and workloads, with the same tenant/operation ownership and UID
checks used for other resources. Signup retries and background reconciliation
inspect and reuse it. This creates neither RoleBindings nor other Kubernetes
permissions and does not copy service-account token Secrets. Omit the setting
to continue using an account supplied by infrastructure.

Tests cover account ownership, explicit token settings, matching pod identity,
creation ordering, and reuse across signup and background reconciliation. Final
public application reachability validation remains unfinished.

## Public readiness probe transport

`http::client::proxy::ProbeProxy` provides a bounded GET of
`https://<tenant-hostname>/health/ready` through an explicitly configured loopback
forward proxy. It uses HTTP absolute-form requests
([RFC 9112 §3.2.2](https://www.rfc-editor.org/rfc/rfc9112.html#section-3.2.2)) and
`Proxy-Authorization` rather than origin `Authorization`
([RFC 9110 §11.7.2](https://www.rfc-editor.org/rfc/rfc9110.html#section-11.7.2)).
No new wire protocol or third-party Rust dependency is introduced.

The gateway must support forwarding absolute HTTPS URIs, verify the upstream
certificate and hostname, restrict destinations to the configured tenant domain,
and consume the proxy credential. A CONNECT-only proxy is insufficient: this
client does not implement TLS inside a tunnel. The local hop is plaintext within
the existing trusted loopback boundary. Requests prohibit cache reuse and storage;
redirects, proxy authentication failures, and application errors are returned
without following or retrying them. Responses are limited to 16 KiB and the
entire exchange has an explicit deadline of at most 60 seconds.

To enable public checks for signup and background reconciliation, add this
optional field to the existing `instance` configuration:

```json
"readiness_proxy": {
  "address": "127.0.0.1:8092",
  "token_file": "/run/secrets/readiness-proxy"
}
```

The proxy receives only its own credential, never the Kubernetes credential.
Authorization includes the gateway address and exact public probe URL. Probes
run only after Deployment readiness and, for Gateway routes, current controller
acceptance. Ingress routes require Deployment readiness before probing.

An HTTP 200 alone does not establish readiness: the JSON body must contain
`"status": "ready"` and `"tenant_id"` equal to the provisioned tenant. A failed
transport, non-200 response, malformed body or mismatched tenant leaves status
`public_pending`; a verified response produces `completed`. Authorization is
rechecked after network access and before committing the observation. This is a
point-in-time readiness observation through the configured trusted gateway, not
continuous monitoring or cryptographic workload attestation.

Reconciliation includes `controller_ready` and `public_pending` rows when a proxy
is configured, so checks can be enabled for existing immutable deployment plans.
Completed rows are excluded. Without a proxy, the previous controller-only
behavior remains. The native `/health/ready` endpoint retains its
incomplete-cutover 503 gate, so this does not claim the application migration is
complete or bypass missing runtime services.

## Retired Python tenant signup and current-tenant lookup

The duplicate Python implementations of `POST /v1/tenants/signup` and
`GET /v1/tenants/me` have been removed from `a2a_server/tenant_api.py`, together
with the signup-only request/response models and slug helper. These endpoints
must be routed to the Rust application. Python is no longer a fallback for
signup. The remaining tenant administration endpoints have also moved to Rust,
and the Python router and its server registration have now been removed.

The Rust signup path requires the configured signup services and an
`Idempotency-Key` header. The web registration form already supplies a stable
key for retries of unchanged input. Its integration test covers Keycloak/Vault,
DNS, instance creation, retries after uncertain writes, and background
reconciliation. Current-tenant lookup uses the verified identity and returns the
stored instance URL, namespace, provisioning status and observation timestamp.

The retained behavior intentionally does not include Python's destructive
best-effort rollback on a signup exception or its premature `completed` result.
The native operation journal retains uncertain work for reconciliation and
public readiness checks determine completion when configured. This removal
does not mark the whole Python runtime, tenant administration, or migration
complete.

## Native tenant administration

The Rust application also serves `GET /v1/tenants`, `GET /v1/tenants/{id}`,
and `PATCH /v1/tenants/{id}`. Global listing retains the legacy `super-admin`
requirement through the dedicated OPA `tenants:list` permission; this role alone
does not gain tenant mutation or other administrator permissions. Item lookup
and updates require OPA `admin:access`, as in the former Python dependency.

Listing accepts `limit` (default 100, range 1–1000) and nonnegative `offset`,
orders by creation time descending with ID as a deterministic tie breaker, and
retains the legacy page-count meaning of `total`. Responses contain only ID,
realm, display name, plan, Stripe customer/subscription IDs and timestamps.
Updates accept only `display_name` and `plan`; absent or null values leave the
corresponding field unchanged. Changing this metadata does not trigger billing
or workload scaling. The row stays locked through the update and final live
identity/OPA check; revocation rolls back the transaction. An uncertain commit
returns an explicit unavailable result rather than claiming the update failed
without side effects.

### Tenant session kill switch

Migration `181_tenant_session_stop` installs a durable switch. Both methods
require OPA `admin:manage_tenants` and a verified tenant. The API rejects
tenant overrides. Use `Content-Type: application/json` for POST.

| Request to `/v1/tenants/me/kill-switch` | Effect |
| --- | --- |
| GET | Read the tenant ID, `enabled`, `active_sessions` and `pending_cancellations` |
| POST `{"enabled":true}` | Stop sessions across every workspace and block new execution |
| POST `{"enabled":false}` | Reopen admission without reviving stopped sessions or clearing cancellation requests |

Enabling sets nonterminal `sessions.worker_status` to `stopped`, leaves history
intact, and requests cancellation of running, worker-owned task runs. The
response counts newly changed sessions and newly requested cancellations.
Transitions record the authenticated actor in `tenant_session_stop_events`.
Repeat enables rescan without duplicating requests. After an unknown commit
outcome, read the switch before retrying. Queued work can run after reopening.

The `active_sessions` count includes tenant sessions marked `running` or
`active`. The stored status records the administrative stop. Process exit is
asynchronous. The `pending_cancellations` count tracks unacknowledged requests.
Keep the switch enabled through shutdown. Updated native workers poll
`/v1/worker/runs` every five seconds during session execution and exit only
on a matching worker, task, run and resume attempt. A process exit interrupts
all work in that process. It leaves cancellation pending because it cannot
confirm cleanup of descendants. The local process monitor stops only its own
agents with an in-flight prompt. Idle workers remain registered.

Deploy the API migration and updated agent together. Disconnected or older
workers, external jobs already launched, and independently managed runtimes
require separate shutdown verification. Login sessions are unaffected.

To check tenant isolation, status updates, admission, and worker exit, run
these focused tests from the repository root. The PostgreSQL tests use
disposable containers and the runtime test requires OPA.

```sh
cargo test --manifest-path rust-api/Cargo.toml --locked --offline --test migrations
cargo test --manifest-path rust-api/Cargo.toml --locked --offline --test postgres_wire native_migrations_initialize_skip_and_rollback_failed_batches -- --ignored
cargo test --manifest-path rust-api/Cargo.toml --locked --offline --test postgres_wire native_runtime_over_tcp_rechecks_tenant_ownership -- --ignored --nocapture
cd codetether-agent
cargo test --locked --offline -p codetether-a2a-http --lib worker::cancellation
cargo test --locked --offline -p codetether-native-worker --lib claimed
```

## Current user profile

`GET /v1/users/me` now runs in Rust; its duplicate Python handler and response
model have been removed. The response preserves the nine profile fields: ID,
email, first and last name, status, email verification flag, monthly tasks used,
task limit, and creation timestamp. No password hashes, reset tokens, or other
user-table columns are selected.

The handler requires a verified human identity and OPA `users:profile`
authorization for its own user ID. API keys also need the corresponding scope
(or `users:*`). Workload identities are not eligible for this self-profile rule.
The durable row must be active and match both user ID and tenant; an unassigned
user must match a null tenant in storage. Identity and policy are rechecked
before releasing the profile, with a shared row lock protecting the snapshot.
Responses prohibit caching.

This route reads existing durable users, including those created by native
signup. It does not adopt a row by email or fabricate a profile from claims.
The old password login, password reset and user-registration endpoints remain
separate migration work; removing this profile handler does not retire them.

## Native password-reset storage operation

`postgres::password_reset::confirm` consumes an existing reset token and updates
the password in one PostgreSQL transaction. It locks the matching row, rejects
expired or duplicate token matches, clears the token and expiry on success, and
checks expiry again after hashing and the final authorization callback. A
second concurrent consumer cannot reuse the token. Revocation and expiry roll
back the password update; uncertain commits are reported without an automatic
retry. Resetting a password does not activate a suspended account.

Hashing uses the already-installed PostgreSQL `pgcrypto` extension with
`crypt(password, gen_salt('bf', 12))`. This adds no Rust package or Python runtime
dependency. The database remains a trusted credential processor: password and
token parameters must not be logged by database or gateway configuration. See
[PostgreSQL password hashing functions](https://www.postgresql.org/docs/16/pgcrypto.html#PGCRYPTO-PASSWORD-HASHING-FUNCS).
The operation accepts at least eight characters and at most 72 UTF-8 bytes,
rejecting embedded NULs and inputs that bcrypt would silently truncate.

Reset confirmation is now mounted through the public-account boundary described
below. Token issuance and email delivery remain migration work; the Python
request-reset handler remains until its complete replacement is verified.
Tests cover concurrent consumption, replay, expired and ambiguous tokens,
revocation rollback, expiry during processing and commit failure.


## Public password-reset confirmation

`POST /v1/users/password-reset/confirm` now runs in Rust and accepts JSON with
exactly `token` and `new_password`. The Python confirmation handler and its
request model have been removed. Success retains the existing message,
`Password updated successfully`; consumed, expired or ambiguous tokens return
400. Input validation failures return 422, unsupported content types 415, and
uncertain commits 503. Responses prohibit caching and contain no credentials.

This endpoint uses the existing signup configuration for its allowed web origins
and deployment-wide `requests_per_minute` quota. Missing configuration disables
it. Signup and reset confirmation share this quota; reset confirmation does not
contact Vault or Keycloak. Allowed CORS preflights consume no quota. OPA must
allow `auth:password_reset_confirm` on every repository authorization check; its
input contains only public action/resource metadata, never token or password.
Policy unavailability denies the reset. No ID, email or tenant supplied by the
caller can select the account independently of the reset token.

Integration tests exercise this boundary with real PostgreSQL and OPA, including
disabled configuration, foreign origins, preflight, content types, policy
unavailability, successful reset, replay and shared rate limiting.

## Durable reset-token issuance

Migration 135 adds a dedicated password-reset delivery queue.
`postgres::password_reset_issue::issue` rotates the matched user's reset token
and queues its email in one transaction, with live authorization checks before
and after writes. The token uses 32 random bytes from the existing PostgreSQL
`pgcrypto` extension and expires in one hour. The caller receives neither the
token nor a result indicating whether the email matched an account.

Queued records contain the stored recipient, expiry and token digest; they do
not contain another copy of the raw reset token. Issuing a replacement marks
older queued deliveries for that user as superseded. Sending and sent records
remain available for receipt reconciliation. The delivery worker must compare
the digest and expiry with the current user record before sending, so replaced
or already-consumed credentials are not delivered as current links.

Concurrent requests serialize on the user row. Authorization revocation or
queue insertion failure rolls back both token rotation and queue changes.
Commit uncertainty is reported without retry. Issuance does not change account
status or activate suspended users.

The configured reset-email worker below drains the queue. The native public
request endpoint and `/reset-password` web page expose this operation.

## Reset-email provider adapter

`notifications::password_reset::Sender` builds plain-text password-reset emails
and sends one request to an explicitly configured loopback mail gateway. The
sender address, gateway credential and HTTPS reset-page URL are operator-owned
configuration. Recipient addresses and 64-character reset tokens are validated;
URLs with existing queries, fragments, credentials or control characters are
rejected. The reset-page URL must name an implemented UI page; the adapter does
not create that page.

The adapter uses the existing SendGrid-compatible `POST /v3/mail/send` contract.
It disables click, open, subscription and analytics tracking and attaches only
the delivery ID as provider metadata. HTTP 202 means provider acceptance, not
inbox delivery. A 4xx response is a rejection; lost responses, other responses,
and authorization loss after sending are uncertain outcomes. No outcome causes
an automatic retry or redirect. See the
[Mail Send API](https://www.twilio.com/docs/sendgrid/api-reference/mail-send/mail-send).

The durable executor below claims queued attempts before calling this adapter
and verifies the current token digest, recipient and expiry under live
authorization. The web reset page supports both requesting and consuming links.

## Durable reset-email delivery executor

`postgres::password_reset_delivery::deliver_one` connects the reset queue to the
mail adapter. It authorizes scanning, claims one queued row with `SKIP LOCKED`,
and commits its `sending` state before any provider request. Concurrent workers
cannot claim the same queued delivery. The owner and tenant are included in
subsequent authorization checks; tokens and message contents are not.

Before sending, the executor locks the user and delivery in that order and
compares the queued recipient, digest and expiry with the current user record.
Consumed, replaced, expired or mismatched deliveries become `superseded` without
network access. The shared user lock stays held across the bounded gateway call
so token issuance or consumption cannot race this validation. This deliberately
means a concurrent reset or token rotation can wait for that gateway call. The
HTTP deadline is 15 seconds and the delivery transaction has a 30-second idle
limit. Expiry and authorization are checked immediately around the call.

A provider-accepted attempt becomes `sent` (provider acceptance, not confirmed
inbox delivery). Rejected or invalid messages become `rejected`, added by
migration 136. Lost replies, authorization loss after sending, and receipt-commit
failures retain `sending`. These ambiguous attempts are never automatically
resent. They require provider reconciliation or a new reset request rather than
blind retry.

Integration tests cover exclusive claims, superseded tokens, rejection, lost
replies, receipt-commit failure and a separate connection verifying that the
user row remains locked during sending. Startup polling is configured below.

## Managed password-reset mail worker

Set `CODETETHER_PASSWORD_RESET_MAIL_CONFIG_FILE` to an absolute JSON file to
start the worker with the Rust application:

```json
{
  "address": "127.0.0.1:8095",
  "api_key_file": "/run/secrets/mail-gateway",
  "from_email": "auth@example.test",
  "reset_url": "https://app.example.test/reset-password",
  "token_file": "/run/spiffe/mail-worker.jwt",
  "interval_seconds": 30,
  "batch_size": 10
}
```

The existing SPIFFE bundle configuration is required. `token_file` is a
rotatable JWT-SVID verified against that bundle and durable identity grants;
it is distinct from the mail-gateway API credential. Invalid configuration or
initial workload identity fails startup. With no file configured, the worker
does not start. The reset URL must point to an implemented UI page.

The worker pins its verified workload and tenant, rechecks identity and OPA
throughout every attempt, and uses `email:write` with gateway/from/reset-URL
context plus the delivery owner. The global scan uses global resource context;
current policies require administrative authority for that scan. Role changes
remain live; the worker does not pin old permissions. A denied check halts it.
Only this explicitly configured worker identity can authorize processing; user
sessions are not substituted.

Intervals are 1–3600 seconds, with batches of 1–25 attempts. Accepted, rejected,
superseded, uncertain and halted outcomes are observable through the runtime
worker status. Uncertain attempts remain durable and are not retried by polling.
The runtime owns the worker, wakes it on shutdown, and joins its thread; a
shutdown during sending cannot turn an uncertain delivery into a success.

Tests cover actual binary startup with JWT-SVID verification, configured polling,
real OPA role revocation, gateway delivery, and managed shutdown.


## Public password reset and web page

`POST /v1/users/password-reset/request` accepts exactly `{"email":"user@example.test"}`.
It uses the configured signup origin allowlist and shared public-account quota,
plus the public OPA action `auth:password_reset_request`. Existing and unknown
emails receive the same response. The application rejects issuance with 503 if
its configured mail worker is not running. Configure the signup boundary and
mail worker before enabling this flow; provider acceptance does not guarantee
inbox delivery.

The login page links to `/reset-password`. That page requests links or consumes
`?token=...` using `POST /v1/users/password-reset/confirm`. It removes the token
from the browser address bar after mounting, keeps it only in component memory,
and submits with no credentials, cache or referrer. Reloading after removal
requires reopening the email link. Configure `reset_url` to this page and
`NEXT_PUBLIC_API_URL` to the native API. These reset credentials update the local
account password; they do not change a Keycloak-managed password.

The superseded Python request handler is removed. Focused verification:

```sh
cargo test --manifest-path rust-api/Cargo.toml --locked --offline --test postgres_wire native_user_profile_checks_owner_tenant_and_live_authority -- --ignored --exact
cd web
npx jest --config jest.reset-password.config.cjs --runInBand
```

## Account API-key management

The native API owns `GET`/`POST /v1/users/api-keys` and
`DELETE /v1/users/api-keys/{id}`. Requests require a verified identity, a matching
active durable account and live OPA authorization. Each operation stays scoped
to that account, including administrators. The `user_api_keys` policy resource
allows account holders to manage their own keys; API-key callers additionally
need the corresponding scope and cannot create new keys.

Creation accepts `name`, optional `scopes` (default `tasks:read`, `tasks:write`),
and optional positive `expires_in_days` (at most 36500). Names are bounded to
256 bytes and scope arrays to 64 entries. PostgreSQL generates 32 random bytes
for the `ct_` credential and stores only its SHA-256 hash and display prefix.
The full credential appears only in the creation response. Listing projects
metadata without hashes or raw keys; deletion revokes the key. Responses disable
caching. A final identity/OPA check occurs before commit, so authorization loss
rolls back creation or revocation. A lost commit acknowledgement reports an
uncertain outcome without retrying credential creation.

The replaced Python API-key management routes and their request/response models
are removed. Production credential selection recognizes `ct_` bearer keys before
JWT parsing and authenticates them against the database. The integration test
passes a newly minted credential through this selector and checks live expiry,
revocation, suspension, scope changes, duplicate hashes and tenant reassignment.

`postgres::api_key_auth` keeps a SHA-256 digest rather than the raw credential in
its request identity. Every authorization check reads current key and user state;
key ID, owner and tenant are pinned for that request. Last-used time is recorded
at authentication, while subsequent checks are read-only so they do not block
an operation that is revoking its own credential. Missing, expired, revoked,
ambiguous or suspended credentials fail authentication. Database failures fail
closed. API keys cannot impersonate SPIFFE workers or enter worker streams.

The Python verification helper remains temporarily because Python endpoints and
Keycloak middleware still import it. It can be removed with those remaining
callers; native authentication does not invoke it.

## Local password verification

`postgres::local_password::verify` authenticates a local email/password against
an active durable user, returns the six public fields used by the login response,
and atomically records `last_login_at`. It serializes against concurrent password
resets with a user-row lock and rechecks authorization before commit. Missing,
ambiguous, suspended, unverified, malformed-hash and wrong-password cases all
reject credentials. Missing accounts still execute a synthetic bcrypt check.
Callers must apply public admission limits before invoking this operation.

The existing PostgreSQL `pgcrypto` service performs bcrypt. Its documented
[Blowfish variant](https://www.postgresql.org/docs/16/pgcrypto.html#PGCRYPTO-PASSWORD-HASHING-FUNCS)
is `2a`; the adapter uses that prefix to verify `2a` and Python-generated `2b`
hashes with passwords limited to 72 UTF-8 bytes and no NUL. Tests use actual
Python bcrypt fixtures for ASCII, Unicode and a 72-byte password, plus failure,
authorization rollback and commit-failure cases. Stored password hashes remain
unchanged. No Rust dependency or Python runtime call is introduced.

The public login endpoint and self-issued access-token verifier use this
operation, as described below.


## Native local-account login

`POST /v1/users/login` accepts exactly `email` and `password`, verifies the local
account, and returns `access_token`, `token_type`, `expires_at` and the existing
six-field public user object. It shares signup's configured origin allowlist,
preflight handling and public request quota, and requires OPA `auth:login`.
Configure that boundary as well as `JWT_SECRET` before exposing local login.
The Python local login endpoint and its models are removed; Keycloak login
remains a separate flow.

`JWT_SECRET` must be an explicitly configured random secret of at least 32 bytes
(maximum 4096); there is no generated fallback. `JWT_EXPIRATION_HOURS` defaults
to 24 and accepts 1–168. Missing configuration disables local login; malformed
configuration fails application startup. Restart after rotating the secret.

Local tokens use HS256 with `typ=codetether-access+jwt`, issuer
`urn:codetether:local`, audience `urn:codetether:api`, and integer issue/expiry
times. Their verifier is distinct from the RS256 Keycloak/SPIFFE verifiers,
following [JWT BCP](https://www.rfc-editor.org/rfc/rfc8725.html) guidance on
algorithm, audience and token-type separation. Previous Python-issued tokens
without this profile must sign in again. No new wire protocol or Rust dependency
is required.

The production credential selector accepts these tokens and rechecks the
account's active status and current database identity on every authorization
check. Request identity pins its tenant, and local tokens cannot authenticate
worker-only operations. Tokens expire normally; a password change alone does
not revoke already-issued tokens. Tests cover an independent Python-standard-
library signature fixture, expiry, tampering, login-to-profile access, suspended
accounts, and preservation of Keycloak authentication.


## Local registration on the shared signup coordinator

`POST /v1/users/register` accepts `email`, `password`, and optional `first_name`,
`last_name`, and `referral_source`. It now requires the same 16–128 character
`Idempotency-Key` as tenant signup. Reuse that key with the same input after an
uncertain response. Registration passes through the existing origin, quota and
OPA checks and provisions a free workspace with the native coordinator.

The coordinator can now enroll an explicit `local_account` profile alongside
its existing Keycloak-only mode. The mode and profile participate in retry
matching. Local profiles are retained in `codetether.signup.v2` Vault bundles;
existing v1 bundles still load. Passwords remain in the exact versioned Vault
bundle needed for provisioning and are stored only as bcrypt hashes in users.
Local enrollment, its hash and the provisioning operation commit together.
Retries preserve the existing hash; they do not reset an account password.

Local users are active with a 10-task initial allowance, but registration does
not claim that the email has been verified. Keycloak-only enrollment keeps its
unusable local password and pending-verification status. Local passwords are
limited to 72 UTF-8 bytes; profile fields are bounded to 256 bytes. The legacy
response fields are retained, with the actual provisioning status (for example
`identity_ready`, `shared` or `instance_pending`) instead of a premature
completed claim. Native signup responses also include `user_id`.

The Python registration endpoint, its exclusive user-creation helpers and
`a2a_server/provisioning_service.py` have been removed. Existing native
Keycloak-only signup tests and local-registration-to-password-login tests pass
through the same coordinator, including retained Vault bundles and retries.


## Retired Python provisioning adapters

The active Python `cloudflare_dns.py` and `k8s_provisioning.py` adapters have been
removed after their last caller was replaced. Their responsibilities now map to:

| Responsibility | Native implementation |
| --- | --- |
| Tenant CNAME and tunnel setup/removal | `cloudflare::{setup,remove}` |
| Durable DNS setup and inspection | `postgres::tenant_dns` |
| Namespace, workload, service and route provisioning | `postgres::tenant_instance_provisioning` |
| Service accounts and copied image-pull secrets | `tenant_instance::{api,secret}` and `postgres::tenant_instance_resources` |
| Scaling, suspension and resumption | `instance_scaling` and `postgres::admin_instance_control` |
| Instance status | `postgres::admin_instances` |
| UID-preconditioned namespace deletion | `postgres::admin_instance_delete` |

Automatic native signup does not shell out to Helm. The tenant chart remains an
operator-managed installation option; its README uses the native registration
API instead of the deleted Python adapter. Cloudflare removal preserves other
hosts, and namespace deletion uses the observed UID rather than deleting a
replacement resource by name.

## Native administrator role tool

Build `codetether-make-admin` with the other native binaries, then use an existing
authorized administrator token to grant the realm `admin` role:

```sh
cargo build --manifest-path rust-api/Cargo.toml --locked --offline --bin codetether-make-admin
CODETETHER_API_ADDR=127.0.0.1:8003 \
CODETETHER_ADMIN_TOKEN_FILE=/run/secrets/codetether-admin-token \
  rust-api/target/debug/codetether-make-admin person@example.test my-realm admin-grant-001
```

The realm and operation key are explicit. The token is read from a bounded file,
never from a command argument. The client connects only to a nonzero loopback
API address; use the existing local gateway boundary for remote deployments.
This is an authenticated administration tool, not an initial-admin bootstrap.

The tool searches bounded pages, requires exactly one case-insensitive exact
email match, and sends one `PUT /v1/admin/rbac/users/{id}/roles` with
`roles:["admin"]`, `add_only:true` and the supplied `Idempotency-Key`. The API
retains OPA authorization, durable operation records, role creation when needed,
and verified Keycloak readback. Add-only updates preserve other current roles
and store the full observed managed-role snapshot in PostgreSQL. Existing PUTs
without `add_only` retain replacement semantics.

No failed or uncertain write is automatically repeated. Keep the operation key
for a retry; a completed operation replays its recorded receipt, while an
unresolved operation requires reconciliation. The tool reports success only
when the receipt names the requested realm, resolved user ID and `admin` role.
The former `scripts/make_admin.py` and its unused Python tenant service are
retired in favor of this path and native signup/provisioning.

## Durable user workspace associations

The native API owns GET/POST `/v1/auth/user/{user_id}/workspaces` and DELETE
`/v1/auth/user/{user_id}/workspaces/{workspace_id}`, including the `/codebases`
aliases. Migration 137 stores associations in PostgreSQL. Every operation requires
an active authenticated user matching the path owner, the user's current tenant,
and OPA `codebases:read` permission (including API-key scope checks). Authority is
checked again before commit. A workspace must belong to that tenant and must not
be pending registration.

POST accepts `workspace_id` or legacy `codebase_id` (both must agree if supplied),
plus an optional `owner`, `collaborator`, or `viewer` role label. These labels are
association metadata; they do not grant access or replace OPA. Repeated POSTs
refresh `last_accessed` and retain the original role. Names and paths come from
the canonical workspace record; responses include both workspace and codebase
field names. Reads and writes use `Cache-Control: no-store`.

The six Python association routes are retired. Their former process-local
association state is not imported; clients can recreate associations through the
native API. Agent-session tracking and authentication sync are also native, as described below.

## User agent-session tracking

The native API stores user agent-session records in PostgreSQL (migration 138):

- GET/POST `/v1/auth/user/{user_id}/agent-sessions`
- GET/DELETE `/v1/auth/agent-sessions/{session_id}`
- GET/DELETE `/v1/auth/user/{user_id}/agent-sessions/{session_id}`

POST retains the query parameters `workspace_id` (or `codebase_id`),
`agent_type` (default `build`), and optional `device_id`. Conflicting aliases or
repeated query keys are rejected. The response includes both workspace and
codebase IDs. Each create request creates one new tracking record; clients must
not automatically retry an uncertain create response.

These records track a user's selected workspace and device. Creating one does
not start an agent or allocate a worker conversation. The original tracking API
returned `agent_session_id: null` and `message_count: 0` for newly created records;
those fields retain that meaning. Actual execution and conversation history use
the native worker/conversation APIs. Closing a tracking record does not cancel a
worker task.

Read, create and close require `sessions:read`, `sessions:write` and
`sessions:delete`, respectively, through OPA and applicable API-key scopes. All
operations enforce active user ownership and current workspace tenant ownership;
authority is rechecked before commit. Records survive server restart. The Python
tracking routes in both auth and monitor modules, and the duplicate monitor
workspace-association routes, are removed. Native authentication sync aggregates these durable records with Redis login-session metadata.

## Login-session reads and cross-device sync

GET `/v1/auth/sessions`, `/v1/auth/session?session_id=...`, and
`/v1/auth/sync?user_id=...` now run in Rust. Configure exactly one local session
Redis endpoint with `CODETETHER_SESSION_REDIS_ADDR=127.0.0.1:6379` or an absolute
`CODETETHER_SESSION_REDIS_SOCKET`. Optional `CODETETHER_SESSION_REDIS_DATABASE`
selects the database; `REDIS_USERNAME` and `REDIS_PASSWORD` supply ACL credentials.
This must be the Redis database containing the login session records.

Reads require an active database user, a current tenant, OPA `sessions:read`, and
matching API-key scope when applicable. Session metadata is filtered by both user
and tenant and excludes expired records, access tokens, and refresh tokens.
Stored roles do not authorize the caller. Missing configuration, corrupt records,
or unavailable Redis fail the request rather than reporting zero sessions.

Enumeration uses bounded Redis SCAN (10,000 visited keys, 1,000 pages, a 10-second
scan deadline checked between operations) to include existing `kc:session:*`
records without relying on an in-process cache. One in-flight Redis operation may
extend that deadline by its connection timeout. Results are deduplicated and
sorted by session ID. Records without a matching tenant are not exposed.

Sync combines login metadata, durable workspace associations (`codebases`), and
durable agent-session tracking (`agent_sessions`). It additionally requires the
workspace read permission and rechecks authority before returning. The legacy
`active_devices` field counts active login sessions. This is a combined read,
not an atomic snapshot across Redis and PostgreSQL; concurrent updates can appear
on the next sync. All responses disable caching. Native authorization-code session enrollment is available through the OIDC routes below. These reads do not register NextAuth sessions automatically. Native logout is described below.

The superseded Python workspace/agent-session dataclasses, process-local caches,
association helpers, and in-memory sync implementation have now been deleted.
Python auth status no longer reports a process-local agent-session count.

`SessionStore::delete_owned` provides the local step needed for native logout:
it checks user and tenant, rechecks authorization immediately before the write,
and conditionally deletes the exact record observed. Concurrent refresh or
replacement returns a conflict without deleting the newer record. Expired access
sessions can still be removed, with their refresh token returned privately for
provider revocation. This primitive does not itself revoke a Keycloak token;
the native HTTP logout coordinator performs and reports that provider step.

## Keycloak token revocation transport

`identity::keycloak_revocation::revoke` sends RFC 7009 form requests to
`/realms/{realm}/protocol/openid-connect/revoke`. It supports access and refresh
token hints, public client IDs, and confidential clients explicitly configured
for `client_secret_post`. Realm selection and credentials must come from trusted
configuration, not request-supplied destinations. The local `LocalClient`
gateway must pin the intended Keycloak HTTPS origin, verify its certificate,
and forward the form only to that origin. The Rust process never makes a
plaintext connection to a remote identity provider.

Input is bounded and form encoded. Authorization is checked before transmission;
requests are sent once, without redirects or automatic retries. HTTP 200 is the
only acknowledgement, including an already-invalid token as required by RFC
7009. Provider bodies are ignored and never copied into diagnostics. Other 4xx
responses report rejection; transport failures and other statuses report an
unknown outcome. This transport is tested against a local fake provider, not a
live Keycloak deployment.

The native HTTP logout coordinator uses this transport alongside local token
revocation enforcement. Ending a browser SSO session still requires the
appropriate OIDC browser logout flow. Keycloak documents its old direct
refresh-token logout request as a legacy format; new server-side token
revocation uses the supported standard instead.

Sources: [Keycloak OIDC endpoints](https://www.keycloak.org/securing-apps/oidc-layers)
and [OAuth 2.0 Token Revocation (RFC 7009)](https://www.rfc-editor.org/rfc/rfc7009.html).

## Local Keycloak access-token revocation

Migration 139 adds `keycloak_token_revocations`, containing SHA-256 token digests
and revocation timestamps, never bearer tokens. Native Keycloak authentication
checks this table before returning an identity. Every subsequent identity
verification checks it again and checks token expiry, so an already-authenticated
request cannot retain authority after a revocation is observed.

The internal `postgres::keycloak_revocations::revoke` operation requires the
caller to establish token ownership and supply a current authorization check.
It commits an idempotent denylist entry. An uncertain commit is reported as such;
the operation does not silently retry. The HTTP logout coordinator uses this operation internally; no public endpoint accepts arbitrary token digests.

A missing or unavailable denylist fails authentication closed. Entries are
retained permanently for now; expiry-aware cleanup remains future work. The
check applies to Keycloak access tokens. Local login tokens, SPIFFE credentials,
and API keys retain their separate authentication paths. Provider revocation,
refresh-token invalidation and browser SSO logout remain separate operations;
this table does not claim to complete them.


## Native login-session logout

POST `/v1/auth/logout` accepts JSON `{"session_id":"..."}`. DELETE
`/v1/auth/sessions/{session_id}` performs the same operation. Both require a
verified active user owning the session in the current tenant, plus OPA
`sessions:delete`. The self-session policy permits ordinary users to log out;
API keys still need the corresponding scope. The former unauthenticated monitor
logout query endpoint is removed. Missing or foreign sessions return 404.

Use the session Redis configuration above and set
`CODETETHER_KEYCLOAK_LOGOUT_ADDR` to the loopback TLS gateway address,
`KEYCLOAK_REALM`, and `KEYCLOAK_CLIENT_ID`. For a confidential client, set
`CODETETHER_KEYCLOAK_SECRET_FILE` to an absolute regular file containing its
secret. An optional terminal newline is removed. Public clients omit this file.
The gateway must pin and verify the configured Keycloak HTTPS origin. A stored
session realm must match the configured realm; otherwise logout returns 409.

After checking ownership and current authority, the coordinator commits local
access-token denial, revokes the saved refresh token (when present), revokes the
saved access token, and conditionally removes the exact Redis snapshot. The
original authorization covers this bounded logout operation: revoking the
caller's own access token intentionally prevents subsequent authentication.
Only confirmed provider responses and successful conditional deletion produce
200. A concurrent refresh/replacement returns 409 and keeps the new record.

Provider failures return 503 with `logout_provider_unconfirmed`; an uncertain
Redis deletion returns `logout_local_unconfirmed`. Local denial remains in
force. Provider failure keeps the record so another valid owner credential can
retry or an operator can reconcile it. There are no automatic retries. These
operations span PostgreSQL, Keycloak and Redis and are not one atomic transaction.
No browser SSO logout is implied. Native authorization-code session enrollment is described below. The Python logout routes, deletion helper and service method
have been removed after native integration tests passed.

## Native rotating refresh exchange

`identity::keycloak_refresh::exchange` implements the provider exchange needed
for the native refresh route. It submits a bounded form to the pinned
Keycloak TLS gateway's `/realms/{realm}/protocol/openid-connect/token` endpoint.
The request uses `grant_type=refresh_token`, the existing refresh token and the
configured client credentials. It requests no scope expansion, follows no
redirects, and never retries automatically.

This profile requires a different refresh token in the response for both public
and confidential clients. Configure Keycloak rotation and reuse detection;
returning the original refresh token is rejected. The response must contain
Bearer credentials and a positive integer `expires_in` no greater than one day.
The candidate lifetime starts before the network exchange, so time spent waiting
for the provider counts against validity. Candidates deliberately do not expose
an authenticated identity: the refresh coordinator must still verify the new
JWT's signature, issuer, audience, subject, tenant, and local revocation status,
then commit using the existing single-use Redis refresh ticket. The native HTTP
coordinator described below performs those checks.

Invalid responses, provider rejection and uncertain transport outcomes are
reported without provider bodies or tokens in diagnostics. Tests use a local
fake provider and cover form encoding, rotation, malformed responses, redirect
rejection and authorization before transmission. The policy follows
[OAuth Security BCP, refresh-token protection](https://www.rfc-editor.org/rfc/rfc9700.html#section-4.14)
and the [Keycloak token endpoint](https://www.keycloak.org/securing-apps/oidc-layers).


## Native session refresh

POST `/v1/auth/refresh` retains JSON `{"refresh_token":"..."}`. It finds the
unique saved session holding that secret, including when the old access token
has expired. Unknown or ambiguous secrets are rejected. The bounded Redis scan
retains the exact observed record for the later conditional write; a successful
provider response never creates a missing session.

Configure the session Redis endpoint as above, `CODETETHER_KEYCLOAK_TOKEN_ADDR`
for the loopback Keycloak TLS gateway, `KEYCLOAK_REALM`, `KEYCLOAK_CLIENT_ID`, and
optionally `CODETETHER_KEYCLOAK_SECRET_FILE`. Refresh uses the same configured
public-origin allowlist and database admission limit as signup. Missing signup
settings disable the route; cross-origin preflight is handled by that shared
admission path. OPA must allow `auth:refresh`.

The saved owner must be active in the saved tenant, and the saved realm must
match configuration. Locally revoked sessions cannot refresh. The new access
token passes the runtime's cryptographic authentication and local revocation
checks, must be a Keycloak token, and must retain the same user, tenant and
realm. Expiry is bounded by both the verified JWT expiry and the remaining
provider-reported lifetime. Device information and session identity survive;
verified profile fields and roles are refreshed.

Before returning credentials, the coordinator rechecks authority and commits the
new tokens only if the original Redis record is unchanged. Concurrent logout or
refresh returns 409 (`refresh_session_changed`) and does not recreate or replace
the session. Provider rejection returns 401; malformed requests return 422;
identity mismatch returns 403; uncertain storage/provider outcomes return 503.
No automatic retry occurs. A failed operation after provider rotation may require
sign-in again; clients must serialize refresh requests and must not blindly
replay a consumed refresh token.

Successful responses include both snake_case and camelCase token/expiry names,
plus public session metadata with legacy user/session aliases. Credentials are
returned only after storage accepts the new record, with `Cache-Control:
no-store`. The Python refresh routes, models and service implementation are
removed. Integration coverage uses signed JWT fixtures, real PostgreSQL/Redis
and a fake Keycloak token endpoint; live provider validation remains a deployment
check.

## Keycloak sign-in uses the existing OIDC flow

The Python OAuth password-grant login has been retired. The native API returns
410 (`password_grant_retired`) for `/v1/auth/login` without processing or
forwarding submitted credentials. This is an intentional API contract change:
old clients must initiate OpenID Connect authorization-code sign-in with PKCE.
The existing browser SSO action already does this with PKCE and state checks,
trusted realm selection, and constrained callback URLs. No new protocol is
needed. RFC 9700 section 2.4 prohibits the password grant.

The email/password form continues to call the native `/v1/users/login` for
local accounts. It no longer retries those credentials against Keycloak after
a local failure; Keycloak users use the existing SSO button. Browser OIDC
sessions remain managed by the web authentication layer. This change does not
create records in the native Redis session store; native clients can use the OIDC routes below to populate that store. The native
API continues verifying Keycloak access tokens directly.

The Python login routes, request/response models, password-grant implementation,
and now-unused session writer are removed. Tests cover local login, failure
without credential forwarding, SSO initiation, real Auth.js callback handling
with fake provider responses, and rejected missing PKCE/state. Live Keycloak
sign-in was not exercised in this change.

Reference: [OAuth Security BCP, password grant](https://www.rfc-editor.org/rfc/rfc9700.html#section-2.4).

## Native authorization-code exchange foundation

`identity::keycloak_code::exchange` exchanges an OIDC authorization code through
the pinned Keycloak TLS gateway. It accepts the redirect URI and S256 challenge
from a saved authorization transaction, verifies the supplied PKCE verifier,
and sends the code, verifier, client credentials, and exact saved redirect URI
as a form. This server-callback profile currently accepts HTTPS redirect URIs
only. It does not follow redirects or retry uncertain exchanges.

The verifier follows RFC 7636's 43–128-character unreserved alphabet. The S256
implementation is tested against the RFC's independent example vector. Token
responses share the bounded parser used by refresh and must also contain an
ID token. The returned object contains unverified credentials, never a trusted
identity. The caller still must atomically consume saved state, verify the ID
token signature/issuer/audience/nonce, verify access-token authority, and create
the durable session. The native OIDC routes below now compose those steps for existing accounts. Callback input must never supply the expected challenge or select
a different redirect URI or provider destination.

Tests exercise exact form encoding, invalid verifiers, challenge mismatch,
redirect restrictions, missing ID tokens, and provider errors. Existing refresh
transport tests also run against the shared parser. Reference:
[PKCE, RFC 7636](https://www.rfc-editor.org/rfc/rfc7636.html).

## Saved authorization transactions

`sessions::authorization::Store` provides Redis-backed authorization state for
the native enrollment flow. Begin generates independent 256-bit state,
browser-binding secret, nonce, and PKCE verifier using operating-system entropy.
The verifier produces the S256 challenge. Transactions retain the configured
issuer, realm, client ID and HTTPS redirect URI for ten minutes; Redis `SET NX`
prevents replacement of an existing state record.

State keys and browser bindings are stored as SHA-256 digests. The nonce and
verifier stay in the private transaction record. The HTTP initiator must place
the binding in a Secure, HttpOnly, SameSite cookie, not the authorization URL.
The browser transport below supplies these headers through native OIDC routes. Consumption
requires both state and binding and atomically deletes the record before
returning it. A wrong binding does not consume the legitimate transaction;
concurrent callbacks cannot both succeed. Expired, missing or consumed state
fails closed. An uncertain Redis response must not be retried as a new login;
start a fresh authorization flow.

The returned transaction is not an authenticated user. ID-token validation,
nonce checking, token/tenant verification and durable session enrollment are
composed by the native OIDC coordinator below. Entropy generation currently supports Unix; other
platforms return an unavailable error instead of generating weaker secrets.
Tests cover restart persistence, single use, concurrency, expiry, secret
separation and rejected configuration.

## ID-token verification for enrollment

`TrustedIssuer::verify_id` is separate from bearer access-token verification.
It verifies RS256 against the configured issuer's trusted key source, including
file-backed key refresh and expiry. The issuer must match exactly; `aud` must
include the saved client ID. Additional audiences must be in the configured
trusted audience set. This profile requires matching `azp` for multiple
audiences and validates it whenever present. Duplicate audiences are rejected.

The verifier requires the saved nonce, a nonempty subject, integer `iat` and
`exp`, an unexpired interval, and valid `nbf` when present. It accepts the
Keycloak `typ: ID` claim or no type claim and rejects bearer/refresh/confirmation
profiles. If `at_hash` is present, it must match the RS256-defined half-SHA-256
hash of the exact access token returned by the code exchange. That access token
still needs its own signature, tenant and authorization checks.

Success produces an opaque verified ID-token value with no public constructor.
It does not establish database account authority or create a session. The
native OIDC coordinator below combines it with access-token verification and enrollment. Tests use
independently signed RSA fixtures for valid and invalid issuer, audience,
nonce, time, purpose and hash claims, plus tampered signatures. No private test
signing key is retained in the repository.

Reference: [OpenID Connect Core ID-token validation](https://openid.net/specs/openid-connect-core-1_0.html#IDTokenValidation).


## Native OIDC browser transport

`sessions::authorization_browser::begin` creates a saved authorization
transaction and returns a 302 redirect to the configured Keycloak authorization
endpoint. It requests the code flow with S256 PKCE, nonce, query response mode,
and `openid profile email`. The binding is emitted only in a
`__Host-codetether-oidc` cookie with Secure, HttpOnly, SameSite=Lax, Path=/ and a
ten-minute lifetime. One flow per browser is supported; a new flow replaces the
cookie. The handler must be served over HTTPS on the configured callback origin.

`consume` checks the GET callback path, bounded query parameters, duplicate
fields, exact issuer, and a unique binding cookie before consuming saved state.
It rechecks the saved issuer, realm, client and redirect against configuration.
Provider errors consume state without releasing a code; successful callbacks
return the code and saved transaction for token exchange and verification.
`clear_cookie` supplies expiration and no-store/no-referrer headers for every
callback response, including failures. Initiation responses also suppress caching
and referrer disclosure. Issuer URLs cannot contain query components.

This profile requires an `iss` authorization response parameter, following
[RFC 9207](https://www.rfc-editor.org/rfc/rfc9207.html). Configure Keycloak to emit
it. Missing or mismatched issuers are rejected before code exchange. These
helpers are composed by the native OIDC routes below, which apply admission
quotas, exchange tokens and enroll existing accounts. Real Redis tests cover browser round trips across restart, cookie mismatch,
replay, duplicate parameters/cookies, issuer mismatch, provider errors and
configuration injection.

## Native code-login session enrollment

`postgres::auth_enrollment::enroll` joins the code-exchange credentials to a
Redis login session for an existing active account. `KeycloakAuthentication`
first verifies the ID token using the consumed transaction's client ID and
nonce, verifies the access token with its configured issuer and API audience,
and requires both tokens to identify the same subject. Tenant authority comes
from the existing database realm mapping rather than callback or token fields.

Enrollment requires OPA `auth:login` authorization and locks the matching active
user and tenant rows, including the realm mapping, through the session write.
It generates a new UUID in PostgreSQL, copies only verified user metadata,
and bounds session expiry by both the access-token expiry and the remaining
provider response lifetime. Token revocation and policy are checked again before
persistence. `SessionStore::create` atomically creates the record and access-token
index without replacing an existing session or another token owner. The returned
`Session` contains secrets; only `public_value` is appropriate for public metadata.

PostgreSQL and Redis do not share a transaction. An uncertain Redis write or
final read-transaction commit is reported as an unknown outcome, without retrying
or returning credentials. A session may exist after such an outcome. There is no
account provisioning in this method: missing, suspended, or mismatched accounts
fail closed. The native callback route below delivers the resulting credentials
as no-store JSON; dashboard integration remains unfinished.

The PostgreSQL profile integration test now also exercises enrollment with real
PostgreSQL, Redis and OPA plus a local token endpoint. Independently signed RSA
fixtures cover successful persistence across restart, subject/client/nonce/hash
mismatch, forged access tokens, duplicate token ownership, account status and
tenant mismatches, missing accounts and revoked credentials. Fixture private keys
are not retained. Redis session tests cover create-only collision behavior.


## Native OIDC HTTP routes

The executable now dispatches `GET /v1/auth/oidc/start` and
`GET /v1/auth/oidc/callback` before bearer authentication. Start redirects to the
configured Keycloak authorization endpoint. Callback consumes the browser-bound
transaction, exchanges the code once, verifies both tokens and enrolls an active
account through the steps above. Successful callbacks return no-store JSON with
`success`, public `session` metadata, `access_token` and `refresh_token`. Credentials
are never inserted into a redirect URL. The binding cookie is expired on every
callback response, including failures. No CORS access is granted by these routes;
if an Origin header is supplied, it must exactly match the callback origin.

Required configuration, in addition to the executable's existing verified
Keycloak issuer/JWKS and database/OPA settings:

- `CODETETHER_OIDC_REDIRECT_URI`: exact HTTPS URL ending in
  `/v1/auth/oidc/callback`, without query, fragment or userinfo. Register this URL
  on the Keycloak client and serve both routes on that origin.
- `CODETETHER_OIDC_REQUESTS_PER_MINUTE`: integer from 1 to 10000. Both routes
  consume the existing deployment-wide PostgreSQL admission budget, shared with
  signup; exhaustion returns 429 with `Retry-After: 60`.
- `CODETETHER_KEYCLOAK_TOKEN_ADDR`: loopback TLS gateway address for token exchange.
- `KEYCLOAK_ISSUER`, `KEYCLOAK_REALM`, `KEYCLOAK_CLIENT_ID` and, for confidential
  clients, `CODETETHER_KEYCLOAK_SECRET_FILE` as described above.
- The `CODETETHER_SESSION_REDIS_*` configuration used by native session reads.

Missing configuration returns 503. Unsupported methods return 405; state, cookie,
issuer or identity failures reject login. Workload-only authenticators cannot
perform code login: the authentication interface defaults to rejection, and the
combined executable authenticator explicitly uses the Keycloak user verifier.

This is a native API login flow, not yet an Auth.js session or a dashboard
redirect. The web UI still uses its existing SSO flow. Browser UI integration,
new-account provisioning and overall deployment cutover remain migration work.
The PostgreSQL integration suite exercises start, an actual callback/token HTTP
exchange, saved session creation, wrong origins, missing binding, wrong issuer,
replay and admission exhaustion. Its saved transaction uses a fixed test nonce
to match independently signed fixtures; random state generation is tested
separately against Redis.

## Authentication status and retired Python test shims

`GET /v1/auth/status` is now served by the Rust runtime before bearer
authentication. It returns the configured Keycloak provider's public base URL,
realm, `available`, and a message. The values come from the runtime's trusted
issuer configuration. `available` means a Keycloak verifier is configured; it
is not a live Keycloak health probe or proof that the caller is logged in.
Authenticators without a configured Keycloak provider report unavailable.
Responses disable caching. The process-local `active_sessions` count is removed;
authenticated native session reads provide owner-scoped session information.

The Python monitoring router's status endpoint, lazy authentication singleton,
and NextAuth testing shims have been removed, along with their server mounts.
The unmounted duplicate `a2a_server/auth_api.py` is also removed; it had no code,
UI or test consumers. This does not remove the web application's Auth.js routes.
Requests to the native API's former `/api/auth/csrf`, `/api/auth/signin/keycloak`,
`/api/auth/session`, or `/api/auth/callback/keycloak` receive 410 with a pointer to
`/v1/auth/oidc/start`. These shims previously fabricated CSRF/session responses or
redirected a callback without verifying a code; they are not retained as login
implementations. Use the web Auth.js endpoints or the verified native OIDC flow.

The real HTTP authentication integration test covers public provider status,
method/query rejection, retired shim responses and absence of reflected codes.
Remaining Python server and monitoring modules pass syntax validation after
removing the mounts and exports.

## MCP authorization discovery

The native runtime now serves `/.well-known/oauth-protected-resource` and
`/.well-known/oauth-protected-resource/mcp` from `mcp::authorization`. Configure
`MCP_SERVER_URL` as the exact public HTTPS origin without a trailing slash or
path, and `KEYCLOAK_ISSUER` as the trusted HTTPS authorization-server issuer.
Metadata uses these values, never request Host/forwarded headers. The root
resource is the configured origin; the path-specific resource is that origin
plus `/mcp`. Unknown resource paths return 404; queries and non-GET methods are
rejected. Missing or invalid configuration returns 503.

Documents advertise Keycloak in `authorization_servers`, header bearer tokens,
and the `mcp:read`/`mcp:write` scopes checked by the native MCP endpoint. When
configured, MCP 401 responses include a `WWW-Authenticate` challenge pointing to
the path-specific metadata document. Other response statuses are unchanged.
The two Python protected-resource metadata handlers have been removed.

This follows [RFC 9728](https://www.rfc-editor.org/rfc/rfc9728.html) and the
[MCP 2026-07-28 authorization-server discovery specification](https://github.com/modelcontextprotocol/modelcontextprotocol/blob/main/docs/specification/2026-07-28/basic/authorization/authorization-server-discovery.mdx).
This change provides discovery, not a claim of complete OAuth conformance. The
legacy Python authorization-server endpoints are retired as described below;
Keycloak resource-audience/client-registration deployment integration remains
migration work. Clients must obtain tokens accepted by the configured
native verifier; discovery itself grants no authority.

## MCP OAuth resource audience

`postgres::mcp_auth` now binds Keycloak credentials presented to `/mcp` to the
configured resource. It first runs the normal credential verifier and checks the
resulting identity, then requires the exact `KEYCLOAK_ISSUER` and an `aud` string
or string-array member equal to `MCP_SERVER_URL` plus `/mcp`. A client-ID match in
`azp`, a generic API audience, the server origin alone, another resource, or a
trailing-slash variation does not satisfy this check. No signature or expiry
validation is replaced by this additional claims check.

Both normal verifier configuration and the resource-specific audience must be
satisfied. Configure Keycloak to issue the MCP resource audience and configure
`KEYCLOAK_AUDIENCE` accordingly (or include another audience already
accepted by the normal verifier). Missing resource configuration rejects
Keycloak MCP authentication as unavailable. API keys, local first-party tokens
and SPIFFE workloads retain their own verification and OPA paths; they are not
being advertised as OAuth grants. Resource binding does not replace per-tool
permissions or tenant checks.

This implements the resource-specific access-token requirement in the
[MCP authorization security considerations](https://github.com/modelcontextprotocol/modelcontextprotocol/blob/main/docs/specification/2026-07-28/basic/authorization/security-considerations.mdx).
The PostgreSQL integration suite uses independently signed fixtures to check
valid audiences, client-only and azp-only tokens, wrong resource/origin/trailing
slash, malformed audiences, foreign issuers and tampered signatures. Private
fixture keys are not retained. Legacy Python OAuth issuance is retired below. Provider/client-registration
deployment configuration remains migration work.


## Retired application-owned OAuth issuer

`a2a_server/oauth_provider.py` and its server mount are removed. That issuer kept
clients, codes and refresh tokens in process memory and granted codes to temporary
identities without authenticating a user. CodeTether now uses Keycloak as its
OAuth authorization server and the native Rust API as its protected resource.
The remaining Python local-token decoder explicitly rejects this retired
issuer's `auth_source=oauth` tokens; native token verification already requires
its configured token profiles.

The native API returns 410 for the old `/oauth/authorize`, `/oauth/token`,
`/oauth/register`, `/oauth/revoke`, `/.well-known/oauth-authorization-server`
(including path variants), and `/.well-known/openid-configuration` routes. The
response provides `authorization_server` and `resource_metadata` from trusted
configuration. Requests are never forwarded or redirected, and credentials are
not echoed. Missing provider/resource configuration returns 503 instead.

MCP clients must discover Keycloak through native protected-resource metadata,
configure/register their client with Keycloak, and obtain a token addressed to
the MCP resource. Existing clients of the removed issuer must be reconfigured;
its in-memory registrations and grants are not migrated. Do not use the native
browser login callback as a replacement authorization server for third-party
clients. The browser callback authenticates users to CodeTether itself.

No Keycloak deployment or client-registration changes were made by this source
migration. Provider-side configuration and end-to-end external-client validation
remain required before deployment cutover. The app-owned issuer no longer claims
client-metadata or dynamic-registration support it does not implement.

Verification includes native retired-route responses, no credential redirects,
Python rejection of correctly signed legacy issuer tokens without a Keycloak
fallback, preservation of legacy local-token decoding, and middleware
challenge generation without importing the deleted issuer module.
The policy-middleware change also includes the existing workspace cleanup of a
malformed duplicated block in the committed Python module. The full middleware
suite plus legacy-issuer tests passes (123 tests), preserving route-policy
matching while removing the obsolete issuer import.

## MCP OAuth scopes in the combined OPA decision

`access.rego`, the native API's combined authorization entrypoint, now requires
an exact `mcp:read` or `mcp:write` scope for the corresponding action when the
verified authentication source is Keycloak. Roles, tenant isolation, API-key
rules and provenance checks remain necessary. Admin roles do not bypass this
OAuth scope gate. Missing, malformed, wrong-case and wildcard OAuth scopes do
not satisfy it; read scope alone cannot authorize tool calls requiring write.

The gate is evaluated by OPA before MCP dispatch invokes a tool handler. It
applies to the native combined decision, not to the remaining Python local
policy evaluator. API keys keep their existing scope rules; first-party local
and SPIFFE credentials keep their separate authorization paths. Configure
Keycloak grants with the appropriate MCP scopes in addition to the resource
audience. This change does not configure the external provider itself.

The Helm policy directory is synchronized with the canonical policy sources,
including previously stale role/self-service rules and missing policy tests.
Policy-bundle tests verify that rendered deployments contain the same rules.
Tests cover the combined decision and live OPA-backed MCP dispatch, including
non-invocation of tool handlers when scope or role authorization fails. The
synthetic transport fixture explicitly represents a first-party test credential;
signed Keycloak audience checks remain covered by their dedicated integration
fixtures.


## Removed unused Python user-auth helpers

The Python users router is now removed from `user_auth.py` and server startup;
all of its routes had already moved to native handlers. The module remains only
for credential-verification dependencies of Python endpoints that have not yet
migrated. Its unused `create_access_token`, `increment_task_usage`, and
`check_usage_limit` helpers are deleted, along with issuance-only configuration
and imports. Repository searches found no application callers of these helpers;
the sole test caller of issuance now constructs its legacy decoding fixture
independently. Native local-token issuance remains in Rust.

Removing the unused quota helpers does not introduce quota enforcement at a new
request boundary or change stored usage counters. Remaining task-accounting
requirements must be verified during the broader cutover. Existing Keycloak
normalization and legacy decoding/rejection tests still pass.

## Native email reply diagnostics

The native API now serves `GET /v1/email/inbound/parse-test?to_address=...` and
`POST /v1/email/inbound/extract-reply`. Both authenticate the caller, require
OPA `email:admin`, and recheck authorization before returning the result. They
only inspect submitted text; they do not send mail or create continuation tasks.
The matching Python handlers and their now-unused form import are removed.

Address diagnostics use the same `notifications::reply::Routing` parser as
native ingress, configured by `EMAIL_INBOUND_DOMAIN` and `EMAIL_REPLY_PREFIX`
(default `task`). The response retains `input`, `parsed` (session, task and
codebase IDs), and `expected_format`. Invalid addresses produce null parsed IDs.
Unlike the old debug parser, the native parser rejects a foreign domain and
extra routing components, so diagnostics reflect production acceptance rules.
Missing routing configuration returns 503.

Extraction accepts one `body` field in URL-encoded or text-only multipart form
data. It uses the native quote-removal parser and reports `original_length`,
`extracted_length`, and `extracted`; lengths count Unicode characters. Duplicate
or unknown form fields, invalid encodings and prohibited control characters are
rejected, with a one-MiB encoded request limit. Query parameters are not accepted
on extraction. Responses disable caching.

Live-OPA integration tests cover routing case preservation, foreign-domain
rejection, Unicode lengths, both form formats, duplicate fields, request bounds,
unauthorized callers and authorization revoked before response delivery. Other
email-debug endpoints remain in Python and still require migration.

### Native email configuration diagnostic

`POST /v1/email/test` now inspects the native delivery binding selected by
`CODETETHER_EMAIL_DELIVERY_FILE`, with the same authenticated `email:admin`
policy as the reply diagnostics. It accepts an empty body and no query string.
The Python handler and its response model are removed.

The response deliberately replaces the legacy SendGrid environment-variable
status: `delivery_binding_configured` means that the native binding parsed and
passed configuration validation; `inbound_routing_configured` means that the
native reply routing configuration is valid. `delivery_verified` is always
false: this inspection does not read credential files, contact a provider, or
send mail. `issues` distinguishes missing and invalid delivery configuration
using static codes. It discloses no credential paths, sender addresses, tenant
identifiers, or underlying configuration errors. Responses disable caching and
recheck authorization before returning. Consumers of the old `configured` and
`sendgrid_*` fields must use the new explicit fields.

### Email previews and removal of the Python simulator

The email-debug API is now entirely native; `a2a_server/email_api.py`, its router
mount, and its implementation-specific Python tests are removed.
`POST /v1/email/preview` requires authenticated `email:admin` authority and a valid
`CODETETHER_EMAIL_DELIVERY_FILE`. It renders through the production
`notifications::email::Config::build` function, without sending or storing mail.
It accepts JSON containing required `task_id` and `title`, and optional `status`
(`completed`, `failed`, `needs_input`), `result`, `error`, `duration_ms`,
`session_id`, `codebase_id`, and `to_email`. The default recipient is
`preview@example.invalid`; the sender and worker name come from the delivery
binding. Reply routing uses the configured inbound domain and prefix. Requests
are bounded to one MiB, with duplicate/unknown fields and invalid types rejected.

The response is `{ "sent": false, "envelope": ... }`, where `envelope` is the
actual SendGrid-compatible payload the native renderer would produce. This
replaces the old separate HTML/text preview template and optimistic
`would_send` flag. No delivery health claim is made. Authorization is rechecked
before returning the rendered envelope and responses disable caching.

The process-local fake mailbox (`/v1/email/test/send`, `/v1/email/test/emails`,
and its item routes) and the alternate task-creation shortcut
`/v1/email/inbound/test` are retired with authenticated 410 responses. Use
`/v1/email/preview` for inspection, the existing parse/extract diagnostics for
reply parsing, and `/v1/email/inbound` for real authenticated continuation tasks.
No simulator records are migrated: these were transient process-local fixtures.
Native tests verify preview/delivery envelope parity for all three statuses,
escaping, routing, malformed requests, and live OPA restrictions on retired routes.

### Native reply-address and subject diagnostics

`GET /v1/email/test-reply-address?session_id=...&codebase_id=...` now uses the
native reply-address builder. `codebase_id` is optional; IDs retain their case,
and invalid components or addresses exceeding mailbox limits are rejected.
The response retains `reply_to_address`, `parsed_back`, `domain`, and `prefix`.
The matching Python route and its unused address-building helper are removed.

`GET /v1/email/test-model-parsing?subject=...` now uses the same subject parser
as native inbound continuations. The response retains `original_subject`,
`cleaned_subject`, `parsed_model`, and `available_aliases`. Native HTTP ingress
currently uses no alias map, so `available_aliases` is empty: use the actual
model identifier. Model identifiers are case-sensitive, and conflicting model
tags are rejected. The old Python diagnostic's hard-coded model-release aliases
are no longer advertised by this endpoint. This does not modify provider models.

Both routes require live `email:admin` authorization before and after parsing,
reject duplicate/unknown query fields and request bodies, and disable caching.
The raw payload echo route `/v1/email/test-inbound` is retired with an authorized
410 response that points to the preview and authenticated inbound APIs; it never
returns the submitted payload. The Python inbound production handler and contact
forwarder remain pending migration/removal.

### Native contact forwarding and inbound Python removal

`a2a_server/email_inbound.py` and its Python router mount are removed. Native
`POST /v1/email/inbound` remains the normalized authenticated continuation API:
JSON or text-only multipart fields are exactly `delivery_id`, `from`, `to`,
`subject`, and `text`. It verifies the sender's identity, authorizes the target
workspace/session, and commits the continuation task and inbound audit together
with a delivery receipt. Raw SendGrid webhook payloads are not this contract;
a provider adapter must authenticate and normalize them before submission.

Contact mail now uses the separate native `POST /v1/email/contact` endpoint.
It accepts exactly four JSON strings: `from`, `to`, `subject`, and `text`, with
a one-MiB request limit. Configure `CODETETHER_EMAIL_DELIVERY_FILE` for tenant,
local mail gateway, sender and API-key file, `EMAIL_INBOUND_DOMAIN` for accepted
recipient domain, and `CONTACT_FORWARD_EMAIL` for the fixed forwarding mailbox.
There is no default personal mailbox. Accepted local parts are `info`, `support`,
`hello`, `contact`, `help`, and `sales`, optionally with plus addressing.

The caller must have a verified matching email address, belong to the configured
tenant, and pass OPA `email:write`. Authority is rechecked immediately before the
single provider request. Submitted addresses cannot select the delivery gateway
or forwarding recipient. Contact forwarding sends plain text with the verified
sender as Reply-To, never embeds submitted HTML, never follows redirects, and
never retries automatically. Provider acceptance (200/202) produces HTTP 202;
other provider responses produce 502, and transport uncertainty produces 503
`contact_delivery_outcome_unknown`. A 202 means provider acceptance, not inbox
delivery. The forwarding operation is synchronous and has no durable receipt;
clients must not automatically retry an uncertain response.

Real-OPA/local-mail-service tests cover tenant isolation, sender impersonation,
revoked authority, foreign recipient domains, fixed forwarding destinations,
plain-text output, provider rejection and unknown delivery outcomes. These tests
send no external email. Existing database-backed continuation tests cover the
separate durable reply/task flow.

The removed Python handler's two now-unused database helpers
(`db_log_inbound_email` and `db_update_inbound_email`) are also deleted. Native
reply processing retains its transactional inbound audit; existing database
records and schema are not deleted.

### Removal of unused Python protocol wrappers

The unused `a2a_server/mcp_client.py` subprocess wrapper is removed. It had no
application callers and attempted to start a Python MCP server from a hard-coded
CI checkout path. Native APIs expose MCP through `/mcp`; this deletion does not
introduce a replacement client protocol or remove the separately used voice-agent
and external MCP clients. The standalone Python demo server remains pending its
own removal; this is not a claim that every Python MCP component is migrated.

The unused `a2a_server/webhook_security.py` helper is also removed. Completion
webhook signing already lives in `http::client::LocalClient::post_signed_json`,
called by `postgres::notification_webhook`. It signs the exact outgoing body as
HMAC-SHA256 and emits the existing `X-CodeTether-Signature` and timestamp headers.
Provider-specific inbound signature verification remains in the native Forgejo
and GitHub webhook parsers. Removing an uncalled timestamp-check helper does not
establish replay protection for external recipients; they must verify the signed
body and apply their own replay policy.

### Retirement of the standalone Python MCP demo

The unreferenced `a2a_server/mcp_server.py` demo server is removed, along with
its direct `mcp` SDK requirements in `requirements.txt` and `setup.py`. It was
not the application task API: it offered calculator/text-statistics functions,
process-local key/value memory, and a weather tool that always reported missing
configuration or unimplemented integration. These demo tools are retired.
Native `/mcp` continues to advertise the real configured execution catalog;
clients should use its discovery response instead of assuming demo tool names.

The development guide now points to this native API. The separately used
voice-agent client, agent submodule, and other remaining Python application
components are not declared migrated by this change. Other Python packages may
still depend transitively on the MCP SDK until their own migration is complete.

### Legacy Python discovery cleanup

The remaining Python runner no longer prints `/mcp/v1/rpc` or `/mcp/v1/tools`,
and its enhanced agent card no longer advertises a hard-coded MCP endpoint on
port 9000. Those routes are not mounted by the Python server. The unused
`AgentCard.add_mcp_interface` helper is removed. This avoids directing clients
to retired interfaces while the rest of the Python runtime is still being
migrated; native MCP discovery and execution continue on the native `/mcp` route.

### Native objectives and key results

The native API implements the eight `/v1/okr` endpoints: collection GET/POST,
`GET /stats`, item GET/PUT/DELETE, and item `/runs` GET/POST. They use the existing
`okrs`, `okr_key_results`, and `okr_runs` tables. The response shapes retain the
objective/status/timestamp fields, nested key results, latest run ID, aggregate
counts and completion rate. Collection reads accept `status`, `limit` (1–500,
default 100), and `offset` (0–1,000,000), ordered by creation time and ID.

OPA `okr:read` permits tenant-scoped reads; `okr:write` permits creation, updates,
deletion and run creation. Admin, operator and editor roles have both; viewer
has read access. Inherited roles retain their normal inheritance. API keys must
also carry matching scopes. The Helm policy data mirrors the canonical bundle.
Every database predicate anchors the objective to the verified tenant, and child
records are read through that parent. Transactions set the RLS tenant context.
Authorization is rechecked before committing changes or returning results.

Objective text must be nonempty and at most 2,000 characters. Valid statuses are
`draft`, `approved`, `running`, `completed`, and `denied`; malformed IDs, unknown
JSON/query fields, duplicate fields and invalid types are rejected. Missing or
foreign objectives return 404, and unapproved run creation returns 409.
Creation always starts in `draft`. An update with no changed fields is a read.
Deletion cascades to the objective's key results and runs using existing FKs.

Run creation locks the objective and atomically inserts a running run record
and updates the objective to `running`. It requires an approved or already
running objective. As in the former Python implementation, this operation only
records a run; it does not dispatch a task or claim that a worker has started.
Failures roll back both writes; an unconfirmed commit returns 503 and is never
automatically retried. Responses disable caching.

The Python OKR API module and router mount are removed. The real-PostgreSQL/OPA
integration test covers creation, projection of key results, updates, filtered
listing, statistics, run records, viewer write rejection, foreign-tenant reads
and writes, malformed requests, revocation rollback, and cascading deletion.
It also injects a database failure between run insertion and objective status
update and verifies that no partial run survives.

### OKR dashboard integration

The dashboard now requests `/v1/okr?limit=100&offset=...` and exposes Previous/Next
navigation, so the native collection limit does not hide older objectives. Its
summary counts come from `/v1/okr/stats` rather than the current page. Null
completion rates are omitted. Approve, deny, run-record and delete failures are
shown to the user instead of being ignored. The run action is labeled
`Record run` and explains that it does not dispatch a worker.

The dedicated `web/jest.okr.config.cjs` suite is included in `npm run test:ui`.
Its component tests cover a 101-objective collection across two pages, global
counts, null rates and failure feedback for all four mutation actions.

### Native runtime session catalog

The six Python `/v1/agent/runtime/...` routes and their local JSON-file readers
are removed from `monitor_api.py`. The native `runtime_sessions` module serves
status, projects, paginated sessions, individual session metadata and paginated
message history from PostgreSQL. Every route requires a verified tenant and OPA
`sessions:read`; workspace and session ownership remain locked for the read
transaction, and authorization is rechecked before returning data. Foreign
sessions and sessions with a conflicting explicit tenant return 404. Legacy
null-tenant session rows are visible only through their owning workspace.

Status reports catalog availability and tenant counts, not installed binaries
or process liveness; `storage_path` is null. Projects are registered workspaces.
Session timestamps remain epoch milliseconds, and existing `sessions`, `total`,
`session`, and `messages` wrappers remain compatible with the Swift client.
Session lists accept `project_id` (a stored project ID or workspace ID), `limit`
(1–500, default 50), and `offset` (0–1,000,000). Message lists use the same paging
bounds. Message responses include stored `content` and `tool_calls`; token totals
are integers when stored in a supported numeric form, otherwise null.

The raw filesystem `/parts` route returns 410 for an authorized session and
points clients to stored message content. No arbitrary filesystem chunks are
fabricated. Unregistered files must be synchronized through the existing worker
protocol before they appear. This migration does not delete those files.

The Swift runtime fetch methods now check HTTP errors before decoding JSON.
Their change follows the client's existing error-handling method, but Swift
compilation was not run because this environment has no Swift toolchain.
The real-PostgreSQL/OPA suite passed with catalog counts, pagination, preserved
response shapes, message content, tenant isolation, conflicting tenant rows,
revocation, and the retired parts route covered. All-target Clippy passed.

### Native agent and database status

`GET /v1/agent/status` and `GET /v1/agent/database/status` now use native,
tenant-scoped PostgreSQL queries guarded by `agent:read`. They recheck authority
before responding and disable caching. Agent status retains the `available`,
`message`, `registered_workspaces`, and nested `runtime` fields. Its message is
`Agent registry available`: this is catalog availability, not a claim that a
worker process or binary is installed. `agent_binary` and `storage_path` are
null, and `auto_start` is false. No filesystem search or process launch occurs.

Database status returns `available`, `message`, and tenant-only worker,
workspace, task and session counts. It omits the old Python pool statistics.
Foreign or explicitly mismatched session tenants are excluded; unavailable
storage produces a 503 response without database-error details.

The duplicate database inspection endpoints for sessions, workspaces and
workers return authenticated 410 responses pointing to the supported APIs.
The old `/database/workspaces/deduplicate` endpoint is retired as well: it no
longer deletes records. Use the regular workspace listing, which groups
duplicates. The legacy Python startup deletion and its database helpers are
removed as well; starting the bridge no longer deletes duplicate-path rows.
The Swift agent-status request now checks HTTP status before JSON decoding;
Swift compilation is not available in this environment.

The replaced Python status/inspection routes and unused `db_health_check`
helper are removed. The real-PostgreSQL/OPA suite verifies scoped counts,
revocation, invalid methods/queries, explicit 410 responses, and that requesting
the retired deduplication endpoint leaves workspace records untouched.

### REST model discovery

`GET /v1/agent/models` and its `/v1/monitor/models` alias now use the
same PostgreSQL worker-advertisement catalog as the MCP `list_models` tool.
Both require authenticated `workers:read` access and recheck authorization before
returning the tenant-scoped result. Responses are not cached.

The response includes `models`, `total`, `providers`, `by_provider`, and `default`.
Each model includes its ID, name, provider, and advertising worker names. Duplicate
IDs are merged; the most recently seen worker supplies the model description.
The default is the first model in provider/name order, or null for an empty
catalog. There is no hardcoded preference for a particular provider. This is a
catalog of registered advertisements, not a claim that a worker is currently
connected. Pricing and other arbitrary advertisement fields are not returned.
Query parameters and request bodies are rejected. The duplicate Python model
routes have been removed; provider credential management remains separate.

### Provider configuration catalog

`GET /v1/agent/providers` now has one definition: an authenticated,
`agent:read`-authorized catalog of supported provider configuration forms for the
settings UI. Its `providers` entries retain `id`, `name`, `description`, `npm`,
`has_base_url`, `requires_base_url`, `has_models`, and `auth_type` from the existing
settings contract. The `npm` value is legacy worker configuration metadata, not a
Rust dependency. `source` is `supported_configurations`; the catalog makes no
claim that a provider credential has been saved or verified.

The two conflicting Python handlers for this URL have been removed. The global
Vault inventory response formerly shadowed the settings response and is no
longer exposed here. The catalog does not read secrets or contact providers.
User-specific credential storage/status routes are a separate migration concern;
this change does not delete their stored credentials or claim to migrate them.
Actual model discovery remains `/v1/agent/models`, backed by tenant workers.

### Native Vault diagnostics

`GET /v1/agent/vault/status` requires authenticated `api_keys:read` access.
Set `CODETETHER_PROVIDER_VAULT_FILE` to an operator-owned JSON file:

```json
{"address":"127.0.0.1:18200","token_file":"/run/secrets/provider-vault-token","mount":"secret"}
```

The address must be a loopback TLS gateway (or local Vault listener), with a
nonzero port. The token file must be absolute; configuration and token reads are
bounded. Tokens are reread per request to support rotation. No request parameter
can override the address or credential. No Python process or Vault SDK is used.

The native client reads `/v1/sys/health`, then verifies the configured service
token using `/v1/auth/token/lookup-self`. It follows no redirects and performs no
retries. The service token needs permission to look itself up. Responses expose
only health flags/status, `connected`, `authenticated`, and
`authorization_checked: false`. Token values, accessors, cluster metadata,
addresses, and upstream error text are not returned. Authorization is checked
before network access, between probes, and before returning results.

Authentication of this service token does not establish access to a user's key
path. The settings UI explicitly shows that key access has not been checked.
Missing configuration, invalid upstream responses, or transport failure return
503; revocation during probing returns 403. The previous Python status route and
helper have been removed. Other Python credential operations still await migration.

Protocol references: [Vault health API](https://developer.hashicorp.com/vault/api-docs/system/health)
and [token lookup API](https://developer.hashicorp.com/vault/api-docs/auth/token).

### Vault credential discovery primitives

The dependency-free Vault client now supports bounded, immediate-child metadata
listing and resolving a key's current version. Both recheck authorization after
the upstream response. Listings accept at most 1,024 entries, validate names,
deduplicate and sort leaf keys, and do not recursively traverse directories.
Missing paths return empty/none; permission failures remain errors.

Current-version discovery returns an immutable version reference, including when
that version is soft-deleted. Callers use this version for a pinned secret read
or a compare-and-set update; they must not replace a failed read with an older
version or retry an uncertain write as a blind update. The isolated real-Vault
test covers listing, current-version resolution, stale-write rejection, and a
new version written after soft deletion. These are storage primitives; they do
not yet replace the Python provider-credential HTTP routes.

Reference: [Vault KV v2 API](https://developer.hashicorp.com/vault/api-docs/secret/kv/kv-v2).

### Native provider-key management

The Rust API now handles `GET /v1/agent/api-keys`, `POST /v1/agent/api-keys`, and
`DELETE /v1/agent/api-keys/{provider_id}` using `CODETETHER_PROVIDER_VAULT_FILE`.
These require `api_keys:read`, `api_keys:write`, and `api_keys:delete` respectively.
A verified, nonempty tenant and user identity are mandatory. Platform API-key
credentials cannot manage provider credentials. OPA authorization and the same
owner identity are checked throughout each Vault operation.

Credentials are stored under `provider-keys/<owner-digest>/<provider_id>`, where
`owner-digest` is the SHA-256 hex digest of the UTF-8 JSON array `[tenant_id,user_id]`.
Each stored object also contains and verifies both owner identifiers. This avoids
collisions from replacing slashes in user IDs. Existing Python-era secrets under
`a2a/users/...` are left untouched; they are not automatically exposed under this
new namespace. An explicit tenant-assigned import remains required for those
secrets before production cutover.

POST accepts only `provider_id`, `api_key`, optional `provider_name`, and optional
HTTPS `base_url`. Provider IDs are bounded single path segments. A missing name
defaults to the ID; no provider-specific URL is injected. GET returns the existing
`keys` wrapper and user ID, but masks the entire key as `****`. Listings are capped
at 100 provider entries. It never returns key bytes, URL values, or secret metadata.

Updates use the observed current version as a CAS precondition. Deletes soft-delete
only the observed version; a newer concurrent version is preserved. No failed or
uncertain write is automatically retried. A lost confirmation or revoked authority
after a mutation returns 503 rather than claiming it did not happen. Clients should
refresh state before deciding how to proceed. Conflict responses are 409.

The three Python handlers have been removed. `/api-keys/test` and `/api-keys/sync`
remain separate migration work; this change does not claim to replace worker secret
delivery or import legacy stored data.

### Import an existing provider key

`codetether-import-provider-key` imports one **pinned** Python-era Vault record
into the native tenant/user namespace. Use the same `CODETETHER_PROVIDER_VAULT_FILE`
configuration as the native provider-key API. This is an operator utility using
the configured Vault service permissions; it does not authenticate an end user
or infer which tenant owns a legacy user. The operator supplies that assignment.

Preview (reads only):

```sh
cargo run --manifest-path rust-api/Cargo.toml --locked --offline \
  --bin codetether-import-provider-key -- \
  --source '/v1/secret/data/a2a/users/USER/api-keys/openai?version=1' \
  --tenant TENANT --user USER --provider openai
```

Add `--apply` to copy and read back the destination. If the old installation used
a different `VAULT_API_KEYS_PATH`, supply it as `--legacy-prefix PREFIX`.
The source path must match that prefix, the legacy sanitized user component,
and the provider. The stored `user_id` and `provider_id` must also match exactly;
the sanitized path alone is never accepted as proof of ownership.

Import validates the key, display name, URL, and timestamp using native rules.
It copies those fields, adds explicit tenant/user ownership and the pinned source
reference, and does not copy arbitrary legacy metadata. No key bytes are printed
or passed as command-line arguments. Output includes only the outcome and the
destination's version reference.

The destination is created with CAS zero and is never overwritten. An identical
prior import is reported as already present, making an uncertain run safe to
inspect/repeat. A changed, independently created, or soft-deleted destination
causes a conflict. The source is never modified or deleted. Keep legacy records
until worker credential delivery and the full application cutover are verified.

### Testing an entered provider key

`POST /v1/agent/api-keys/test` now uses Rust and requires `api_keys:write` with a
verified tenant/user identity. It accepts the same input fields as saving a key,
but does not read or write Vault. It performs one GET against an explicitly
configured, authenticated model-list endpoint; it does not generate text or
choose a hardcoded model. Successful listing does not prove inference access.

Set `CODETETHER_PROVIDER_PROBES_FILE` to an operator-owned JSON array:

```json
[
  {
    "provider_id": "openai",
    "base_url": "https://api.openai.com/v1",
    "default": true,
    "address": "127.0.0.1:18443",
    "path": "/v1/models",
    "auth": "bearer",
    "response_field": "data"
  }
]
```

`address` is a loopback TLS gateway that forwards to the stated provider URL and
verifies upstream TLS. `path` is the upstream model-list request target. Supported
credential headers are `bearer`, `x-api-key`, `api-key`, and `x-goog-api-key`.
An optional `version` supplies `Anthropic-Version` for an API version that requires
it. `response_field` is `data` or `models`; success requires HTTP 200 and a JSON
array at that field. Configure an authenticated endpoint, not a public catalog.
The file is limited to 64 bindings; duplicate provider/URL pairs and multiple
defaults for a provider are rejected.

An entered `base_url` must match the configured URL exactly. When omitted, the
provider's explicit default binding is used. An unconfigured combination returns
`success:false,tested:false`; it never silently falls back to another provider URL.
Missing/invalid configuration returns 503. Calls use a ten-second timeout, no
redirects and no retries. Authorization is rechecked before and after the request.
Only a fixed outcome message and `success`/`tested` flags are returned; provider
response bodies and entered credentials are never echoed. Transport failure is
reported as an incomplete test, not proof that a key is invalid.

The Python test endpoint, request model, and provider test function have been
removed. Current protocol references: [OpenAI model listing](https://developers.openai.com/api/reference/resources/models/methods/list)
and [Claude API overview](https://platform.claude.com/docs/en/api/overview).

### Worker access uses the existing Vault protocol

The agent already reads provider records from Vault KV v2. Its
`codetether-secrets` configuration accepts `VAULT_MOUNT` and
`VAULT_SECRETS_PATH`, including with its SPIFFE authentication path. Native
provider records retain the `api_key` and optional `base_url` fields consumed by
that client. There is no need for a separate HTTP API that returns all keys for
a caller-supplied user ID.

Generate the exact scope for an explicitly assigned tenant/user:

```sh
cargo run --manifest-path rust-api/Cargo.toml --locked --offline \
  --bin codetether-provider-scope -- TENANT USER secret
```

This prints JSON containing the two worker settings and a Vault policy granting
only `list` on that namespace's metadata directory and `read` on its data records.
It does not install a policy, grant a role, or issue credentials. Attach this policy
only to a workload authorized for that owner, through the existing Vault workload
login configuration. Keep it separate from the API's write-capable service token.
Vault policies are additive: other attached policies must not grant broader access.
Workers serving different owners need separately scoped credentials/execution
contexts; setting a path alone is not an authorization boundary.

`/v1/agent/api-keys/sync` now returns 410 to authorized callers and no credential
material. The Python route, bulk serialization functions, and unused legacy
provider registry have been removed. The native scope policy is tested against
real Vault for allowed reads and denied cross-namespace reads/writes/deletes.
Agent deployment/profile assignment is still an operational cutover step; no
production Vault policies or running worker credentials were changed by this work.

### Native object-storage signing

`object_storage::Signer` implements S3 Signature Version 4 presigned GET, PUT,
and HEAD URLs using the crate's existing SHA-256/HMAC code and the standard
library. It supports bucket-in-host and path-style endpoints, temporary-session
tokens, explicit UTC signing time, and expirations from 1 through 604800 seconds.
Credential lifetime may shorten the effective validity of a signed URL.

Origins must be HTTPS and contain only the authority. Bucket/object inputs are
encoded before canonicalization; literal percent signs, spaces, UTF-8, and query
characters cannot become unsigned URL parameters. Dot path segments and control
characters are rejected. Signed URLs are bearer capabilities and, like the
credential-bearing signer, deliberately do not implement Debug.

The AWS-published presigning fixture is an exact-signature test. Workspace
upload, download, and sync handlers use this signer as described below. No
object-store requests or data migrations are performed by the signer itself.

Reference: [AWS S3 query authentication](https://docs.aws.amazon.com/AmazonS3/latest/developerguide/sigv4-query-string-auth.html).

### Native workspace downloads

`GET /v1/agent/workspaces/{workspace_id}/download` now runs in Rust. It requires
`codebases:read`, selects the workspace under the authenticated tenant, holds a
shared row lock, and rechecks the caller before returning a signed download URL.
Pending registrations and foreign workspaces are not downloadable.

Set `CODETETHER_OBJECT_STORAGE_FILE` to an operator-owned JSON file:

```json
{
  "origin": "https://storage.example.test",
  "region": "us-east-1",
  "bucket": "a2a-monitor",
  "expires_seconds": 300,
  "access_key_file": "/run/secrets/object-access-key",
  "secret_key_file": "/run/secrets/object-secret-key"
}
```

An optional `session_token_file` supports temporary credentials. Secret file paths
must be absolute. Files are read with limits, and URL lifetimes must be 1–3600
seconds. The origin must be a browser-reachable HTTPS S3/MinIO endpoint supporting
path-style URLs. A URL already issued remains a storage capability until its
expiry or underlying credential revocation.

The response retains `url`, `expires_in`, and `minio_path`, and adds
`object_existence_verified:false`. URL generation does not contact storage; the
actual GET reports missing objects. This route currently accepts only the legacy
`workspaces/{workspace_id}.tar.gz` convention, including when `minio_path` is absent.
A different stored path returns 409 and requires an explicit migration rather
than signing arbitrary objects with the service credential.

No query or `stream=false` returns a URL. `stream=true` returns 410: download the
returned URL directly instead of routing tarball bytes through the API. Other
queries and request bodies are rejected. Responses are not cached. The Python
download handler has been removed; direct uploads and verified sync are
described below.

### Object metadata verification transport

`http::client::object_head::Gateway` sends a signed HEAD request through an
explicit authenticated loopback HTTPS forward proxy. It accepts only the exact
configured storage origin, sends the gateway token in `Proxy-Authorization`,
and neither follows redirects nor retries. The gateway must enforce that origin
and verify upstream TLS.

The response parser returns status, content length, ETag, version ID, and SHA-256
checksum metadata when supplied. It reads no response content: a HEAD length may
be much larger than the API's ordinary body limit without allocating that amount.
Duplicate/invalid lengths and duplicate metadata fields are rejected, and a 200
response must include a valid length. Callers must still validate status and
expected size/checksum/version before accepting an upload; metadata alone is not
an upload-completion policy.

This transport verifies workspace sync acknowledgment as described below.
Protocol basis:
[HTTP HEAD semantics, RFC 9110](https://www.rfc-editor.org/rfc/rfc9110.html#name-head).

### Workspace sync acknowledgment

`POST /v1/agent/workspaces/{id}/sync` now requires a verified tenant identity
and OPA `codebases:write`. Send `application/json` with `size_bytes` (1 through
524288000), `etag` (the quoted strong ETag from the object upload), and optional
nonnegative `files_changed`. Arbitrary `worker_id` claims are rejected; heartbeat
updates belong to the authenticated worker heartbeat endpoint.

Alongside `CODETETHER_OBJECT_STORAGE_FILE`, configure
`CODETETHER_OBJECT_GATEWAY_FILE` to reference a JSON file such as:

```json
{"address":"127.0.0.1:9084","origin":"https://storage.example.test","token_file":"/run/secrets/object-gateway-token"}
```

The gateway must accept absolute-form HTTPS HEAD requests, authenticate
`Proxy-Authorization`, restrict forwarding to the configured storage origin,
and verify upstream TLS. It must preserve S3 response headers. The API signs a
30-second HEAD request for `workspaces/{id}.tar.gz`; the gateway never receives
the storage signing secret. Missing configuration fails closed.

While holding the tenant workspace row lock, the API compares the observed
object size and ETag, rechecks authorization, and commits the object path and
sync timestamp. Mismatched or missing objects return 409 without updating the
workspace. Foreign workspaces return 404. A 503 means the outcome is unavailable;
check workspace state before retrying. `files_changed` is caller metadata, not
an inspected archive count. Acknowledgment records an observation of the mutable
object at HEAD time; it does not pin a version or guarantee future content, and
an ETag is not asserted to be a cryptographic content checksum.

The unauthenticated Python sync handler has been removed. This endpoint
acknowledges an object already uploaded to storage and does not itself transfer
archive bytes; direct upload authorization is described below.

### Direct workspace uploads

`POST /v1/agent/workspaces/{id}/upload` now accepts `application/json`:

```json
{"size_bytes":123}
```

A verified tenant identity with OPA `codebases:write` receives a short-lived PUT
URL, required headers, object path, and `completed:false`. The size must be
between 1 byte and 500 MiB. The signed URL binds the exact `Content-Length` and
`Content-Type: application/gzip`, using the same storage configuration and expiry
as downloads. No workspace metadata changes when a URL is issued.

Upload the raw archive bytes to that URL using HTTP PUT and the returned headers;
do not send a multipart form or the API bearer token to storage. Then POST the
size and quoted ETag returned by storage to the workspace `/sync` endpoint.
Only successful verification there updates `last_sync_at`. The storage bucket
must already exist. For browser clients, configure bucket CORS for the UI origin,
PUT, and Content-Type, and expose ETag. Browsers supply Content-Length for a known
size Blob; callers must not use an unknown-length streaming body.

This replaces the Python multipart upload handler and its workspace-specific
MinIO client. Existing multipart callers must move to the JSON → PUT → sync
sequence. The URL is a bearer capability valid until expiry or storage credential
revocation; logging out does not revoke an issued URL. The destination remains
the mutable workspace object, so overlapping uploads can replace one another.
This flow does not claim archive inspection, immutable versioning, or atomicity
between object storage and PostgreSQL.

Signing follows [S3 Signature Version 4 query authentication](https://docs.aws.amazon.com/AmazonS3/latest/developerguide/sigv4-query-string-auth.html).

### Real object-storage contract test

`tests/object_storage.rs` can run an isolated MinIO process on loopback with an
OpenSSL-generated one-day certificate, temporary data, and synthetic credentials.
It requires `openssl`, `curl` with `--aws-sigv4`, and an explicitly supplied MinIO
binary; it does not download or install dependencies automatically.

```sh
CODETETHER_TEST_MINIO_BINARY=/absolute/path/to/minio \
  cargo test --manifest-path rust-api/Cargo.toml --locked --offline \
  --test object_storage -- --include-ignored
```

Verified with the official Linux amd64 release asset
`minio.linux-amd64.RELEASE.2025-09-07T16-13-09Z`, SHA-256
`7c5bd8512c6e966455b1d198209358b2d191c77a83ab377c4073281065fb855f`.
This is a test fixture version, not a production deployment recommendation.
The [upstream release](https://github.com/minio/minio/releases/tag/RELEASE.2025-09-07T16-13-09Z)
provides the binary and published digest.

The test creates a bucket, uploads through the native signed PUT URL, requires
403 for a changed body length, media type, or object path, and confirms the stored
bytes through a native signed GET URL. It then exercises the Rust HEAD client
through a test-only authenticated loopback forwarder that uses curl with verified
upstream TLS. It checks the real storage size and ETag and removes its process
and temporary data on completion. No production storage or credentials are used.

This verifies the presigner and HEAD transport against MinIO. PostgreSQL route
integration is tested separately in `postgres_wire`; an installed production TLS
gateway, browser CORS, and AWS S3 deployment are not covered by this test.

### Retired Python profile and agent-definition routes

Worker profile list/detail/create/update/delete, worker profile assignment, and
agent-definition list/detail/create/update/delete are served by the Rust
`profile_http`, `profile_mutation`, `profile_assignment`,
`agent_definition_http`, and `agent_definition_mutation` modules. The duplicate
Python routes, request models, and ten unused database helpers have been removed.
Worker registration still has Python database helpers until its remaining
callers are migrated.

Ownership comes from the authenticated tenant. Profile reads include explicitly
shared builtin profiles; builtin profiles and native agent definitions cannot
be modified through custom-definition routes. Caller-supplied tenant ownership
is rejected. Catalogs use bounded pagination, and writes return transaction
failures instead of reporting a successful in-memory change.

The `native_conversation_reads_and_writes_recheck_tenant_ownership` integration
test exercises these HTTP routes against PostgreSQL, including tenant isolation,
CRUD, profile assignment, protected builtins, invalid fields, response limits,
and rollback when database commits fail.

### Retired Python worker lifecycle routes

Worker registration, unregistration, listing, detail, and heartbeat now use the
native Rust handlers. `/v1/monitor/workers` is an alias of the same authenticated,
tenant-scoped listing as `/v1/agent/workers`. It preserves listing filters and
cannot expose the former Python in-memory/Redis fallback catalog.

`GET /v1/worker/connected` requires `workers:read` and returns a `workers`
array for the verified tenant. Each entry contains `worker_id`, `agent_name`,
and a UTC `last_heartbeat`. Only active SSE subscriptions on the responding
API process appear here. The dashboard joins this list to the durable catalog
by worker ID.

The duplicate Python routes, registration model, worker capability helper, and
unused agent-definition persistence helpers have been deleted. Capability tests
now exercise Rust registration, including harvester workspace roles and unchanged
capabilities for ordinary workers. Python registry helpers still referenced by
remaining task and workspace code will be removed with those callers.

The native conversation integration suite covers registration identity mismatch,
anonymous access, agent-definition tenant ownership, worker listing isolation,
heartbeat transaction failures, and unregistration. It also compares both listing
URLs and requires authentication for the monitoring alias.

### Retired Python task reads and cancellation

The Python `/v1/agent/tasks` listing, task detail handler, both duplicate pending
cancellation handlers, and their unused response/polling helpers have been
removed. Rust `execution_rest` and `execution_listing` serve user-authorized
reads and cancellation from the durable execution store. Canceling a running or
terminal task returns 409; a failed or uncertain commit does not return success.

User listing supports `status`, `workspace_id` (alias of `codebase_id`),
`worker_id`, `limit` (1–200, default 100), and `offset` (0–4096). This is a task
catalog, not a claimable-work queue. Workers use `/v1/worker/tasks/pending` with
verified workload identity. The legacy `status=pending&agent_name=...` request is
accepted only when the name matches the authenticated worker. It returns the
native `{tasks, has_more}` page and does not accept arbitrary worker/tenant
selectors. Client-supplied identities no longer authorize polling.

The removed Python polling tests exercised the old replica-local registry.
Existing Rust integration coverage exercises workload-authenticated polling,
identity mismatch, tenant isolation, durable claims, task reads, cancellation,
and rollback on commit failure. Output/status Python routes remain until their remaining integrations are
migrated. Workspace task reads and creation are described below.

### Workspace task listing

`GET /v1/agent/workspaces/{workspace_id}/tasks` uses the native execution store.
The workspace must belong to the authenticated tenant and not be pending
registration. Missing or foreign workspaces return 404. Tasks must also pass
`tasks:read` authorization and match the workspace in the path.

The response is the same task array as the global listing, with optional
`status`, `worker_id`, `limit` (1–200, default 100), and `offset` (0–4096).
`workspace_id` and `codebase_id` query parameters are rejected on this route,
including encoded aliases; they cannot override the path. An empty authorized
workspace returns `[]`. Listing request bodies are rejected. The existing
execution repository's 4096-row catalog bound still applies before filtering.

The Python workspace task-read handler has been removed. Workspace task creation
is a separate operation and is not introduced by this GET route.

### Workspace task submission

`POST /v1/agent/workspaces/{workspace_id}/tasks` now uses the same native
submission pipeline as `POST /v1/agent/tasks`. It accepts the typed title, prompt,
agent, model/routing, priority, deadline, and notification fields supported by
that endpoint. The path supplies the workspace; a body `workspace_id` may be
omitted, null, or equal to the path, but cannot select another workspace.
Submission query parameters are rejected.

Success is HTTP 201 with `{success:true, task:{...}}`, preserving the workspace
endpoint's response wrapper. Authorization, transactional creation, stable task
IDs for uncertain outcomes, and post-commit worker notifications use the existing
Rust implementation. Untrusted automation metadata is rejected.

Typed clone admission is described below. Other producer-specific orchestration
continues to migrate separately.

### Typed clone task submission

Both native task-submission URLs accept `agent_type:"clone_repo"` with required
`git_url` and optional `git_branch`. `git_url` must be an HTTPS repository URL
without user credentials, query strings, fragments, escaped path bytes, or dot
path segments. Branch names are validated as Git refs. Git fields are rejected
for other agent types. Credentials continue through the worker's workspace
credential mechanism; tokens must not be embedded in the URL.

The server supplies the authorized `workspace_id` in clone metadata and requires
worker capabilities `persistent` and `git-clone`. Unless an explicit bounded
`deadline_seconds` is supplied, clone admission uses seven days. Task creation,
queued run reservation, `fire_and_forget` dispatch mode, execution timeout, and
deadline are committed together. A failed run insertion rolls back the task.
Notification happens only after commit. This does not imply a worker is online
or that cloning has completed.

The Python global/workspace task-creation handlers and their unused routing
helpers are removed. Clients must send typed top-level Git fields, not arbitrary
metadata. They must select an authorized workspace; there is no implicit global
home-directory task. Trusted GitHub/Forgejo post-clone continuation remains owned
by native completion/admission, with provenance checks and duplicate prevention.
A user-created clone cannot inject `post_clone_task` or claim trusted provenance.
The legacy worker follow-up suppression route is replaced by rejecting those
untrusted metadata claims.

Tests verify metadata against the existing worker clone contract, queued run
persistence and timeout, invalid inputs, and rollback. These admission tests do
not execute Git or prove access to a private repository. Python
`persistent_worker_pool` still serves other producers until they are migrated.

### Native task output ownership

Task output ingestion, cursor replay, and SSE now belong to Rust. The duplicate
Python routes, `task_output.py`, and their retired Python tests have been removed.
Workers submit output with the current `run_id`; admission checks the active
lease before committing output. Clients replay committed chunks with an exclusive
cursor, and streams recheck authorization as they follow new output.

Trusted Forgejo output also records its typed session transcript in the output
transaction. The native publisher consumes that durable transcript. A failed
transaction cannot acknowledge output or leave a partial transcript. The native
PostgreSQL integration suite covers lease rejection, tenant isolation, cursor
replay, streaming authorization changes, and transaction rollback.

The remaining Python session routes and status setter still need migration;
they are not a fallback for the removed output endpoints.

### Retired task status setter

`PUT /v1/agent/tasks/{id}/status` now returns HTTP 410 after user authentication
and `tasks:write` authorization, matching the retired MCP REST setter. It does
not inspect or mutate the named task. Other methods return 405. The response
lists claim, complete, cancel, and requeue endpoints. Workers use the native
claim/heartbeat/release lifecycle with workload identity and the current run
lease; assigning an arbitrary status is no longer supported.

The Python status route and its unused Redis worker-mirror writer are removed.
Native completion owns post-clone admission, PRD completion, durable notification
records, and loop feedback. Python bridge updates used by remaining internal
producers are still present until those producers finish migrating.

### Active workspace message history

`GET /v1/agent/workspaces/{id}/messages` resolves the workspace's active session
from PostgreSQL and returns the same normalized message shape as explicit session
history. User authentication, history permission, workspace ownership, and session
ownership are required. No active session returns `{messages:[],session_id:null}`;
an invalid or foreign session binding fails instead of returning another
workspace's messages. Storage failures are errors, not empty successful results.

The optional `limit` defaults to 50 and accepts integers 1–4096. Unknown or duplicate
query parameters and request bodies are rejected. The Python agent-process proxy
is removed. Workers must persist/sync messages for them to appear in this history;
the remaining legacy workspace event stream is a separate migration.

### Forgejo progress verification

The unused Python progress publisher and its live-database verification scripts
are removed. Rust's output transaction writes the typed transcript, and the
native Forgejo worker publishes it with durable event IDs. The remaining Python
terminal hook no longer references the retired in-memory throttle.

Run the native transcript checks with Docker and the local `postgres:16-alpine`
image available:

```sh
cargo test --manifest-path rust-api/Cargo.toml --locked --offline --test postgres_wire output_transcripts_are_atomic_and_tenant_bound -- --ignored --exact
cargo test --manifest-path rust-api/Cargo.toml --locked --offline --test postgres_wire forgejo_publication_pages_and_rechecks_authority -- --ignored --exact
```

These checks use isolated test databases. They cover foreign-key-backed session
creation, transaction rollback, tenant binding, typed tool result persistence and
normalization, secret-field redaction, publication pagination, duplicate event
prevention, and authorization changes. They do not publish to a live Forgejo
installation. The Python terminal orchestration still awaits removal as its
remaining internal callers migrate.

### Workspace listing ownership

`GET /v1/agent/workspaces` and `/v1/agent/workspaces/list` are served by the
native PostgreSQL catalog. The duplicate Python listing handlers, Redis catalog
reader, and listing-only merge/deduplication helpers are removed. Listing filters
by the verified tenant before grouping equal stored paths. It prefers active
workers seen within 300 seconds, then worker-owned entries, then the most recent
workspace. `include_duplicates=true` returns the ungrouped tenant catalog.

The list route no longer expands a caller-supplied filesystem path against the
API host's home directory. Native registration likewise treats paths as
worker-side paths. The native catalog returns a storage error above its 4096-row bound;
it does not silently substitute a stale in-memory catalog.

Workspace detail reads also use Rust's tenant-scoped persisted catalog. The
Python detail reader and its runtime-metadata helper have been removed. The
optional Python VM provisioner is absent from this repository; its fallback only
returned `unavailable`. Native `include_runtime_status=true` returns 503 for VM
workspaces requiring a live lookup. Persisted details remain available without
that option. No live VM-status support is claimed.

The unreachable Python VM-provisioning branch, fallback provisioner, and VM-spec
builder have also been removed. Native registration accepts only
`runtime:"container"`; requesting VM provisioning is rejected during validation.
This does not remove a working provisioner: no `vm_workspace_provisioner` module
exists in this repository. Workspace registration and Git credential HTTP delivery now run exclusively
in Rust.

### Git workspace admission

The user-authenticated `POST /v1/agent/workspaces` accepts `git_url` and optional
`git_branch` (default `main`) to reserve a repository workspace and queue its
clone task. URLs and branches use the same strict validation as typed clone
task submission. `git_token` and `git_auth` are not accepted by this endpoint;
provision credentials through the native credential-management endpoint or
configure a tenant/workspace-bound GitHub App signer.

A supplied `path` is a worker-side destination. When omitted or empty for a Git
registration, it defaults to `/repos/<SHA-256 of workspace ID>`. The API never
opens or validates that path on its own host. A generated workspace ID is a UUID;
a caller-supplied ID must be unused. Repeated IDs return 409 and never overwrite
an existing workspace.

Admission selects a recently active worker in the caller's tenant with both
`persistent` and `git-clone` capabilities. An optional `target_worker_id` must meet those same
checks. `worker_id` is reserved for the worker-confirmation HTTP endpoint. The workspace's Git fields and `cloning` status, clone task, queued run,
seven-day deadline, and execution timeout commit atomically. Success returns 202
with `workspace_id`, `task_id`, and `pending:true`; it does not claim Git ran or
succeeded. Post-commit notification failures are reported in response headers.
An uncertain commit returns the allocated IDs for reconciliation.

Integration tests verify admission, capability filtering, duplicate IDs, invalid
inputs, and rollback after deferred commit failure. They do not exercise a real
Git server or private-repository credentials. The Python registration route has been removed.

### Git credential request scope

`git_remote::Remote` is the shared strict HTTPS parser used by clone admission.
Its credential-request validator follows the existing worker JSON contract:
`operation`, `protocol`, `host`, and `path` must all be present as strings.
Only `operation:"get"` and `protocol:"https"` are accepted. The host must match
case-insensitively, including the explicit port, and the repository path must
match exactly. Missing scope, extra fields, alternate repositories, and URL
credentials/query strings/fragments are rejected. Repository paths remain case
sensitive; `.git` and escaped-path aliases are not silently treated as equivalent.

This validator establishes request scope only. Native credential delivery still
needs its workload/workspace authorization and Vault integration; this module
does not expose or retrieve a secret. The existing Python credential endpoint
has not yet been removed or replaced.

### Versioned Git token storage

`git_credentials::Binding` binds a Vault record to a tenant, workspace, and exact
validated remote. Its key is `git-credentials/<SHA-256 of the JSON tenant/workspace
pair>`; raw identifiers cannot alter the Vault path. Records also carry tenant,
workspace, and remote fields, all checked before token delivery.

Writes support PAT and OAuth tokens, optional expiration, and an explicit expected
Vault version (zero means create-only). Reads resolve current metadata once, then
read that exact immutable version. Deleted versions never fall back to older
credentials. Expired tokens and control characters in token material are rejected.
The existing worker credential-request scope validator runs before secret reads.
Authorization is checked through Vault operations and again before returning
material. Callers must revalidate workload identity, current workspace assignment,
and the bound remote in that callback.

The HTTP worker delivery and user-management endpoints described below use this
storage layer. GitHub App credentials use the separately configured minting path.
The Python credential path remains until legacy import and client cutover finish.
Real Vault tests cover tenant separation, record ownership, repository mismatch, CAS conflicts,
revocation, expiry, and deleted-latest-version behavior.

### Worker Git credential delivery

`POST /v1/agent/workspaces/{id}/git/credentials` now has a native PAT/OAuth
implementation. It requires verified workload identity, `codebases:write`
permission, and an active worker currently assigned to that tenant's workspace.
The optional `X-Worker-ID` must match the verified identity. Request fields follow
the strict Git credential scope described above. Responses carrying credentials
use `Cache-Control: no-store`.

Configure `CODETETHER_GIT_VAULT_FILE` with the same JSON structure as the provider
Vault file (`address`, `token_file`, `mount`), pointing to the operator-controlled
loopback Vault gateway. Use Vault policy limited to the intended
`git-credentials/` paths. The endpoint reads only the new scoped records; it does
not fall back to legacy unscoped `codetether/git/` keys.

Authentication, OPA permission, worker activity, workspace assignment, tenant,
and exact stored remote are rechecked around Vault operations. A remote changed
while Vault is being read prevents delivery. Missing configuration returns 503;
missing credentials return 404; expired credentials return 409. GitHub App
minting and credential management are described below. Legacy credential import
and client cutover remain, so the Python credential implementation is retained.

### Managing workspace Git tokens

The same `/v1/agent/workspaces/{id}/git/credentials` resource provides management
operations for authenticated Keycloak/self-service users with `codebases:write`.
Workload and API-key identities cannot manage tokens through these operations.
The workspace must belong to the user's current tenant and have a valid Git
remote. Each operation rechecks the user, policy, workspace, and remote.

- `GET` returns only `current_version` (zero if no Vault key exists). A version
  number does not mean its token is live; deleted versions still have metadata.
- `PUT` accepts `token`, optional `token_type` (`pat` or `oauth`, default `pat`),
  optional `expires_at`, and required integer `expected_version`. Use zero to
  create, or the observed current version to rotate. Success returns `version`;
  stale-version conflicts return 409. The server binds the token to the current
  workspace remote; clients cannot supply a different URL or Vault path.
- `DELETE` accepts exactly `{"version":N}` for a positive version number and
  soft-deletes only that version. It does not delete newer concurrent rotations.

POST remains the worker-only credential delivery operation. All responses use
`Cache-Control: no-store`; management responses never include a stored token.
Uncertain writes or authority changes after mutation return 503 and require
reconciliation through version metadata. No automatic write retry is performed.
Use `CODETETHER_GIT_VAULT_FILE` for the dedicated Vault connection. GitHub App
minting uses the separate configuration below; legacy unscoped import remains
outstanding.

### GitHub App signing backend

`vault_transit::Signer` implements the
[Vault Transit signing API](https://developer.hashicorp.com/vault/api-docs/secret/transit#sign-data)
for RS256: SHA-256, RSA PKCS#1 v1.5, non-prehashed input, and an explicitly pinned
positive key version. It uses the configured loopback Vault transport and checks
authorization before and after the signing request. No private key enters Rust.
Responses must carry the same version and a canonical Base64 RSA signature.

Compose this adapter with `github::session::Session`, which verifies returned
signatures against the configured RSA public key before sending an App JWT to
GitHub. The transport alone does not establish signature validity or authorize
an installation/repository. Workspace GitHub App credential delivery below
composes this signer with the verified session and explicit repository bindings.

Tests verify the request/response contract, reject a mismatched version or revoked
request, and use an isolated real Vault Transit key to sign and verify before and
after rotation. Test setup uses the Vault/base64 command-line tools; the Rust
signing adapter invokes no subprocess and has no third-party crate dependency.

### GitHub App workspace credentials

Set `CODETETHER_GITHUB_CREDENTIAL_FILE` to an operator-managed JSON file to enable
GitHub App delivery on the worker credential endpoint. Required fields are:

```json
{
  "github_address": "127.0.0.1:9101",
  "client_id": "Iv1.example",
  "public_jwk": {"kty":"RSA","alg":"RS256","use":"sig","n":"PUBLIC_MODULUS","e":"AQAB"},
  "transit_address": "127.0.0.1:9102",
  "transit_token_file": "/run/secrets/github-transit-token",
  "transit_mount": "transit",
  "transit_key": "github-app",
  "transit_version": 1,
  "repositories": [
    {"tenant_id":"TENANT","workspace_id":"WORKSPACE","repository":"owner/repo","installation_id":7}
  ]
}
```

The addresses must be loopback gateways; the GitHub gateway must verify TLS and
pin its upstream to GitHub. The transit token needs signing permission for the
configured key. `public_jwk` is the public key for that pinned Transit version;
private JWK fields are rejected. Duplicate tenant/workspace bindings are rejected.

For an explicitly bound workspace, its current Git URL must be exactly
`https://github.com/owner/repo` or the `.git` form, and the helper request must match
that remote. The API signs through Vault, verifies the App JWT signature locally,
and requests an installation token restricted to the configured repository.
Live worker/workspace authorization is repeated across those steps. No App token
is persisted in task metadata or the PAT store, and each request uses a fresh
session. Configured App delivery failures do not fall back to a PAT. Unbound
workspaces continue using the scoped PAT/OAuth store.

Configuration is loaded per request. Credential delivery is native; the remaining
Python webhook helpers only write legacy records for explicit import as described
below. The unused Python `GitAuthConfig` and `GitHubAppAuth` models have been
removed. PAT/OAuth material belongs in the scoped Vault store; App installation
bindings belong in this operator configuration. Tests use a known RSA
fixture and local fake gateways to cover the combined signing/exchange path,
invalid signatures, revoked authorization, and wrong repository/tenant bindings;
they do not call a production GitHub installation.

### Importing a legacy Git token

`codetether-import-git-token` copies one pinned Python-era Vault PAT/OAuth
record into the tenant/workspace-scoped store. It previews by default and
requires an explicit operator mapping because legacy records often contain
only `token` and `token_type`. The Python Forgejo webhook label `forgejo_pat`
is normalized to the canonical `pat` type during import; source records remain
unchanged, and any stored `git_url` must match the requested remote exactly:

```sh
cargo run --manifest-path rust-api/Cargo.toml --locked --offline \
  --bin codetether-import-git-token -- \
  --source '/v1/secret/data/codetether/git/WORKSPACE?version=1' \
  --tenant TENANT --workspace WORKSPACE \
  --git-url https://forgejo.example/owner/repository.git
```

Configure `CODETETHER_GIT_VAULT_FILE` as for native credential delivery. This
operator utility uses that service's Vault permissions; it does not authenticate
an end-user or query PostgreSQL. Verify the tenant, workspace, and exact current
remote before adding `--apply`. Existing ownership/remote fields in the source
must agree. It checks the exact source path and version, creates only an absent
destination using CAS, and verifies the written version. Identical reimports
are idempotent; different data or deletion history is a conflict. It never
deletes the source or prints token bytes. An uncertain write requires inspecting
the destination before retrying. Normal credential delivery has no legacy-key
fallback. GitHub App records and SSH/deploy keys are rejected: configure the
native GitHub App signer for installation credentials.


### Retired Python Git credential routes

Both Python handlers for `POST /v1/agent/workspaces/{workspace_id}/git/credentials`
and their router wiring have been removed. Route this URL to the Rust API;
there is no Python HTTP fallback. The native handler checks the authenticated
worker, current tenant/workspace assignment, OPA permission, and exact Git
remote before delivering PAT/OAuth or repository-limited GitHub App credentials.
The legacy Python Git helper module now retains only the generic credential-record
writer and default workspace path helper for remaining webhook callers. Local
clone/pull execution, token reads, credential URL injection, and fallback GitHub
App credential issuance have been removed. Clone execution uses the worker task
contract; credential delivery uses the native scoped broker. Native credential management,
GitHub App signing configuration, and the explicit legacy-token importer are
described above.


### Retired Python workspace registration

`POST /v1/agent/workspaces` now belongs to the Rust API for both user requests
and worker confirmations. The Python route, request model, and server-local
path normalization have been removed, along with unused legacy Git-token
write/delete helpers. Internal webhook code still uses the Python workspace
Redis mirror and generic Git credential-record writer until those callers move.

User admission atomically reserves the workspace and queues registration or
clone work. Worker confirmation creates a workspace for the authenticated
worker or updates its existing tenant/path binding, preserves omitted Git fields,
and records the advertised workspace transactionally. Worker paths are interpreted on the worker, never
expanded using the API server's home directory. Native PostgreSQL integration
coverage replaces the removed mocked Python registration tests.

### Workspace event projection

`workspace_events` formats existing agent events and worker output lines for the
dashboard SSE contract, using only the Rust standard library. It preserves the
message/part/status/tool/RLM/file/command/diagnostic/todo fields and replaces
worker-provided routing IDs with the caller's task, worker, and session IDs.
Frame encoding rejects control characters in event names and caps JSON data at
2 MiB. Non-object output JSON is rejected; malformed object JSON and empty text
are skipped, matching the legacy handling where applicable.

The `workspace_events` integration test checks 30 frozen payloads produced by
Python's `transform_agent_event` and `_parse_agent_output_line`, plus frame bounds
and header injection. The fixture is data only; the Rust tests do not run Python.
The native durable workspace stream uses this formatter. The superseded Python
workspace SSE routes and event formatters have been removed.

### Workspace-scoped output replay

`postgres::task_output::read_workspace_one` reads one durable output chunk after
a task-local cursor. It locks the requested tenant/workspace and task, verifies
the task still belongs to that workspace, and invokes authorization for both
resources before fetching output. Missing or mismatched ownership returns no
record; denial returns an error. The result uses the existing bounded output
page format, with a cursor that advances only for returned chunks. An idle
page preserves its cursor for the next poll.

This primitive does not create a global workspace cursor: concurrent tasks have
independent sequences. Stream wiring must retain that distinction and recheck
identity and authority before delivery, as the task output stream already does.
The native durable workspace SSE handler uses this primitive. PostgreSQL tests cover the scope
checks, both authorization gates, cursor progression, and task reassignment.

### Workspace stream task discovery

`postgres::workspace_event_source::page` discovers tasks directly within a
verified tenant/workspace. It uses an explicit C-collation task-ID keyset and
pages of 1–100 candidates, independent of the general tenant task-list cap.
`next_after` advances over denied or concurrently moved tasks; `None` finishes
that scan. A later scan must start again to detect newly inserted tasks or
changes to earlier IDs. This discovery cursor is separate from each task's
integer output-replay cursor.

Workspace and task rows remain locked through the read. Authorization runs
before reading task results and again afterward; workspace authorization is
also repeated before returning. Denied candidates are omitted, while policy
outages and authorization changes after a payload read fail the whole page.
The returned task data includes status, title, worker/session IDs, result, and
latest durable output cursor. Payloads over 2 MiB individually or in aggregate
fail explicitly. The native durable workspace SSE handler uses this reader
and the scoped replay primitive; the compatibility local proxy is described below.

### Native workspace SSE handler

The shared native runtime now serves `GET /v1/agent/workspaces/{id}/events` and
its `/v1/agent/codebases/{id}/events` alias. It discovers durable tasks in pages,
replays output with independent task cursors, and sends completed results after
that task's discovered output. Subsequent scans report status changes and new
output. The virtual `global` workspace emits the dashboard's idle status and
keeps the connection open under tenant identity and workspace-read policy.

Both opening and delivering a stream require verified identity and current OPA
permissions. Task events additionally recheck current workspace membership and
task-read access immediately before delivery. Streams pull data as the socket
can consume it, have a 15-minute maximum lifetime, and retain at most 4096 task
progress records per connection; exceeding the bound closes the stream. Each
discovery page retains its existing 100-candidate/2-MiB limits.

Reconnect starts a fresh replay. No global output cursor is inferred across
tasks; `Last-Event-ID`, query parameters, and request bodies are rejected. The
handler covers durable worker/task events. The compatibility local-agent `/event`
proxy is described below. The superseded Python routes have been removed.
This does not complete the overall application cutover.

### Incremental upstream SSE decoding

`http::event_decoder` parses decoded HTTP response-body bytes incrementally,
following the [WHATWG SSE event format](https://html.spec.whatwg.org/multipage/server-sent-events.html#parsing-an-event-stream).
It accepts CR, LF, and CRLF, removes one leading UTF-8 BOM, replaces malformed
UTF-8, joins data fields with newlines, tracks event names and committed IDs,
and records representable unsigned retry hints. Comments and unknown fields do
not dispatch events. EOF discards incomplete events. Callers can stop after any
returned message to apply backpressure; no internal message queue is built.

The configured bound applies to individual raw lines and accumulated data,
with an upper limit of 2 MiB; event names and IDs are limited to 128 and 512 bytes.
Exceeding a bound closes the decoder with an error. Retry values outside `u64`
are ignored. These explicit resource limits supplement the event grammar.
The decoder does not open connections, follow redirects, reconnect, authorize
messages, or generate outbound `Last-Event-ID` headers. HTTP body framing and
local-agent stream connection wiring are implemented in the layers below.

### Pollable local-agent SSE transport

`http::client::LocalClient::open_events` opens an explicitly configured loopback
HTTP event stream. It sends the client's explicit credential, validates a 200
`text/event-stream` response, and incrementally handles connection-close,
content-length, or chunked framing. Redirects, compressed responses, conflicting
framing, and forbidden framing/authentication trailers are rejected. Chunk
payloads are streamed rather than allocated from their declared size.

Each `Connection::poll` processes at most 65,536 input bytes and waits at most
100 ms for an idle socket. Partial chunk headers, delimiters, and SSE fields
survive a pending poll. The caller can recheck identity and workspace binding
between polls and before forwarding messages. The overall connection lifetime
is capped at 900 seconds, including the bounded handshake. EOF discards an
incomplete SSE event; truncated HTTP framing fails. Errors and drop shut down
the socket. The transport does not retry or choose a new destination.

Loopback TCP tests cover explicit headers, all three body-framing modes,
chunk metadata split across idle polls, malformed framing, MIME/status checks,
and idle/deadline behavior. Binding this connection to a verified local-agent
workspace and forwarding its messages is implemented by the local proxy below.

### Local-workspace event forwarding

The workspace SSE handler now detects a tenant-owned workspace with no remote
worker and a nonzero local agent port. With an explicit `local_bearer`, it opens
the existing `/event?directory=...` contract on loopback, decodes the stream
incrementally, and projects each JSON agent event into the dashboard format.
The directory comes from the database and is URL-encoded; callers cannot supply
an upstream URL or headers. Workspace and session read permissions are required.

Before opening, after the handshake, before each poll, and immediately before
sending an event, the handler reauthenticates and rechecks the workspace path,
port, tenant, and agent generation. A changed binding or shared port closes or
rejects the stream. Malformed upstream events and transport failures close it;
there is no automatic reconnect to a different process. An explicit native
process runtime is not assumed to implement this compatibility endpoint and
currently returns `native_local_events_not_configured` for this path.

The superseded Python workspace stream has been removed. The native proxy
supports the existing local compatibility endpoint; native-process event
publication and the full application cutover remain separate work.


### Python workspace stream retirement

Both Python workspace-event URL handlers, their event projection functions, the
process-local task output cache, and unused Redis worker-list/read helpers have
been removed. The native shared HTTP runtime owns the workspace and codebase
SSE aliases for durable task output and the authenticated local compatibility
proxy. The frozen projection fixture continues to test the prior Python format.

Offline workspaces receive the legacy completion message containing the stored
result, task title, and session IDs. Failed tasks emit an error message with
stored failure details after their discovered output. Terminal payload hashes
suppress repeats within a connection while allowing changed failure details to
be delivered. Reconnect replays stored history, as described above. Native
PostgreSQL integration covers remote and offline delivery, failures, aliases,
and access changes; Python tests cover the remaining webhook/completion callers.

### Durable monitoring storage

`postgres::monitor_messages` adds a tenant-owned PostgreSQL log for the remaining
monitoring migration. Migration 140 preserves historic rows with an unassigned
owner; tenant reads exclude those rows until an explicit import binds them.
New messages require a verified tenant and authorization before insertion and
again before commit. Duplicate IDs fail without overwriting any message.

Native writers lock the tenant row before allocating a monotonic cursor. Reads
use the same ownership lock, bounded ascending pages, and a second authorization
check before returning data. This prevents cursor polling from skipping a later
commit by another native writer. The storage API limits message and page sizes;
oversized historic rows produce an error instead of silent truncation.

This is the persistence layer only. Monitoring HTTP endpoints, producers, and
SQLite/MinIO imports still need migration before the Python monitoring service
can be removed. Existing external database writers must be migrated to this
serialized write path before using its cursor as a live-stream checkpoint.

### Native monitoring reads

The shared native HTTP runtime now handles `GET /v1/monitor/messages`,
`GET /v1/monitor/messages/search`, and `GET /v1/monitor/messages/count`.
All require verified identity and `monitor:read`, with the tenant taken from
identity. The handler rechecks both user and tenant before returning data and
sets `Cache-Control: no-store`. Unassigned historic rows are excluded.

Listing accepts `limit` (1–1000, default 100), `type`, and `use_cache`.
`use_cache=true` retains chronological display of the selected newest messages;
`false` returns newest first. Both read durable storage. Search requires `q`,
accepts the same limit, and performs case-insensitive literal substring matching
on content, agent name, and JSON metadata. It returns `{query,results,count}`;
`count` is the number returned. Count accepts `type` and returns
`{total,type_filter}`. Internal tenant/cursor fields are omitted from messages.
Unknown or duplicate parameters are rejected. Reads have a 15-second statement
timeout and a 2-MiB message payload bound; oversized results fail explicitly.

The old Python routes remain until their SQLite/MinIO messages and producers
have been migrated. These handlers currently expose messages in PostgreSQL;
they do not silently merge legacy process-local caches or external stores.

### Import legacy monitoring messages

`codetether-import-monitor` reads the legacy `/v1/monitor/export/json` format
(or a plain array of message objects) and imports it into the native log:

```sh
cargo run --manifest-path rust-api/Cargo.toml --locked --offline \
  --bin codetether-import-monitor -- TENANT monitoring-export.json
cargo run --manifest-path rust-api/Cargo.toml --locked --offline \
  --bin codetether-import-monitor -- TENANT monitoring-export.json --apply
```

The first command previews; the second applies. Run migrations first. The tool
uses `DATABASE_URL` or `A2A_DATABASE_URL` and the existing native PostgreSQL
transport (Unix socket or loopback TCP). This is a privileged database operator
utility: the operator explicitly assigns every message in the file to TENANT.
It does not infer ownership from message metadata or trust tenant fields in the
source. Split mixed-tenant exports into verified tenant-specific files first.

Each file must contain 1–1000 messages and fit within 1 MiB. The normal native
message size limits apply. Input shape and limits are checked before writes;
the whole file commits atomically. Existing IDs must have identical stored
fields and tenant ownership, including equivalent normalized timestamps.
Identical imports are repeatable; conflicts abort the entire file. Unassigned
historic PostgreSQL rows also conflict and are not silently reassigned. The
source file is never changed and only counts are printed. Preview checks
conflicts without inserting records or consuming cursors.

This imports message history only. It does not copy legacy intervention-table
records, process-local agent registration, or stats outside the message records.
Keep those sources until their separate migration is complete.

### Durable monitoring registry and statistics

Migration 141 creates tenant-owned `monitor_agents` and
`monitor_interventions` tables. `postgres::monitor_registry` provides atomic
registration and status updates with authorization checks before the mutation
and before commit. Re-registration resets status to active and message count to
zero, matching the old service. Updating a missing agent does not create it.
The same agent ID can be registered independently in different tenants.

The native monitor HTTP handler now also serves `GET /v1/monitor/agents` and
`GET /v1/monitor/stats`. Both reject query parameters, require `monitor:read`,
and recheck identity before returning data. Agent listing excludes tenant
metadata and fails explicitly above 1000 entries or its response-size bound.
Statistics preserve the seven response fields: message count, tool calls,
nonempty errors, tokens, average response time, registered agents, and
interventions. The legacy `active_agents` name counts registered agents,
including those whose status has changed, as the Python dictionary count did.
It does not substitute execution workers for monitored agents.

Average response time uses the latest 100 nonzero durable samples by insertion
cursor and retains the producer's units. Unlike the process-local Python deque,
it survives restarts. All aggregates are computed in one PostgreSQL statement.
Interventions are counted from their separate table, not inferred from arbitrary
message metadata. Native registration, intervention writes, and SSE publication are described
below. Historical intervention imports and full application cutover remain.

The unused Python `database.py` monitor save/list/count/stat helpers and their
row converter have been removed. Native persistence, reads, import and
statistics replace that database access surface. The separate Python
`MonitoringService` remains until its active producers and stream are migrated.

### Native monitoring interventions

`POST /v1/monitor/intervene` is now served by the native runtime. It requires
`monitor:write` and the existing JSON fields `agent_id`, `message`, and
`timestamp`. The caller's timestamp remains a required compatibility field;
the stored and returned timestamp comes from trusted server time. Message
content is limited to 64,000 UTF-8 bytes, agent IDs to 512 bytes, and the JSON
body to 128 KiB. Unknown fields and query parameters are rejected.

The intervention row and its `Human Operator` log entry commit together under
the tenant lock. Identity and policy are checked again before commit. A failed
log insert or revoked authorization rolls back both records. The target name
is resolved only within the caller's tenant; unknown IDs retain the legacy
`Unknown` display name. The response retains `{success,intervention}`.

This endpoint records a human intervention, as the old handler did; it does not
deliver or execute agent input. No new agent protocol is introduced. A failed
commit acknowledgement has an uncertain outcome and the HTTP layer does not
automatically retry. The superseded Python intervention handler and its unused
storage helpers have been removed now that native monitoring streams deliver
the committed records.

### Durable monitoring stream

`GET /v1/monitor/stream` now runs in the native shared HTTP runtime. Migration
142 adds `monitor_events` and transactional capture of new owned messages and
agent registration/status changes. The triggers lock the tenant before
allocating the event cursor, so a stream cannot skip a later commit from the
same tenant. Unowned legacy messages produce no event. Existing history is not
backfilled automatically; imports performed after this migration produce events.

A fresh connection starts at the current tenant event position. Its connection
message includes that position as an SSE ID; subsequent message and
`agent_status` frames carry durable IDs. Reconnect with `Last-Event-ID` to replay
later events. Payloads retain the former monitor format. Invalid, duplicate,
negative, or future cursors are rejected, as are query parameters and bodies.

The stream checks `monitor:read` and the same user/tenant binding before reads
and again before every frame or heartbeat is written. Reads fetch one event at
a time, idle polls wait one second, and connections expire after 15 minutes.
Payload errors or loss of authority close the connection rather than skip data.
The event history is retained; no pruning or retention job is introduced here.

The native intervention endpoint now publishes through this log atomically,
allowing removal of the Python intervention route/model and unused store/service
methods. The older Python general stream and its producers have since been removed,
as described below. Full application cutover and migration of historical
intervention-table records remain outstanding.

### A2A input monitoring

Accepted native A2A submissions now create their `External Client` monitoring
records in the same transaction as the task. The first accepted submission in a
tenant registers the stable `codetether-a2a` / `CodeTether A2A` monitor entry.
Monitoring triggers publish the resulting records to the durable event log.
Task publication still happens only after the database commit.

The task's tenant/message ID remains the deduplication boundary: a duplicate
submission adds no task, monitor record, agent registration, or event. Any
monitoring insert failure rolls back task creation. The tenant is locked before
workspace and worker ownership are checked, matching monitoring lock order.

Inputs up to 64,000 UTF-8 bytes occupy one record. Larger accepted inputs are
split at Unicode character boundaries into at most 16,000-character records,
each at most 64,000 bytes. Metadata carries `task_id`, `workspace_id`,
`message_id`, one-based `part_index`, and `part_count`; concatenating content in
part order restores the complete prompt. This keeps individual monitoring and
SSE payloads bounded without truncating an accepted A2A input. The native A2A
prompt's newline-separated text-part convention is preserved.

Completed-response monitoring and retirement of the Python producers are
described below.

### A2A response monitoring and Python producer retirement

Successful fenced worker completion now records the A2A text result before the
completion transaction commits. A monitoring failure rolls back the task/run
completion and its events, so the worker can reconcile or retry against the
still-running lease. Repeating an already completed run remains a conflict and
creates no duplicate response. Non-A2A tasks and absent results create no A2A
monitoring record; an explicitly empty text result is retained.

Response text uses the same bounded, ordered chunk convention as input text.
Metadata also includes run and worker IDs. Only the last chunk carries the
response-time sample: elapsed milliseconds from task creation to completion,
including queue time. This avoids counting one response multiple times in the
monitoring average. Completion acquires the tenant lock before worker/task locks
to match monitoring event publication order.

The Python A2A server's monitoring registration and message logging calls have
been removed, together with `log_agent_message`, the old monitor stream/read
routes, and the unused Python message writers, broadcasters, and registry
methods. Those live monitoring paths are now implemented by the native API.
The legacy history archive and JSON/CSV export routes remain temporarily for
migration, along with unrelated bridge and voice functionality. This is not a
full application cutover or completion of the Python-to-Rust migration.

### Native monitoring export utility

`codetether-export-monitor` exports a tenant's PostgreSQL monitoring history
without Python. It writes one consistent snapshot of messages, statistics, and
counts, fetching only 16 records at a time. New concurrent messages are excluded
from that snapshot. JSON retains the legacy export envelope; CSV retains its
seven columns and correctly escapes quotes, commas, and line breaks in every
field. Null CSV values are empty fields.

```sh
cargo run --manifest-path rust-api/Cargo.toml --locked --offline \
  --bin codetether-export-monitor -- TENANT monitoring.json
cargo run --manifest-path rust-api/Cargo.toml --locked --offline \
  --bin codetether-export-monitor -- TENANT monitoring.csv --csv --limit 10000
```

All messages are exported by default, newest timestamp first. `--limit` is
optional and must be positive. The command uses `DATABASE_URL` or
`A2A_DATABASE_URL` with the existing native transport. It is a privileged
operator utility: the supplied tenant is an explicit operator selection.

Output is staged in a private file in the destination directory, flushed to
disk, then published using a new hard link. Existing destinations are never
replaced, including ones created concurrently. Failed exports do not publish a
partial destination. Individual JSON records above 1,000,000 bytes fail explicitly; no records are
silently truncated. The reusable exporter
checks its authorization callback before batches, records, and completion.

The native HTTP endpoints `/v1/monitor/export/json` and `/v1/monitor/export/csv`
require `monitor:read` and export only the authenticated tenant. They accept a
positive `limit` (default 10000) and `all_messages=true` to export all history.
Snapshots are staged in a private, immediately unlinked file before response
headers are sent. Delivery uses 64 KiB chunks and a known Content-Length, with
authorization checked before headers and each chunk. Revocation, shutdown, or
the 15-minute export-and-download deadline stops delivery. Failed staging
returns an error without publishing a partial download. Legacy Python archive
export routes are retired; see the archive extraction instructions below.
Large JSON exports must be split into bounded message arrays before using the
current bounded import utility.

### Moving legacy monitoring archives into PostgreSQL

The Rust monitoring API replaces the Python monitoring service and its export
routes. It does not open legacy SQLite databases or load a partial MinIO cache
at startup. Keep original archives and backups until migration is verified.
Legacy archives have no trustworthy tenant ownership: an operator must select
the destination tenant explicitly.

For SQLite, use the SQLite command-line tool on a consistent backup. The supplied
query reads all messages and emits one JSON object per line, including escaped
line breaks and parsed metadata. SQLite is an optional extraction tool, not a
Rust dependency or an API runtime requirement. Run from the repository root:

```sh
# Choose a new output path. noclobber prevents overwriting an existing export.
(umask 077; set -C; sqlite3 -readonly -batch -bail -noheader /path/to/monitor-backup.db \
  < rust-api/sql/legacy/export_monitor.sql > /path/to/messages.jsonl)
cargo run --manifest-path rust-api/Cargo.toml --locked --offline \
  --bin codetether-import-monitor -- TENANT /path/to/messages.jsonl --json-lines
# Apply only after inspecting the preview and confirming the selected tenant.
cargo run --manifest-path rust-api/Cargo.toml --locked --offline \
  --bin codetether-import-monitor -- TENANT /path/to/messages.jsonl --json-lines --apply
```

Check extraction exit status before importing; a failed extraction can leave a
partial output file. The importer never modifies its input. Each JSON-lines
record is atomic and checks existing IDs. A later invalid record stops the run;
earlier successful records remain committed. Retrying identical input skips
identical records and rejects conflicting content or ownership. Preview checks
each record independently against current database state; it does not simulate
conflicts between new records in the same file. Memory is bounded per record,
while total archive size is unrestricted. The existing per-message field limits
still apply; malformed or oversized messages fail rather than being truncated.

For MinIO, export the complete `messages/` object prefix using your object-store
backup tooling, then normalize each message object to a single JSON line and
use the same importer. Do not use `messages_index.json` as an inventory: it only
contains recent IDs. Preserve `stats.json`, SQLite `stats` and `interventions`,
and all original objects separately. This importer transfers messages only;
legacy aggregate counters and intervention records are not imported. Native
statistics are derived from the tenant's PostgreSQL records.

### Legacy monitoring UI URLs

The Rust runtime redirects `GET`/`HEAD` requests for `/v1/monitor`,
`/v1/monitor/`, and `/v1/monitor/classic` to the React Activity page at
`CODETETHER_WEB_ORIGIN/dashboard/activity`. Set `CODETETHER_WEB_ORIGIN` to the
explicit HTTP(S) origin hosting `web/`, for example
`https://192.168.50.101:3004`. Missing or invalid configuration returns 503.
Redirects are temporary and not cached; request hosts, query parameters, and
credentials never contribute to the destination. The obsolete
`/v1/monitor/monitor.js` returns 410. Monitoring data APIs are unchanged.

The Activity page uses the existing tenant-aware authenticated API setup and
fetch-based SSE, with bearer credentials in headers and `Last-Event-ID` for
reconnects. Authentication/authorization failures stop retries. Changing the
session or tenant cancels the old stream and clears its displayed messages.
The standalone HTML files in `ui/` are historical assets, no longer served by
the Python or Rust API; their retired OpenCode calls are not supported.

### Forgejo terminal publication cutover

Forgejo transcript publication, lifecycle updates, review/fix handoff, terminal
comments, and Temporal stage signals run through the Rust publication worker
configured by `CODETETHER_FORGEJO_PUBLICATION_FILE`. The Python GitHub terminal
hook is removed; the Python Forgejo completion module and
its session-reader module are removed. Worker-synced sessions must be persisted
through the native tenant-scoped session APIs. Publication no longer consults
unscoped Redis message caches, process-local message maps, agent HTTP fallbacks,
or `.codetether/state/session` files.

New terminal comments prefer the task's validated `forgejo_agent_task_url`.
Otherwise, `CODETETHER_PUBLIC_URL` and `CODETETHER_SESSION_VIEW_SECRET` (falling
back to `FORGEJO_WEBHOOK_SECRET`) enable an HMAC-signed transcript link.
`CODETETHER_SESSION_VIEW_TTL_SECONDS` defaults to 604800. Expiry is relative to
the persisted completion time, or creation time when completion time is absent,
so retries produce stable bodies. Missing or invalid link configuration omits
the link without preventing the terminal comment. Existing journaled comment
bodies are reused exactly, including after key/configuration rotation; uncertain
writes are reconciled rather than posted again.

The remaining Python workspace metadata cache is still used by legacy webhook
admission and worker-pool code. Its removal is separate from this transcript
cutover. Original session archives are not modified or deleted.

The unused Python Forgejo event list/append/normalization/publication methods
are removed. Transcript delivery now has one implementation: Rust normalizes
stored messages, redacts nested credential fields, preserves declared tool
call/result types, and publishes with durable message-based event identities.
Malformed non-object tool records are skipped; identical tool payloads in
separate positions retain distinct identities. Publication resumes after the
highest remote sequence, skips known event IDs, and stops on uncertain writes
until the remote event list can be reconciled. The remaining Python Forgejo
client supports legacy task admission, reads, and lifecycle calls only.

### LiveKit voice API

`livekit` implements LiveKit's existing [Twirp JSON room API](https://docs.livekit.io/reference/other/roomservice-api/)
and [agent dispatch API](https://docs.livekit.io/reference/agents/agent-dispatch-service-api/)
directly, without an SDK or additional Cargo dependencies. It supports room
creation, lookup and deletion, named agent dispatch, and participant lookup.
Control requests go only to an explicitly supplied loopback socket (local
LiveKit or an operator-managed TLS gateway); remote TLS and the public browser
WebSocket URL are not configured by this module. There are no automatic retries
or redirects. A failed or malformed mutation receipt reports an uncertain
outcome so callers can reconcile before retrying.

HS256 service JWTs expire after 60 seconds and carry only the permission required
by the operation; room-admin grants are scoped to the requested room. Participant
JWTs expire after one hour, allow publishing/subscribing, and disallow room
administration, data publishing, recording, and participant metadata updates,
matching the existing Python voice participant role. Credentials are explicit
constructor arguments and are not included in diagnostic errors.

The ownership helper stamps verified user/tenant identifiers and checks the
room's stored ownership version. Voice state uses only LiveKit's server-assigned
AGENT participant kind (ProtoJSON string or integer enum), never a participant's
self-declared metadata. The native `/v1/voice` routes authorize requests through OPA and pin the verified
user and tenant throughout the operation. Creating a targeted session locks the
workspace and session rows until room creation and agent dispatch finish;
foreign targets return 404 before contacting LiveKit. Reconnect requests ignore
the supplied participant identity and mint a token only for the verified owner.
Room lookup, state, and deletion require matching ownership metadata. The voice
catalog remains public. The Python voice HTTP handlers and ownership helper are
retired; the separate voice-worker and remote-employee Python applications remain to be migrated.

Set `CODETETHER_LIVEKIT_ADDR` to the loopback control endpoint (for example
`127.0.0.1:7880` for local LiveKit), `LIVEKIT_API_KEY`, and `LIVEKIT_API_SECRET`.
Set `LIVEKIT_PUBLIC_URL` to the browser-accessible `wss://` or `ws://` origin;
when omitted it is derived from `LIVEKIT_URL`. Remote LiveKit control traffic
requires an explicitly configured local TLS gateway. Credentials are never sent
to the public URL by the Rust API. `LIVEKIT_VOICE_AGENT_NAME` selects the worker,
falling back to `VOICE_AGENT_NAME`, then `codetether-voice-agent`. Missing or
invalid configuration disables session operations with 503.

Creating a session uses a full random UUID in its `voice-` room name. A failed
dispatch triggers best-effort room cleanup only if authorization and ownership
still hold. If authorization is revoked, cleanup is not attempted; the empty
room has a 300-second timeout. The API never returns its participant token until
dispatch has succeeded. Creation failures return 503 without upstream details.

Validation: `cargo test --manifest-path rust-api/Cargo.toml --locked --offline
--lib livekit::tests` checks real local HTTP requests and responses, minimal grants,
a fixed independently generated HMAC token, ownership separation, enum handling,
and uncertain mutation receipts. These tests do not claim an end-to-end deployed
LiveKit media session.

The ignored PostgreSQL integration test
`native_voice_api_preserves_ownership_and_target_authority` also exercises the
HTTP handlers against real PostgreSQL, OPA, and a local Twirp fixture, including
foreign targets, row locks, reconnect identity, cleanup, and mid-request
revocation. Run it with `cargo test --manifest-path rust-api/Cargo.toml --locked
--offline --test postgres_wire native_voice_api_preserves_ownership_and_target_authority
-- --ignored --exact` (requires Docker, the PostgreSQL image, and OPA).

### Legacy LiveKit token endpoint

`POST /v1/livekit/token` now runs in Rust and returns the existing `access_token`,
`join_url`, and `expires_at` fields. It accepts `room_name`, `identity`, `role`,
optional string `metadata`, and `ttl_minutes` (1–1440, default 60). The five role
mappings—admin, moderator, publisher, participant, viewer—retain their existing
LiveKit grants; unknown role names fall back to participant. The default
`join_url` is the HTTP(S) form of the configured public LiveKit origin.

This endpoint requires `voice:write` and a room whose stored ownership metadata
matches the authenticated user and tenant. `identity` must equal that verified
user, and an admin token additionally requires `voice:delete`, since it permits
destructive room control. Permission and identity are rechecked after lookup and
before returning a token. Unowned legacy rooms and other tenants' rooms return
404. This replaces the former shared-auth check that accepted caller-selected
identities and roles without checking the target room. Use the native voice
creation endpoint to establish an owned room first.

The old Python token route, request/response models, and server-owned LiveKit
bridge initialization are removed. The legacy `enhanced_agents.MediaAgent` and its Python LiveKit bridge are
retired; media commands use the native MCP tool described below. Token role tests and the
PostgreSQL/OPA voice integration test cover the replacement; a deployed media
session remains outside those protocol tests.


### Media agent commands over MCP

The native `media_session` tool accepts a `command` string, for example
`{"name":"media_session","arguments":{"command":"create room TeamCall"}}`
in an ordinary MCP `tools/call`. It is included in tool discovery and uses the
existing MCP authentication and policy context. Supported commands create a
room, join an owned room, inspect its participants, or return help. Room listing
remains unsupported, as in the old agent. `room info TeamCall` now parses the
actual room name instead of the word `info`.

Results contain an agent message with text and data parts. Create/join data
includes the room name, verified participant identity, role, one-hour expiry,
public join origin, and a separate access token. Credentials are not placed in
URLs. Text such as `as another-user` never changes authenticated identity. Room
creation stamps user/tenant ownership; existing rooms and CreateRoom responses
must have matching ownership before any participant token is minted. Admin
roles require `voice:delete` in addition to `voice:write`. Room inspection requires
`voice:read`. Generic media room creation does not dispatch a voice worker.

The Python `MediaAgent`, bridge module, and their superseded tests are removed.
All four legacy built-in agents now have native MCP replacements. Python LiveKit package dependencies remain because `apps/voice-agent`
and `apps/remote_employee` still use them. Native LiveKit unit tests and the
PostgreSQL/OPA integration test cover command parsing, generic room creation,
join/inspection, spoofed identities, foreign rooms, and restricted API keys;
they do not establish deployed audio/video connectivity.


### Stateless built-in agent tools

The authenticated MCP tools `calculate` and `analyze_text` replace the Python
calculator and analysis agents. Each accepts exactly `{"text":"..."}` and
returns the existing text response in `structuredContent.text`. Both require
`agent:execute`, an authenticated tenant, and a second authorization check before
successful output. They do not access the database or invoke an external model.

`calculate` supports add, subtract, multiply, divide, square, and square root.
It consumes the first one or two decimal numbers, as the original agent did;
it is not a general expression evaluator. Explicit operation words now take
precedence over minus signs in negative operands, and compact `2-3` subtraction
produces -1. Division by zero and negative square roots retain their explanatory
responses. Inputs and results must be finite; overflow returns an MCP tool error.
Inputs are limited to 16 KiB and at most 1,024 numeric tokens. Unicode decimal
digits are supported using the repository's existing decimal-character table.

`analyze_text` counts Unicode characters, whitespace-separated words, nonempty
period-separated sentences, and average word length to one decimal place.
The Python whitespace control characters U+001C–U+001F are retained. Input is
limited to 16 KiB. Example tool calls:

```json
{"name":"calculate","arguments":{"text":"multiply -2 and 3"}}
{"name":"analyze_text","arguments":{"text":"Hello world. Next."}}
```

`tests/fixtures/builtin-agents.json` captures responses from the replaced Python
implementations for 22 cases. Native unit tests separately exercise signed
operands and bounded/non-finite inputs. The ignored OPA integration test verifies
role permissions, API-key scopes, and authorization revocation; run
`cargo test --manifest-path rust-api/Cargo.toml --locked --offline --test builtin_tools -- --include-ignored`.
The memory-agent behavior is verified by the native PostgreSQL tests described
below. Historical
Python examples that select calculator or analysis registry entries should use
the MCP tools above; they no longer start these removed local agents.


### Durable agent memory

The `agent_memory` MCP tool replaces Python's process-local memory agent. Pass
one `command` string, for example:

```json
{"name":"agent_memory","arguments":{"command":"store project notes as context"}}
{"name":"agent_memory","arguments":{"command":"get context"}}
{"name":"agent_memory","arguments":{"command":"list keys"}}
{"name":"agent_memory","arguments":{"command":"forget context"}}
```

Keys and values are lowercased, matching the old command interface. Overwriting a
key keeps its insertion position; deleting and recreating it moves it to the
end. Command verbs are matched as words, so `forget` now deletes rather than
accidentally matching `get`. The response is in `structuredContent.text`.

Migration 144 creates `agent_memory_entries`. Memory is shared by authorized
users and agents within a tenant and survives process restarts. Reads/help
require `agent:read`; writes/deletes require `agent:write`. The tenant row is
locked during operations, and authorization is checked before access and again
before commit. Revocation rolls back mutations. Each tenant may store 1,000
keys; keys are at most 256 UTF-8 bytes without control characters, values at most
8 KiB, and command input at most 16 KiB. A full namespace still permits updating
or deleting existing keys. Commit uncertainty is returned as an unavailable
operation, never reported as confirmed success.

The old Python class and its tests are removed; the legacy broker scaffolding
remains for its separate migration. No running Python dictionary is automatically
imported: existing process-local values must be explicitly stored through the
native tool before that process is retired. No existing archive is deleted.

`tests/fixtures/agent-memory.json` captures 15 commands and responses from the
Python implementation. The PostgreSQL integration test additionally verifies
migration re-entry, separate connections, tenant isolation, mutation rollback,
concurrent quota enforcement, and MCP authorization. Run:

```bash
cargo test --manifest-path rust-api/Cargo.toml --locked --offline --test postgres_wire native_agent_memory_is_durable_scoped_and_atomic -- --ignored --exact
```

### Calling native tools without the Python agent examples

The standard-library-only example uses the existing MCP endpoint and the
2026-07-28 protocol, with explicit per-request metadata and bearer credentials:

```bash
export CODETETHER_API_ADDR=127.0.0.1:8003
# Set CODETETHER_API_TOKEN to an authorized bearer token in your shell.
cargo run --manifest-path rust-api/Cargo.toml --locked --offline --example mcp_tools -- discover
cargo run --manifest-path rust-api/Cargo.toml --locked --offline --example mcp_tools -- list
cargo run --manifest-path rust-api/Cargo.toml --locked --offline --example mcp_tools -- call calculate '{"text":"2+3"}'
cargo run --manifest-path rust-api/Cargo.toml --locked --offline --example mcp_tools -- call agent_memory '{"command":"store example as hello"}'
```

This example targets CodeTether's tools through an explicit loopback endpoint
(or a local authenticated gateway). It is not a general-purpose MCP SDK:
remote TLS, custom schema-directed parameter headers, subscriptions, and
automatic interactive input/resumption are not implemented. An
`input_required` result is printed for the caller to inspect. The current
CodeTether tool schemas do not require custom parameter headers.

JSON and finite request-scoped SSE responses are supported, including HTTP
chunked framing and progress notifications. Responses are buffered within a
1 MiB limit and a 30-second request deadline; event streams must finish within
that deadline. Missing or malformed results, redirects, and transport failures
during a tool call report an uncertain outcome. Calls are never automatically
retried. Tool errors return a nonzero exit status. Tokens are not printed.

The legacy Python server no longer initializes or cleans up an empty built-in
agent registry. Its remaining broker startup and shutdown still run; custom
Python broker agents remain pending migration.

Protocol reference:
https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http

### HTTP health checks in the native health worker

The authorized health/rule worker also evaluates stored `http` checks when
`CODETETHER_HEALTH_HTTP_TARGETS_FILE` names an operator-managed JSON file.
Use it with `CODETETHER_HEALTH_WORKSPACES`, the service-token file, and Redis
event configuration already required by the native health worker.

The file is an array of at most 64 exact tenant/URL bindings (64 KiB maximum):

```json
[
  {
    "tenant_id": "your-tenant",
    "url": "https://service.example/health",
    "address": "127.0.0.1:8095",
    "path": "/health",
    "token": "optional-gateway-bearer-token"
  }
]
```

The stored check's `check_config.url` must exactly match a binding for its tenant.
Only the operator file selects the socket, path, and optional bearer credential.
The address must be loopback. A directly local HTTP service can be checked
there; for HTTPS or remote destinations, configure a reverse gateway that
verifies upstream TLS and restricts forwarding to the intended target.
The `url` field is an identifier, not a URL dynamically forwarded by the API.
Protect this file as a credential file; replace it atomically when updating it.

Checks accept GET (default), POST with an empty body, or HEAD; method names are
case insensitive. `expected_status` defaults to 200 and must be 200–599.
`timeout_ms` defaults to 5000 and must be 1–10000. A matching response is
healthy; an unexpected 200–499 is degraded; an unexpected 500–599 is failed.
Transport errors and unmapped tenant targets are failed checks. Redirects are
observed as status codes, never followed. Only response headers are read.
No credentials, response bodies, or transport error details are persisted.

Without the target file, HTTP checks are left due and untouched. An invalid or
unreadable target file fails the sweep instead of silently disabling targets.
A sweep stops starting checks after 30 seconds of evaluation time; any in-flight
probe can take up to its configured timeout. Unprocessed rows remain due.

Results, failure counters, and next-check times commit together. Authorization
is checked before each evaluation and before commit; revocation rolls back the
batch. Health events and threshold-rule evaluation happen after commit, through
the existing native pipeline. HTTP requests themselves cannot be rolled back.
The legacy Python monitor retains only SQL-query checks; those still need a
native replacement.

### SQL health checks and retirement of the Python monitor

SQL probes join the native health/rule worker when
`CODETETHER_HEALTH_SQL_TARGETS_FILE` points to an operator-managed JSON array.
The existing health workspace, service-token, and Redis settings still apply.

```json
[
  {
    "tenant_id": "your-tenant",
    "query": "SELECT count(*) FROM health_probe_view",
    "database_url": "postgresql://health_reader:password@127.0.0.1:5432/application"
  }
]
```

Each stored `db_query` check must exactly match its tenant's configured query.
The operator file supplies independent database credentials; the probe never
uses the API's normal database connection. Use a dedicated login with SELECT
grants only on the intended views or tables, and enforce tenant visibility with
grants and row-level security. The query binding authorizes that dataset for
the named tenant. A query or view that explicitly exposes other tenants is not
made safe merely by listing it in this file.

The reader must not be a superuser or have BYPASSRLS, CREATEROLE, CREATEDB, or
REPLICATION privileges. Each probe opens a separate read-only transaction,
sets `app.current_tenant_id` and `app.current_tenant`, applies a five-second
statement timeout and one-second lock timeout, reads its result, and rolls back.
The database URL uses the existing explicit local PostgreSQL transport; remote
TLS requires an operator-managed secure local transport. Protect the file as
a credential file.

The file is limited to 64 KiB and 64 unique tenant/query entries. Queries must
start with SELECT, contain no semicolon, and fit within 16 KiB. They run as a
materialized subquery; the first column of the first row is the measured value.
No rows or a SQL NULL produce a null measurement. JSON results are limited to
64 KiB after decoding, with the database transport's overall response bound
also enforced. SQL errors and rejected reader privileges produce a failed
check without publishing query text or credentials in the error.

Optional `threshold_min` and `threshold_max` must be JSON numbers or null.
Comparisons use PostgreSQL numeric arithmetic, preserving large-integer
precision. Values outside a bound are degraded. Null measurements are healthy,
as in the old monitor. Non-numeric values are supported without thresholds;
applying numeric thresholds to them fails explicitly.

Without the file, SQL checks remain due and untouched. An invalid file fails
the sweep. Results use the same authorized, atomic persistence and post-commit
event/rule pipeline as HTTP checks. The Python health monitor and its lifecycle
hooks are retired; Python event-rule ingestion remains separate migration work.

### Durable caller events through MCP

The `publish_event` MCP tool records an event and evaluates event-triggered
rules in one explicitly selected workspace:

```json
{
  "event_id": "build-184-finished",
  "codebase_id": "workspace-id",
  "event_type": "build.finished",
  "data": {"success": false}
}
```

The caller needs the same tenant/workspace access and `automation:write` and
`tasks:write` permissions as native rule evaluation. The source identity is
derived from the authenticated tenant and user; neither source nor tenant can
be supplied as tool arguments. Event data is a caller assertion, not evidence
of a provider payment, workload identity, or authorization grant.

Migration 145 stores the event and a snapshot of up to 10,000 matching enabled
rule IDs before any task is created. Payloads are limited to 256 KiB and the
rule-ID snapshot to 512 KiB. Reusing an event ID with different workspace,
type, or JSON data conflicts; equivalent JSON object key ordering is accepted.
IDs are scoped to the authenticated tenant/user source.

Each call processes at most 100 snapshot entries and stops starting another
entry after 20 seconds. The response contains `event_id`, `source`,
`processed_rules`, `total_rules`, and `status` (`pending` or `complete`).
Repeat the exact same tool arguments while pending. `complete` means the
snapshot has been evaluated, not that any resulting tasks have finished.

Each rule's existing receipt commits with its task or deliberate skip. If the
progress commit is lost, replay does not create those tasks again. Rules added
after admission are not added to the snapshot; deleted or moved rules are
skipped. Filters, enabled state, cooldown, and workspace ownership are checked
again during dispatch. An invalid rule or unavailable dependency leaves the
page resumable after the condition is resolved.

Identity and workspace permissions are rechecked before admission commits,
before each dispatch, and before progress commits. Previously committed tasks
are not undone by a later revocation. Task creation uses native worker
notification and durable pending-task polling; a failed live notification does
not erase the task.

This is an executable event-rule entry point, not a replacement for all broker
publication. It does not forward raw Redis events. Automatic recovery of an
abandoned pending event requires the producer-scoped worker described below.
The Python broker callbacks and their producers remain until they can use
authenticated native event ingestion; no global Redis
payload is treated as tenant authority.

### Producer-scoped event recovery

Set `CODETETHER_EVENT_WORKSPACES` to a comma-separated list of workspace IDs
and `CODETETHER_SERVICE_TOKEN_FILE` to the absolute path of a current service
bearer token. Native startup creates an owned recovery worker for each
authorized workspace.

Each worker resumes one pending event page every five seconds, starting
immediately. It reads events whose tenant, owner, and workspace match the
authenticated producer and configured scope. Submit events using that same
producer identity if they need automatic recovery. Events belonging to another
user remain available to that user through `publish_event`; this worker does
not impersonate them.

The worker pins its initial tenant and user ID. Refreshing the token for that
same identity is supported; expiration, revocation, changed identity, or lost
workspace permissions halt the worker. Other operation failures also halt it
with a bounded error log, retaining the durable cursor for inspection and
restart. Existing receipts protect against repeated task creation after a
lost progress commit.

Workers stop on runtime shutdown, finishing at most their in-flight page.
`Services::event_status` exposes completed ticks, resumed pages, and a halted
error, while proactive rule-engine status includes live event-worker handles.
This recovery worker does not yet migrate legacy Python broker publishers.

### Native GitHub workflow startup

Set `CODETETHER_GITHUB_WORKER_FILE` to an absolute JSON configuration path:

```json
{
  "webhook_file": "/etc/codetether/github-webhook.json",
  "credential_file": "/etc/codetether/github-credentials.json",
  "interval_seconds": 30,
  "batch_size": 8,
  "auto_merge": false,
  "publisher": "checks",
  "progress_interval_seconds": 300
}
```

The referenced files use the existing GitHub webhook and GitHub App workspace
credential schemas. Configure the same webhook file for HTTP intake. The
credential file supplies the explicit loopback GitHub gateway, App client ID,
public JWK, Vault Transit endpoint/key/version, token file, and enrolled
repositories. Private keys stay in Vault; returned signatures are verified
against the configured public key.

Every webhook repository must match a credential enrollment by tenant,
workspace, repository, and installation ID. At most 16 repositories run in one
host. Configuration is captured at startup; repository changes and Vault token
rotation require restart. Service-token files are reread each cycle and may
rotate for the pinned principal. An invalid configuration prevents HTTP serving;
a credential or workflow failure halts that worker and logs its phase and error.
Correct the cause and restart to resume durable work.

All seven fields are required. Poll intervals are 1–3600 seconds, batch sizes
1–32, and progress intervals 60–3600 seconds or `null` to disable progress
comments. Publisher values are exactly `checks`, `statuses`, or `off`.
The worker runs the full admitted repository workflow, including progress,
review and completion handling; `auto_merge` must explicitly enable merges.
Shutdown signals every worker before joining its in-flight cycle.

Native GitHub issue progress reads its destination from the durable admission and
its display content from the admitted run. It does not require a commit SHA;
commit status and check publication still do. Mutable task metadata and stored
issue URLs cannot redirect progress comments.

The configured progress path is tested through the actual API executable,
PostgreSQL, OPA, and local Vault/GitHub gateways. The test performs real RSA
signing with an ephemeral test key, checks each outbound credential, confirms
one progress comment, expires the service token, and restarts the executable
to verify that the durable ledger suppresses duplicate comments. Run it with:

```bash
cargo test --manifest-path rust-api/Cargo.toml --locked --offline --test postgres_wire \
  executable_github_worker_signs_and_publishes_progress_once -- --ignored --exact
```

This requires Docker with the local `postgres:16-alpine` image, OPA, and Node
(for the test signer's built-in crypto). No production service is contacted.
The test covers progress for a native admitted task, not every workflow
transition or legacy run lacking an admission. The Python progress service,
its startup hooks, and its separate GitHub authentication helper have been
removed. Progress publication is configured only through the native worker;
`GITHUB_PROGRESS_ENABLED` and `GITHUB_PROGRESS_INTERVAL_SECONDS` no longer apply.
Existing task/run rows and their progress fields are preserved. Legacy runs
without immutable native admissions are not automatically published from
mutable task metadata; explicit migration of those runs remains outstanding.
This is a known cutover gap, not completion of the overall migration.

### Inspect legacy GitHub progress runs

Before enrolling old runs, inspect the gap using a database role with SELECT
access to the task, workspace, and GitHub admission tables:

```bash
cargo run --manifest-path rust-api/Cargo.toml --locked --offline \
  --bin codetether-db-diagnostics -- --github-progress-gap TENANT
```

The command reads `DATABASE_URL` (or `A2A_DATABASE_URL`) and opens a read-only
snapshot. It returns up to 100 running fire-and-forget runs with a stored GitHub
issue URL but no matching native admission for the tenant, task, run, and
workspace. Each row contains `run_id`, `task_id`, `workspace_id`, `task_running`,
`workspace_owned`, and `installation_hint_present`. URLs, metadata, prompts,
and credentials are not printed.

If `next_after_run_id` is non-null, pass it as the final argument to read the next
page. Each invocation uses a new snapshot, so stop concurrent state changes if
you need a fixed inventory. Missing admission tables or unavailable storage
produce an error rather than an empty success.

These are inspection hints, not verified GitHub bindings. An installation hint
can be malformed or untrusted, and admission presence alone does not prove
current policy authorization or configuration readiness. No runs are enrolled,
no migrations are applied, and no comments are sent. Explicit legacy enrollment
remains outstanding.

### Event-rule producer cutover

The Python message brokers no longer evaluate proactive rules. To trigger
rules, call the native MCP `publish_event` tool with a stable `event_id`,
`codebase_id` (workspace), `event_type`, and `data`. Retry identical arguments
while the response is `pending`; changed contents under the same producer and
ID conflict. Ordinary broker notifications continue independently.

`CODETETHER_EVENT_WORKSPACES` and `CODETETHER_SERVICE_TOKEN_FILE` configure
recovery of pending events belonging to that service identity. Python's
`RULE_ENGINE_ENABLED` and `RULE_CHECK_INTERVAL_SECONDS` are retired. Stored
rules and their history are preserved.

### Perpetual-loop runtime cutover

The Python perpetual-loop manager and its hosted-worker completion hooks have
been removed. Configure the Rust API with `CODETETHER_LOOP_WORKSPACES` (comma
separated workspace IDs) and `CODETETHER_SERVICE_TOKEN_FILE` (absolute path to a
service bearer token). Set `CODETETHER_RECOVERY_ENABLED=true` to run daily
counter resets, orphan recovery and missed completion reconciliation for the
service identity's tenant. Native worker completion also records loop feedback.

`PERPETUAL_LOOP_POLL_SECONDS` remains supported (default 15, integer 1–3600),
as does `LOOP_DOWNGRADE_THRESHOLD` (default 0.8, finite number 0–1). Invalid
settings fail startup when loop polling is enabled. `PERPETUAL_LOOPS_ENABLED`
is retired; omitting `CODETETHER_LOOP_WORKSPACES` disables loop polling.
Persisted loop budgets, state, iteration records and audit history are retained.
The Python hosted worker has been removed; use registered native workers for
queued execution. Recovery reconciles persisted terminal tasks when configured.

### Repository reconciliation cutover

The Python GitHub/Forgejo terminal reconciliation timer has been removed.
Configure native polling using `CODETETHER_GITHUB_WORKER_FILE` and/or
`CODETETHER_FORGEJO_PUBLICATION_FILE`, including the desired repository bindings
and review/recovery options. The Python reconciler enable/interval environment
variables no longer start background work. Native polling uses explicit
bindings and admissions; legacy task metadata alone does not enroll a repository.
Python webhook hooks still run for their remaining callers during migration.

### Check Keycloak discovery transport

The native `codetether-keycloak-check` replaces
`scripts/check_keycloak_transport.py`. Point `KEYCLOAK_GATEWAY_ADDR` at a
loopback HTTP gateway that verifies upstream TLS and preserves Keycloak's
`/realms/...` paths. Set `KEYCLOAK_REALM` and the public HTTPS
`KEYCLOAK_ISSUER`, then run:

```bash
cargo run --manifest-path rust-api/Cargo.toml --locked --offline \
  --bin codetether-keycloak-check
```

The default only checks discovery, even if credentials are present. To also
issue a service-account token and inspect its issuer, add `-- --service-token`
and provide `KEYCLOAK_PROVISIONER_CLIENT_ID` and
`KEYCLOAK_PROVISIONER_CLIENT_SECRET` through the environment. Optional
`KEYCLOAK_PROVISIONER_REALM` defaults to `KEYCLOAK_REALM`.

The JSON report contains boolean results only. Token issuer inspection does
not verify the signature, audience, or user login; `signature_verified` and
`user_login_attempted` remain false. Responses, tokens and credentials are not
printed. Redirects and discovery-supplied token endpoints are not followed.
To compare a different transport, configure a different local gateway address;
the old `--compare-internal` flag and implicit `KEYCLOAK_URL` routing are retired.

### A2A context-only follow-ups

`SendMessage` and `SendStreamingMessage` accept a previously returned
`contextId` without a `taskId` to create a new text task in the same conversation.
Use a new `messageId`, `metadata.codetetherWorkspaceId`, and
`configuration.returnImmediately=true` as for initial submissions. The caller
needs read and write permission in the original tenant and workspace. Unknown,
foreign, or different-workspace contexts are denied; an arbitrary client-created
context ID is not adopted.

Migration 146 stores context identity and the original input separately from
worker-editable metadata. Follow-ups reuse original inputs rather than
recursively embedding earlier expanded prompts.
The original task ID remains the context ID. Follow-up prompts include stored
conversation inputs, task states and results. Contexts exceeding 100 tasks or
512 KiB of serialized history are rejected without dispatch rather than silently
truncated. A root task cannot be deleted while another task references its
context. Repeating a message ID does not create or publish another task.

This adds new tasks within a context; messages targeting an existing `taskId`,
blocking completion, non-text inputs, reference-task lists and push notification
configuration remain unsupported by this submission path.

### Retired Python SDK agent servers

The Python `agents_server` and `integrated_agents_server` variants, and the
`run_server.py run --agents-sdk` option, are retired. The API does not run
OpenAI Agents SDK tools or maintain their local SQLite sessions. Use the native
A2A `SendMessage` / `SendStreamingMessage` submission path and an authorized
worker workspace for execution. Use returned `contextId` values for follow-up
tasks; monitor completion through task reads or subscriptions. Worker model
credentials belong to the worker's execution configuration.

The old standalone `/chat`, `/chat/stream` and `/agents` demo endpoints are not
compatibility aliases. Calculator, canned weather, text-analysis and pretend
“remember fact” tools from those servers are removed. Existing `a2a_sessions.db`
files are left untouched but are not imported into native task contexts.
`SESSIONS_DB_PATH` no longer configures the API. The remaining Python runner
is a legacy server entry point, not the native development startup command.

### Workspace binding for session access

`POST /v1/agent/workspaces/{workspace_id}/session-access` now runs in Rust.
It returns only `id` and `path` after verifying the caller, `sessions:write`
permission and the workspace's recorded tenant ownership. Even an administrator
cannot use a foreign tenant's workspace through this route. Missing records
return 404, ownership or policy denial returns 403, and unavailable storage or
an unusable path returns 503. Successful bindings are request-scoped and marked
`Cache-Control: no-store`; they are not reusable authorization tokens. Session
operations must still check the requested session's workspace association.
The Python endpoint is removed.

### Hosted execution cutover

The standalone `python -m a2a_server.hosted_worker` pool and its private Docker
sandbox wrapper have been removed. Queued tasks use registered Rust workers
and the claim/lease/completion protocol described in
[worker execution](../docs/rust-worker-execution.md). The interactive local-agent
supervisor above does not drain the task queue. End-to-end native worker
authentication and execution still need deployment verification.

`SANDBOX_ENABLED`, `SANDBOX_IMAGE`, `SANDBOX_MEMORY_LIMIT`, `SANDBOX_CPU_LIMIT`,
`SANDBOX_TIMEOUT` and `SANDBOX_NETWORK` no longer configure API execution; the
Helm `sandbox` values have been removed. Configure isolation in the native
worker deployment. No equivalent Docker isolation is implicitly enabled by
this retirement. Stop any separately launched legacy worker process before
starting native workers; removing its source does not terminate running copies.

Existing task runs, leases and `hosted_workers` rows are retained. This change
does not replay or adopt abandoned runs, or translate legacy hosted-pool
capacity into registered-worker capacity. Administrative hosted-pool summaries
remain historical data and are not a measure of native worker availability.

### GitHub webhook cutover

The Python GitHub webhook router and its installation-wide scanner are removed.
`POST /v1/webhooks/github` uses native signature verification and durable intake.
Configure `CODETETHER_GITHUB_WEBHOOK_FILE` for explicit repository enrollment
and `CODETETHER_GITHUB_WORKER_FILE` for workflow polling and signing. Intake
acknowledgement means the request was recorded, not that execution completed.
The incoming webhook cannot choose an unconfigured tenant, workspace or worker.

In addition to mentions and requested-change reviews, completed/requested-action
`check_run`, `check_suite` and `workflow_run` events can enter PR fix intake for
`failure`, `cancelled`, `timed_out`, `startup_failure` or `action_required`.
CodeTether's own checks and self-authored events are ignored to avoid loops.
A check must identify exactly one PR and a positive check/run ID; ambiguous
multi-PR checks are ignored rather than selecting an arbitrary branch. Log
excerpts are bounded diagnostic input, not authority. Current repository and
PR state are checked by the existing workflow before execution.

Installation-scope events no longer return the Python welcome/guidance body.
They do not enroll repositories or dispatch existing open items. The removed
installation scanner is not replaced with a fleet-wide automatic scan; native
polling processes explicitly enrolled durable work. Existing Python helper
modules needed by the remaining Forgejo integration are retained temporarily.

### GitHub execution helper retirement

The unused Python GitHub dispatch, clone/build, completion, review/merge,
Checks and comment-publication chain has been removed, including its App
private-key client and secret cache. Configure native GitHub intake, workflow
polling and Vault Transit credentials as described above. Old task metadata
alone does not enroll a task into a native workflow; existing task and
publication records are not deleted or automatically replayed by this cleanup.

The six Python modules still under `a2a_server/github_app/` are compatibility
helpers for the remaining Forgejo implementation: package marker, mention
detection, routing settings, worker selection, workspace-ID hashing and review
verdict parsing. They do not start a GitHub workflow. The last two functions
retain their prior behavior; their surrounding GitHub execution code is gone.

### Forgejo workflow controls

`POST /v1/webhooks/forgejo/agent-control` applies signed `cancel` and `retry`
requests directly to the native workflow journal. Configure
`CODETETHER_FORGEJO_WEBHOOK_FILE` for the signing secret and repository
bindings, and `CODETETHER_FORGEJO_PUBLICATION_FILE` for the service credential
and `issue_repositories`. Tenant, repository, workspace, worker and model must
match in both configurations. Per-task Temporal destinations are no longer
used by this endpoint.

The route resolves the signed remote task ID through stored creation receipts.
A match in more than one enrolled repository is a conflict, since numeric IDs
are not globally unique. The configured service identity must pass tenant,
automation, task and workspace authorization; incoming bearer credentials and
`requested_by` do not select the executing identity.

Signature verification requires the exact path and POST, caps the body at
16 KiB, and allows a ±300-second timestamp tolerance. Task IDs and timestamps
must be positive signed-64-bit-range JSON integers. Request IDs are bounded to
255 ASCII letters, digits, hyphens, underscores or periods, excluding `.` and
`..`; missing IDs derive from the signed body digest. Ambiguous signature
headers and duplicate JSON keys are rejected.

Migration 161 stores each accepted request with its native workflow event in
one transaction. Exact replays do not apply the control again, even after a
retry starts a new attempt. Conflicting reuse of a request ID returns 409.
Authorization failures return 403, and unavailable or uncertain commits return
503. Retain the exact signed request when retrying within its validity window.
A 200 response acknowledges control admission, not worker termination: running
work still needs a worker cancellation acknowledgement.

The older `temporal::Client` and `postgres::forgejo_controls` modules remain as
legacy compatibility code, but this HTTP endpoint no longer dispatches through
them.

### Forgejo issue mention parsing

`forgejo::issue_event::verify` authenticates and normalizes `issue`/`issues`
opening events and `issue_comment`/`pull_request_comment` creation or edits.
An edit qualifies only when the previous text did not already address the bot.
Configured aliases and the Forgejo bot login suppress self-authored events;
human comments on bot-authored issues remain eligible. The parser reuses the
native mention and explicit-work intent rules. Issue/comment IDs are validated
as positive integers, and repository identity must be a full owner/name pair.

The authenticated context contains issue, comment, actor, body and actionability
fields, with no raw repository object or credentials. API destinations and tenant
routing must still come from trusted configuration. This parser is not yet
connected to durable issue intake or its workflow worker: those Python paths
remain until the Rust replacements can consume the event end to end. PR review
and signed control routes already use their native handlers.

`postgres::forgejo_issue_inbox::accept` now persists native issue receipts using
migration `148_forgejo_issue_inbox`. It locks the configured tenant workspace,
rechecks authorization and pause controls before commit, and pins worker/model
routing. Logical comment identity deduplicates repository/system hook fan-out
including the two supported comment event names. Issue-open events use a
separate body identity. Repeated logical identity with changed context or routing
returns a conflict without modifying the original receipt. The raw signed-body
digest is retained for provenance, not used as the logical deduplication key.

The native issue queue is separate from `forgejo_webhook_inbox`, so admitting an
event cannot silently invoke the old Python dispatcher. The runtime admission
method verifies the configured service subject and tenant and requires workspace
write/automation authority. The signed public webhook route admits these
receipts, and the configured issue consumer handles remote task creation.

`forgejo::task_creation::Client` implements the existing repository agent-task
creation endpoint (`POST /api/v1/repos/{owner}/{repo}/agent/tasks`). The caller
supplies an explicit local Forgejo frontend/TLS gateway, credentials and a
persisted idempotency key. Creation supports fix, review and review-remediation
operations, bounded prompts, issue/PR IDs and an optional commit SHA. Metadata
is limited to source, actor attribution and comment ID; arbitrary credential
maps are not accepted. Authorization runs immediately before each send.

Only a valid 200/201 receipt with a positive task ID and HTTP(S) display URL is
accepted. Failed or malformed responses remain outcome-unknown and are never
automatically retried. Retry must use the same persisted payload and key. The
returned display URL is not used as a network destination. This transport still
needs durable handoff and workflow orchestration wiring before replacing the
remaining Python issue dispatcher.

`postgres::forgejo_task_creation::deliver` persists the creation request under
migration `149_forgejo_task_creation` before sending it to Forgejo. It requires
an admitted actionable issue context, matching issue/comment/actor identifiers,
and the original workspace/worker/model binding. The caller must provide the
request from an authorized, frozen requirements/checkout plan and revalidate
workspace authority in its authorization callback. Pause controls are checked
before admission and immediately before sending.

The transaction stores the exact payload, destination and idempotency key;
changed retry input conflicts. A key cannot be shared by different receipts at
the same configured gateway/repository. Dispatch locks the receipt through the
HTTP request and result commit. Unknown outcomes leave the original intent
pending; accepted receipts replay locally only after fresh authority checks.
This stores a remote task ID, not proof of execution. Native workflow admission
and queue-consumer wiring remain incomplete.

`forgejo::issue_plan::Client` resolves issue requirements and checkout inputs via
read-only requests to a configured Forgejo frontend. It validates the repository
identity and clone URL against an operator-supplied HTTPS repository, checks
issue identity/state, and retains the full bounded title/body. For issue work it
reuses `codetether/issue-N` when present, otherwise resolves the default branch.
Both paths pin a validated commit SHA. For PR work it validates the head/base
repository, refuses forks or closed/merged PRs, and pins the head and base branch.
Every read has authorization checks before and after it.

Persist this plan before remote task creation, then recheck the pinned head at
execution time. The planner does not mutate branches or start work. Related-PR
selection is now integrated: the selected PR is fetched again and its repository,
family match, branch and head are validated before adoption.

`postgres::forgejo_issue_plans::resolve` freezes the first authorized plan in
`forgejo_issue_plans` (migration 150), under the admitted delivery's tenant and
repository. It holds the intake row lock while resolving, rechecks workspace
binding and authorization, and stores the plan only after successful reads.
Retries validate and reuse that plan without refetching branch heads or issue
requirements. A changed gateway or configured clone URL is a conflict.

Native task creation now requires this saved plan and checks its issue, PR,
commit and gateway against the creation request. Missing plans or changed heads
cannot create remote work. Workspace reassignment revokes access to saved plans
and accepted task receipts. Native post-creation workflow execution remains
to be connected.

`forgejo::issue_prompt::build` constructs worker instructions deterministically
from the saved plan and admitted request text. It retains issue requirements,
validation and publication instructions and includes the pinned checkout commit.
Invalid plans and oversized combined prompts are rejected rather than silently
truncated. The first task-creation admission requires this exact prompt. Once a
creation payload is admitted, retries use that immutable payload, allowing old
pending requests to survive later prompt-template changes. The persisted plan
and creation metadata checks still apply to every retry.

`forgejo::related_pr::Client` provides read-only related-PR discovery for the
remaining issue-planning migration. It preserves defect-family matching by
stripping `Fix #N:` and log prefixes, ignoring numeric scores and log-field noise,
and requiring four matching identity words (up to eight). It considers only
`codetether/issue-N` branches, chooses the lowest matching PR number, and gives
an existing PR for the exact issue precedence. Generic titles cause no API read.

Listing uses the configured Forgejo destination with authorization before and
after every page. Failed, malformed or incomplete listing is an error; reaching
the 20-page bound never returns a partial winner. The result is a candidate,
not execution authority: the planner performs fresh repository/fork, state,
family, branch and head validation before persisting a selected PR. A changed
head is a conflict instead of an invitation to adopt newer work silently.

Saved plans now distinguish the triggering `number` from the target
`pull_request`; optional `related_issue` identifies the issue whose automation
branch is being reused. Existing stored plans without that field remain valid.
Related-work prompts preserve the triggering issue's requirements, explicitly
reuse the selected PR/branch and request `Refs #<triggering issue>` in commits.
Both the triggering issue and selected PR honor the automation pause setting.
`FORGEJO_RELATED_PR_REUSE=0` (also `false`, `no`, `off`) disables discovery for new
plans; already frozen plans are not silently rewritten by that setting.

The native issue stages have authenticated runtime entry points:
`accept_forgejo_issue`, `resolve_forgejo_issue`, and
`create_forgejo_issue_task`. Callers supply operator-configured repository routing
and gateway credentials plus the service authentication request. Each operation
pins the service subject and tenant, then rechecks identity, workspace ownership,
`automation:write`, `tasks:write`, and workspace write access at the persistence
and network boundaries. Saved plans and accepted creation receipts still require
current authorization. The claims used for subject validation are the same
verified snapshot used by OPA, avoiding a second authentication with a potentially
different principal within one check.

These entry points connect the durable stages to runtime authorization and the
configured background consumer. Native workflow execution remains pending.

`Runtime::dispatch_forgejo_issue` performs one recoverable handoff from an
accepted issue receipt through saved planning and remote task creation. Callers
provide the receipt key and trusted integration binding, not a prompt or remote
task ID. New requests use a deterministic SHA-256 key over the JSON-encoded tenant,
repository, and receipt key. Previously admitted requests reuse their saved
payload, including their original prompt template and idempotency key. A lost or
failed response leaves the request pending; a later call repeats the exact
payload after rechecking authorization. Accepted replay is local and still
reauthorizes. The background consumer uses this single-attempt dispatcher.

`Runtime::consume_forgejo_issue` processes at most one due receipt for a trusted
integration binding. It excludes non-actionable receipts and successfully created
tasks, matches the saved workspace/worker/model, and holds a dedicated PostgreSQL
session advisory lock across dispatch. Competing consumers return `Busy`. Before
an attempt it persists an exponential retry delay (5 seconds initially, capped
at 5 minutes), so a crash releases the lock without immediately retrying. The
attempt result distinguishes idle, busy, created, and failed; failures do not
silently discard the receipt. Database time determines eligibility. Migration
151 adds the attempt counter, due time, and lookup index. The Forgejo background
worker calls this bounded consumer using the configuration below.

Issue consumption is now wired into the runtime-owned Forgejo background worker.
Add `issue_repositories` to the file named by
`CODETETHER_FORGEJO_PUBLICATION_FILE`:

```json
{
  "address": "127.0.0.1:3000",
  "forgejo_token_file": "/run/secrets/forgejo-token",
  "service_token_file": "/run/secrets/codetether-service-token",
  "interval_seconds": 5,
  "bindings": [],
  "issue_repositories": [
    {
      "tenant_id": "your-tenant",
      "workspace_id": "your-workspace",
      "repository": "owner/repo",
      "worker": "your-worker",
      "model": "provider:model",
      "clone_url": "https://forgejo.example/owner/repo.git"
    }
  ]
}
```

The address is an operator-configured loopback Forgejo frontend or TLS gateway;
the HTTPS clone URL must identify the same repository. Each configured repository
gets one due-receipt attempt per worker cycle. Duplicate issue repository entries
are rejected. The worker reloads token files between cycles, pins its initial
service subject, reauthorizes every attempt, and stops if credentials are rejected
or the subject changes. Transient dispatch failures retain durable backoff.
Issue entries may share this worker with publication/review jobs. Native
post-creation workflow execution remains unfinished.


The native `POST /v1/webhooks/forgejo` route now accepts signed `issues`/`issue`
opened events and `issue_comment`/`pull_request_comment` created or newly mentioned
edited events, in addition to the existing PR review events. Issue normalization
uses `FORGEJO_BOT_USERNAME` (default `codetether`), `CODETETHER_BOT_ALIASES`, and the
standard bot aliases. Self-authored events and messages without a mention are
ignored. The route verifies the exact body signature before parsing or intake.

`CODETETHER_FORGEJO_WEBHOOK_FILE` supplies the signing-secret file, service-token
file, and repository/workspace/worker/model bindings. Those bindings should match
`issue_repositories` in the publication configuration for automatic consumption.
Incoming bearer tokens and payload routing fields do not select service identity
or workspace. A successful response reports `queued` or `duplicate`; it confirms
durable intake, not workflow completion. Invalid signatures return 401,
unregistered repositories or denied service authorization return 403, and changed
immutable bindings return 409. The Python issue path remains until native
post-creation execution replaces its workflow.

`forgejo::workflow` now defines deterministic native workflow decisions for
prepare, code, triage, review publication, up to two fixes across three review
rounds, and standalone review remediation. It separates dispatch, terminal
observation, review publication, cancellation, and finalization acknowledgements.
Stale terminal task IDs and out-of-order events leave the state unchanged.
Retry starts a fresh attempt only after finalization; completed workflows cannot
be retried. Cancellation during an admitted dispatch waits for its task ID before
requesting cancellation, avoiding an untracked running task.

This module performs no I/O and is not yet the durable workflow runner. The
runner now has the journal described below, but still needs activity dispatch,
deadline scheduling, and control-signal wiring. In particular, the
runner must schedule the seven-day stage/retry windows; the state machine only
accepts their explicit expiry events. The Python workflow remains active until
that execution path is replaced.

Migration 152 adds a versioned workflow journal and ordered event receipts.
`Runtime::advance_forgejo_issue_workflow` initializes or recovers a confirmed
issue task's workflow and optionally appends one trusted event. It verifies the
current tenant/workspace binding, pins the remote task, locks the journal row,
and requires the expected revision. An exact event-ID/payload/revision replay
returns the current state without appending; reused IDs with different payloads,
stale new events, and invalid transitions are rejected. History contains task
identifiers and decisions, not prompts or credentials. The next phase is derived
by replaying the committed history, including pending cancellation and retry.

The current journal bounds replay to 10,000 events and fails closed beyond that
limit; archival/checkpoint support remains to be implemented. It currently
initializes issue-created fix workflows. Stage execution, effect receipts,
deadlines, remediation admission, and automatic advancement still need wiring.
Callers of the runtime method must authenticate the event source independently;
workspace authorization alone does not establish a task-terminal event's origin.

`Runtime::prepare_forgejo_issue` now admits a `clone_repo` task and its queued
run from a confirmed issue creation and saved checkout plan. Admission locks the
tenant, checks workspace authorization, pause controls, cleanup state, and the
FinOps guard, and rejects competing active work in the workspace or source issue.
The task/run inserts and workflow `Dispatched` event commit together. A replay
while preparation is waiting returns the same task/run identifiers. A failed
authorization check rolls all three writes back. Metadata carries the configured
worker/model, saved clone URL/branch/head, target work branch, and native receipt.

Preparation admission and terminal-state observation are now scheduled by the
configured background worker. Actual checkout execution depends on a connected
worker, and subsequent workflow stages remain unfinished. There is no automatic
post-clone build embedded in this task; workflow advancement owns the next stage.

`Runtime::observe_forgejo_preparation` advances a waiting preparation stage from
its stored task and run. It verifies tenant/workspace/repository/receipt/attempt
ownership and the remote task association, then requires matching terminal task
and run statuses before committing a terminal workflow event. Pending work does
not advance. Changed provenance and partially updated terminal state are rejected;
repeated observations after advancement do not append another event. For a stage
already awaiting cancellation, a confirmed terminal task/run acknowledges that
cancellation. The observer does not itself request cancellation or schedule a
subsequent stage.

The configured Forgejo worker now runs `tick_forgejo_issue_workflows` after issue
consumption. It scans up to 32 confirmed receipts per cycle with a key cursor,
wrapping after the last page. Each receipt is independently reauthorized. The
saved phase determines whether to admit a preparation task or observe its
completion; other phases are currently left for later stage implementations.
One deferred receipt does not prevent processing later receipts on the page.
Authorization rejection halts the worker. Repeated scans recover the same
preparation task and do not duplicate terminal events. Worker execution still
uses the normal queued-task delivery path; no clone process runs in the API.

`Runtime::code_forgejo_issue` now admits the build stage after preparation. It
requires the parent task and run to be completed and checks their saved receipt,
attempt, repository, clone URL/branch, work branch, and head against the immutable
plan. The build task uses the persisted remote-creation prompt exactly, records
the preparation task as its parent, and shares the preparation admission's
budget, pause, cleanup, and active-work guards. Task, run, and workflow dispatch
event commit atomically; repeated admission while waiting returns the same IDs.

Code-stage scheduling, completion observation, and persisted triage prompt
enrichment are connected below. The current
code-admission method does not fetch fresh issue text or branch heads.

The background workflow scheduler now admits code tasks and observes their
completion as well as preparation. `Runtime::observe_forgejo_code` checks the
same task/run ownership and terminal-state invariants as preparation, plus the
saved preparation-parent link. Successful code completion advances the durable
state to issue triage or PR review as appropriate; neither of those later
activities is executable by this scheduler yet. The report distinguishes
preparation admissions, code admissions, and completed-stage observations.

`forgejo::triage` provides native verdict parsing, similar-open-work discovery,
and triage prompt construction. It recognizes the last supported verdict line,
falls back to `proceed` for missing/malformed duplicate targets, bounds result
size, and limits not-needed reasons to 300 characters. Duplicate targets must be
positive signed-64-bit issue numbers. These parsed decisions are not authority
to close an issue; fresh target validation and authorized publication remain
required.

Discovery queries an explicitly configured loopback Forgejo gateway, rechecks
authorization before each request, and examines up to four pages of 50 PRs and
four pages of 50 issues. It excludes the source issue, ranks title-token overlap
with numeric tie breaking, deduplicates issue numbers, and returns at most 15
suggestions. HTTP/malformed-data failures are distinct from an empty result.
This evidence is bounded, not an exhaustive repository inventory. Prompt
construction retains the existing `CODETETHER_TRIAGE` verdict contract.
Code-prompt integration is described below; durable issue-closing effects remain pending.

Migration 153 stores a triage-context snapshot for each confirmed issue receipt.
Before scheduling code, the workflow worker freezes suggestions from the saved
issue title and the configured Forgejo gateway. Non-PR code tasks prepend this
saved context to the unchanged remote-creation prompt. Retries reuse the prefix
without querying moving repository state. PR-targeted work does not need triage
enrichment. A provider discovery failure records an unavailable/empty prefix,
retaining the legacy base-prompt fallback; authorization failures never take that
fallback. Changed gateways or configured clone URLs are rejected.

This connects triage instructions to code execution. Parsing the resulting
verdict and performing durable, authorized issue-closing effects remain pending.

### Shared review scheduling for native issue workflows

The native issue scheduler selects shared reviews from the publication file's
existing `review_repositories` and `review_owners` entries. Entries must match
the issue job's tenant and repository; explicit owners additionally match the
resolved PR number. The review workspace may differ from the issue workspace.
Both require authorization for the configured service identity. With no matching
entry, the scheduler admits a direct review task. Overlapping matching routes
are rejected.

The independent owner worker creates and runs shared reviews. Issue workflows
wait for that owner, then attach to its saved PR head and attempt. Subsequent
scheduler ticks observe the owner's published decision, consume the review and
status receipts, and advance the workflow. The saved association remains in use
if admission routing later changes. Approved reviews can reach final status and
completion-comment delivery through this scheduler.

Cancellation supports unclaimed chunks and already-finished owners whose child
runs are all terminal. It does not claim to terminate a running worker.
Active-worker cancellation remains a migration gap.

Confirmed native review targets also populate `forgejo_published_pr` (number
and URL) on their completed code/fix source task. This makes the writer visible
to recovery and merge discovery without changing its pinned input head.
Replaying target resolution restores a missing projection and preserves
existing publication flags; conflicting PR identities are rejected.

Shared-owner fix dispatch now attaches to the recovery task recorded by the
independent recovery worker for that exact owner attempt. It waits if no task
has been admitted and rejects a different native request, PR/head, tenant or
writer workspace. Attachment adds a workflow event without modifying the
recovery task.

Attached recovery completion is now observed by the scheduler. A task marked
completed needs a matching terminal run and durable recovery receipt before
advancing. Verified new-head/validation outcomes proceed to review dispatch;
no-progress outcomes fail the fix stage. Successful recovery now attaches the
next review from its durable outcome, with a fresh exact-head check. A
validation-only result must wait for the next attempt of the same reviewer;
a new-head result selects the reviewer for that head. Finalization follows the
recorded recovery chain back to the original workflow task. Repeated recovery
cycles still need end-to-end validation.

Terminal publication now supports attached recovery tasks as well. It validates
the recorded attachment and original writer provenance, publishes the recovery
task ID, and preserves the shared tasks. A failed workflow enters its retry
window after both status and completion-comment delivery are confirmed.

Workflow cancellation now cancels unclaimed queued recovery tasks and their
runs atomically with the workflow event. It waits while a run is leased or
running, and can acknowledge already-terminal task/run pairs without changing
their results. Active worker termination remains unfinished.

Pausing a PR or source issue blocks new recovery attachment. Existing recovery
work can still be observed or cancelled while paused; its authorization and
binding checks remain in force.

Author-directed remediation now has durable, tenant-scoped intake. Exact retries
reuse the accepted request; changed requests under the same repository/head key
are rejected. Records start as `pending_verification` and create no execution
work. The runtime rechecks service identity and workspace authorization before
commit. Independent PR/head, Forgejo signer and agent HMAC checks can record
`author_verified` evidence for the exact accepted request. Each verification
uses the current key and current authorization. Stored evidence is historical,
not dispatch permission. Verification also requires the repository/PR conversation
ID emitted by the current review producer. Finding IDs and counts are validated
as request data. Remote task creation persists its exact payload and key before
POST, repeats fresh verification, and reuses confirmed receipts. Unknown
outcomes retain the same retry intent. Native admission now queues an author-session
build run and records its dispatch in the shared workflow journal atomically.
Observation now verifies the admitted task/run and saved session claims before
advancing to finalization; cancellation can stop an unclaimed queued run.
Stage and retry deadlines use committed journal timestamps and the database clock.
Finalization reuses durable status/comment receipts and reconciles uncertain
writes before completing the workflow. The background worker now schedules
enrolled remediation requests. Authenticated intake is available at
`POST /v1/agent/forgejo/review-remediations`.

Remediation scheduling can be enrolled in `CODETETHER_FORGEJO_PUBLICATION_FILE`:

```json
{
  "address": "127.0.0.1:3000",
  "forgejo_token_file": "/run/secrets/forgejo-token",
  "service_token_file": "/run/secrets/codetether-service-token",
  "interval_seconds": 15,
  "bindings": [],
  "remediation_repositories": [{
    "tenant_id": "tenant",
    "workspace_id": "workspace",
    "repository": "owner/repo",
    "worker": "signed-author-agent-id",
    "model": "provider:model",
    "provenance_key_id": "author-key",
    "provenance_secret_file": "/run/secrets/author-provenance-key"
  }]
}
```

The gateway must be loopback and configured for the intended Forgejo instance.
The author worker and key must match the signed commit provenance. Write the
provenance key file with exactly the signing secret's bytes, without adding a
newline. Credentials and key contents reload each cycle; enrollment changes
require restarting the worker.

Signed cancel/retry controls also support remediation tasks. Enroll the same
repository, tenant, workspace, worker and model in the webhook configuration
(`CODETETHER_FORGEJO_WEBHOOK_FILE`); only matching routes are eligible. The
existing control signature and replay protection apply to both workflow types.
A retry queues a new author-session attempt only after fresh provenance checks.


Remediation intake requires a tenant-bearing credential accepted by the native
identity verifier and workspace write authorization. The legacy optional
`A2A_AUTH_TOKENS` ingest bypass is not used. Repository and target agent must match
an enrolled route in that tenant; request fields cannot choose a gateway or key.
The response retains `id`, `forgejo_task_id`, `workflow_id` and `html_url`.
`workflow_id` keeps the `forgejo-agent-task-N` format for existing producers but
identifies native journal orchestration; it no longer implies Temporal.
If a submission returns 503 after an uncertain remote result, retry the identical
request. Its stored creation intent is also reconciled by the background worker.

Workers receive pending cancellation IDs in `GET /v1/worker/runs` and successful
extended heartbeat responses. After stopping execution, a worker can acknowledge
at `POST /v1/worker/tasks/cancellation-ack`, including after lease expiry. This
requires the exact recorded request ID and run generation. See the
[worker cancellation contract](../docs/worker-cancellation.md). Agent-side
consumption and execution termination are still pending integration.

`codetether-migrate --enable-rls` explicitly applies the retained legacy RLS
policy after numbered migrations, with an atomic enablement transaction and
the shared schema lock. It can be combined with `--json`. See
[the RLS operations guide](../docs/operations/rls.md) for semantics and failure
handling. Normal migrations do not implicitly enable this legacy policy.

The native `codetether-forgejo-read` harvester command performs fresh
Kubernetes/Vault authentication and repository-scoped read-only Forgejo calls.
It uses explicitly configured loopback TLS gateways, not third-party Rust
libraries. The [harvester guide](../scripts/harvester/README.md#native-read-only-replacement)
documents the shared `forgejo-cli` entrypoint, chart gateway configuration and response limits.

`codetether-keycloak-redirects` replaces the Python development redirect updater.
It previews additive UI callback/origin changes, applies them with `--apply`,
and verifies the resulting client configuration using an operator-supplied
short-lived token file. See [Keycloak login redirect administration](../docs/operations/keycloak-redirects.md).
