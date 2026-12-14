# Pandaemon

**Product and engineering specification · Draft 0.1 · 13 December 2026**

Pandaemon builds things through a sequence of cards. Sera can put a feature on a board, leave, and come back to see what shipped, what failed, what needs her input and why. Every delivered result has an address, a history and a conversation she can reopen.

**First release goal** — Marten builds just enough of Pandaemon for Pandaemon to take over its own development. Before handover, Pandaemon must survive deploying a broken version of itself, unattended.

This draft records the agreed product direction. The release protocol, storage layout, example schemas, thresholds and sequencing below are proposed implementation defaults. Tests describe what a build must demonstrate. They do not report results from a running system.

## 1. The handover test

Give Pandaemon one real change to itself, such as adding a count of blocked descendants to a board. Start from a feature card on the built-in **Pandaemon** project.

1. A planning card creates the work graph. A specification and independent review settle what counts as blocked. Deliberately request one revision. Implementation must wait for the approved revision.
2. An implementation agent works in its own worktree. Interrupt it after it writes a file. Restart the service, recover that work and finish the card. A stale worker must be unable to publish.
3. A separate integration card combines the approved work. Verification checks the exact combined revision. A release card submits that build to the local supervisor.
4. Exercise a deliberately broken build first. The previous release must recover without help from Marten, Sera, the SwiftUI app or a functioning API in the broken build. The board must show the failure and link to diagnostics.
5. Deploy the working build. Open the same board in the Mac app, see the new count, and ask the closed implementation card why a particular descendant counted. Its answer must point back to the reviewed definition and the verification evidence.
6. Quit the app. Confirm that a second runnable card still progresses. Log out and back in. Confirm automatic startup, preservation of pauses and recovery of the right release.

Marten can hand over once this loop and the failure cases in section 2 pass. Keep a working installer and recovery CLI outside the checkout being developed.

## 2. Safe deployment and automatic recovery

### Who owns what

| Component | Responsibility |
| --- | --- |
| macOS installer | Install and register the per-user LaunchAgent by default, create its directories and check that the job actually starts. Report disabled or denied registration in the installer. |
| `launchd` | Start a small, stable supervisor at login and keep it running in the user's session. |
| Supervisor | Select releases, start and reap the server, enforce one active writer, probe health, revert a failed trial and keep a recovery journal. |
| Versioned server | Own cards, scheduling and the API. Cooperate with draining, startup checks and recovery of interrupted work. |
| Mac app and `panda` | Inspect health and deployments. A local recovery command must reach the supervisor or its state even if the server API is down. |

Closing the app has no effect on the job. Logout ends the per-user session. The next login restarts it. There is no requirement to run before login. Keep the supervisor binary, registration and release journal outside both the live worktree and the versioned server releases. Normal server deploys leave them alone. Upgrade the supervisor separately through the installer.

**Illustrative installer output.** Install `~/Library/LaunchAgents/local.pandaemon.supervisor.plist` by default. Render the absolute executable path for the installing user, including any spaces. A plist does not need a shell wrapper. The example path belongs to a hypothetical account.

```xml
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>local.pandaemon.supervisor</string>
  <key>ProgramArguments</key>
  <array>
    <string>/Users/example/Library/Application Support/Pandaemon/bin/panda-supervisor</string>
  </array>
  <key>KeepAlive</key>
  <true/>
</dict>
</plist>
```

### Release protocol

Maintain immutable release directories keyed by build digest. The supervisor owns a small, atomically replaced and durably flushed record containing the confirmed release, retained fallback, pending trial, phase, activation generation and rejected digests. Write intent before changing ownership. Serialize deployment attempts. A second request with the same deployment ID returns its existing result. The supervisor alone decides when a trial has passed.

Proposed CLI operations are `panda deploy` for a staged build, `panda status` for the active release and trial, and `panda rollback` to request the compatible fallback. Use the same supervised path for manual and card-initiated deploys. The installer keeps a local recovery command independent of the app, server API and project checkout. Provide a separate, explicit way to disable or uninstall the login job.

1. **Stage.** Finish building outside the active directory. Verify the digest, executable, configuration and supported storage and client versions. Keep the running release intact. Record the release card and exact source revision.
2. **Rehearse.** Run the candidate on an isolated copy of state with a private listener, disposable paths and fake provider and worker endpoints. Exercise migration, a board read, a card edit, a dependency waking a test job, a tool result and a transcript write. Give the rehearsal no live credentials or production write paths. It cannot dispatch real work, acquire production leases, push Git changes or notify users. A failed rehearsal leaves the old server serving traffic.
3. **Drain.** Stop admitting new work and edits. Persist completed responses, pause at safe tool boundaries and account for every running operation. Defer the deploy if an operation cannot be safely drained or handed off. The deployment request itself returns a durable receipt before draining so it cannot wait on its own shutdown.
4. **Prepare recovery.** Quiesce writers and capture a consistent SQLite backup, configuration and corresponding transcript positions. Use SQLite’s backup facility so committed WAL contents are included. Check free space and readability. Keep the old release and recovery data. Close the old server and confirm that its writer lock is free.
5. **Try the new release.** Persist the pending state before launch. Start the candidate under a fresh generation with normal writes and dispatch gated. Run the rehearsed, bounded migration if required. Check the build identity, real board reads, scheduler progress on a synthetic job, local worker handshake and continued responsiveness. External model outages must not fail local readiness.
6. **Admit work.** After readiness, durably record the live trial before enabling writes. Fence older generations. Watch the server under normal load. Proposed starting values are 30 seconds to readiness after preparation, a 5-minute live trial and a 5-second local probe interval. Promote only after the trial succeeds. Retain the preceding build.
7. **Recover.** On a failed launch, early exit, startup deadline or three consecutive missed local probes during trial, disable dispatch, stop the candidate and confirm exclusive ownership before starting the confirmed release. Mark the digest failed. Save logs and the reason outside the candidate. The recovered server imports the result onto the release card exactly once.

On a supervisor restart, reconcile any orphaned server and read the durable record first. An unconfirmed trial defaults to recovery. Never launch a second scheduler while the previous owner may still be writing. A failed digest requires an explicit retry or a different build. Restart an isolated crash of a confirmed release. If it enters a crash loop, try the compatible retained fallback once. Proposed crash-loop threshold is three unexpected exits in five minutes. Planned restarts and logout do not count. If both fail, stop dispatch, retain diagnostics and expose local repair controls with bounded restart backoff.

### Roll back the executable without losing work

An old snapshot cannot safely replace the live database after a new build accepts edits. Keep automatic updates backward compatible with the actual fallback across SQLite, configuration, transcript events, operation records, tools and client protocols. Test the old executable against a migrated copy **after** representative new writes. Preserve unfamiliar fields. Reject updates that the fallback cannot safely operate on. Use additive changes first and retire old representations only after the fallback has moved forward.

During a failed migration before admission, restore the quiesced state if needed. After admission, reopen the **current** durable state with the compatible release. Preserve every acknowledged edit. When compatibility or ownership is uncertain, preserve the data and enter recovery mode. Never silently restore a stale backup. A release requiring an irreversible conversion needs a separate maintenance plan.

Keep a durable operation ID for each external action. On restart, ask the owning worker for its recorded result. When completion is ambiguous, mark the operation for reconciliation. A rollback cannot undo a Git push, a notification or a command already executed on a worker.

**Example.** Release A is confirmed. B starts successfully, accepts a change to card 42, then deadlocks. The supervisor must detect the stalled process even if it still answers a trivial health request. It stops B, fences its workers and starts A on the current database. Card 42 retains the user’s change. The release card shows B’s digest, the failed check and a link to the logs. The next login runs A.

### Required failure tests

| Inject this fault | Required observation |
| --- | --- |
| Candidate exits, hangs, or serves a healthy HTTP response with a dead scheduler | Confirmed server resumes automatically. The failed digest stays quarantined across another login. |
| Migration fails halfway, or disk space runs out staging a backup | The confirmed build can still open the original data. No live work was admitted to the failed build. |
| New build acknowledges an edit and then dies during trial | Recovered board contains the edit and its attribution. A previously paused board stays paused. |
| Supervisor dies at each transition, including just before promotion | On restart there is at most one writer and one scheduler. An unfinished trial cannot become confirmed by accident. |
| A worker finishes a command while the server is restarting | The original result is attached once or the outcome is explicitly unresolved. No blind rerun. |
| Previous client connects during the trial, then the server reverts | The client can reconnect, refresh the board and submit a valid edit. |
| Both releases fail, or a lock cannot be recovered | Bounded recovery attempts, persistent failure details and a working local status path. No endless alternation. |
| First installation has no fallback yet | Run isolated checks before accepting work. Preserve a failed install's diagnostics and allow installer repair. |

## 3. What the board means

A project is a root card. Every card can contain a board. Each non-root card has one parent. Cross-card dependencies form a separate directed graph that may cross subtrees. The board and recorded work products must suffice to explain the project without consulting a resident coordinator.

**A typical morning.** Sera opens Keruba, sees a networking feature with seven of twelve children finished and one blocked descendant, and drills into the blocked card. A breadcrumb takes her back. The project chat can help reprioritize the work, but dispatch continues when the chat ends.

| Column | Meaning |
| --- | --- |
| Ideas | Uncommitted. Never automatically start one, even to satisfy a dependency. Surface that conflict to the planner. |
| Backlog | Committed. Automatically pull eligible work without a separate approval step. Show missing inputs on waiting cards. |
| Ready | All prerequisites satisfied. Dispatch as soon as possible. |
| In progress | Execution has begun. Distinguish working, awaiting an operation, waiting for capacity and recovering. |
| Blocked | Progress needs intervention or an explicitly missing result. Show the reason, owner and affected cards. |
| Done | The card delivered its required outputs. Its verdict may be adverse. |

Render a Trello-like board at each level with stable card addresses, drag ordering and child counts. Surface blocking descendants even while siblings progress. Include a flat view, active runs and an assigned-to-me inbox across projects. Derive running, stalled, idle and paused status from recorded facts. An empty runnable queue with unresolved committed work is stalled once nothing is making progress. Scheduled retries and work still executing remain visible.

People and agents may create, reparent and edit cards, including their own requirements. Record actor, revision, reason when supplied, and the originating card or conversation. Use revision checks to catch concurrent edits. Hierarchy changes preserve IDs and explicit dependencies. Reject cycles, including waits on a subtree containing the waiter. A parent can be purely organizational. Its visible progress rolls up from its children and declared outputs.

Plan as far ahead as useful. A planning card delivers other cards and dependencies. Agents can commit prerequisites and unrelated bugs to the backlog directly. They normally file optional improvements and speculative features under Ideas. Those conventions belong in skills. A parent has no permanent polling agent.

## 4. What lets a card start

| Dependency | Satisfied when |
| --- | --- |
| Completion | The referenced card finishes its own assignment, regardless of favorable or adverse outcome. |
| Delivery | A named output on a card or containing group resolves to a published work product. |
| Subtree completion | The committed descendants in the specified branch are finished. Ideas do not hold the branch open. |

A published work product carries a stable ID and revision, type, creator, producing card, exact input revisions, recorded criteria and a payload or immutable reference. It may be text, JSON, a commit, a file set, a decision, a collection of cards or references to other products. A group may expose a named output by forwarding a child's delivery. Publishing the output, updating its provenance and waking dependents must survive interruption without losing or duplicating work.

**Example.** The design group promises `approved-specification`. Review of v1 delivers a completed negative review and creates revision work. No approval exists. Review of v2 publishes a reference to v2 plus its approval. Implementation may now consume that exact pair. A later v3 leaves the historical pair intact.

Resolve inputs when an attempt starts and record exactly what it consumed. Supply `work_product_consumers` for direct and transitive queries by revision. Skills decide when supersession warrants impact analysis, revision or reverification. The runtime keeps the links. There is no automatic project-wide reassessment.

Use an expiring claim with a generation for each attempt. Only the current holder can publish. Distinguish heartbeat from last observed progress. Recover expired attempts by checking workspace state, recent events and outstanding operation IDs. An expired worker cannot close a card or overwrite a replacement's result.

## 5. Card types, skills and work products

A card type is a Markdown skill with structured metadata. A work product type describes data, optionally with a schema. Install useful software development types with Pandaemon. Projects can define new types, extend existing types or compose an ad hoc card. The Rust scheduler has no built-in concept of a spec, a passing review, a merge or a proof.

Skills declare a model tier, inputs, expected outputs, instructions and follow-up guidance. Named blocks may be appended, prepended, replaced, removed or inserted before or after another block. Shared fragments and sections from other skills can be included. Make the final resolved Markdown and the origin of every section inspectable. Detect inheritance loops, duplicate IDs, missing references and ambiguous edits before dispatch.

A proposed Keruba override of the shipped specification skill follows.

```markdown
---
extends: system/specification
tier: review
remove: [rollout]
---

## Requirements {#requirements append}

- State the invariants that require proof.
- Call out architecture-specific assumptions.

## ABI behavior {#abi after=requirements}

{{ include keruba/linux-compatibility }}

## Checkpointing {#checkpoint append}

Keep proof obligations, rejected strategies and the diagnostic
that explains each rejection.
```

Here the base skill declares `requirements` and `checkpoint` and supplies a removable `rollout` section. The project can mark `abi` as an additional acceptance section. The example selects the profile shared by reviews and complex design.

Persist the resolved skill, marked criteria and version with each attempt. Deliveries record the precise criteria in force when produced. A reviewer receives those criteria even if the current template has changed. Live skill edits arrive as explicit updates with provenance. Reassessment under a later standard is separately requested work.

## 6. Conversations, people and authority

The project agent is the chat on the root card with a project management skill. It can help create cards, revise priorities and author project skills. Messages to a working or completed card start a **fork**. A conversation continues on its fork. Keep the original execution transcript pristine and leave its workspace read-only to the fork. A fork can inspect evidence, ask questions, research, file follow-ups and edit the card.

The only way to steer an assignment is to change its written state. Deliver the revision diff at the next safe turn. A completion against outdated requirements returns the relevant changes to the worker for reconciliation. Operational controls such as pause and cancel remain distinct. Questions after closure leave the accepted delivery intact. A requested change creates a revision or linked follow-up.

**Sera is an assignee.** A decision card explains the question, options, tradeoffs, recommendation, evidence and what waits on the answer. A physical task may instead ask her to connect a board, review a design or test a device. Assigning it creates an inbox entry and requests a phone notification. She can answer, discuss, defer or delegate. Her answer is an attributed delivery that wakes dependent work. A forked discussion alone does not count as her decision.

## 7. Runtime and tool surface

The central Rust server owns the board, claims, context, tools, provider calls and scheduling. A worker executes operations in its local environment. Start with one local worker behind the same interface as remote workers. Use SQLite for structured state and durable files for transcripts and attachments. The HTTP API provides revision checks and a resumable event stream shared by native clients and the CLI. Detect a missed event range and refresh the affected state.

**Execution identity.** Inject `panda` into each Bash environment, with the worktree as the default directory. Bind the invocation to a server-issued session for the current attempt and worker. Derive caller, card and permissions at the dispatcher. A caller-provided card ID alone confers no authority. Revoke the session when the attempt ends. Keep human CLI sessions distinct. The local shell isolation and credential transport design must be validated before running untrusted projects.

Native calls, generic dispatch, agent-backed tools and `panda` use one live registry and permission path. Support sequential calls, parallel calls, machine-readable output and pipelines. Give the human CLI access to board, chat, worker and deployment controls even when the SwiftUI app is unavailable. External executables may use any project language. A tool agent inherits scoped workspace access, produces one result and records its transcript under its invocation. It does not create board noise. A separately requested persistent deliverable gets a card.

| Surface | Contract |
| --- | --- |
| `project_remember` | Store an attributed, searchable fact or decision in Pandaemon, with revision history and source links. |
| `project_question` | Research memory and repository state, including the caller's selected worktree. Ask relevant cards if needed. Cite sources, distinguish uncommitted observations, and record reusable findings on a card, in memory or in the repository. |
| `research` | Accept a brief and effort description. Return a concise report with source links and unresolved issues. |
| `bash` and `panda` | Run worktree commands and compose all authorized tools. Expose worker, file and resource operations explicitly. |
| Browser and computer | Begin with Playwright MCP and the computer-use facility from Marten. |
| `tool_search` and `call_tool` | Permanent discovery and invocation against the live registry. Return names, descriptions and schemas. Validate generic arguments at dispatch. |
| `jev`, `decide` and `debate` | Offer direct judgment, evidence-assisted decisions and adversarial deliberation as described in section 9. |

Tool skills define a description, model tier, input and output schemas, allowed tools and a Markdown body. Advertise the public contract to callers. Load the implementation instructions only into the invoked agent. Projects can override these skills in the same way as card types. Repository documentation is searchable even when a project keeps little internal memory. An export-only memory branch is optional future work.

### Model routing

Route by centrally defined tier with project overrides. Agents cannot promote themselves. A role can call a scoped expert tool. Delay and retry transient provider failures with shared backoff. Expose persistent provider failures as actionable state. Do not silently switch to a chargeable route. Prefer a less expensive creator and stronger independent review where the task allows.

| Work | Initial profile | Preferred model and effort |
| --- | --- | --- |
| Research | `research` | GPT 6.1 Terra, medium or high |
| Implementation and bounded specs | `implementation` | GPT 6.1 Terra, xhigh |
| Reverse engineering and security work | `reverse-engineering` | DeepSeek V4.1 Flash, xhigh |
| Adversarial review and complex design | `review` | GPT 6.2 Sol, high or xhigh |
| Hardest reasoning | `expert` | GPT 6.3 Astra, medium through xhigh |

These are operator preferences. Keep them configurable. Use subscription access for OpenAI and configured keys for DeepSeek and Jev. Keep credentials out of prompts and persisted tool data. Jev is available through `jev` and `decide` only. It is never an agent tier.


## 8. Context and durable history

Keep one append-only `transcript.jsonl` per card outside its disposable worktree. Serialize appends. Store each observable message, tool request and result, including failures, with an event ID, sequence, timestamp, conversation, parent event or fork point, attempt and relevant operation ID. Keep large outputs, screenshots and attachments by durable reference. Record model configuration, usage, cache figures when reported, tool durations, context changes and checkpoint events. Exclude secrets. Recovery must detect a torn last record and reconcile incomplete operations. Exact historical execution replay is deferred.

**Preserve cached prefixes.** Freeze built-in and dynamic tool advertisements, system instructions and resolved skills when opening a context. Persist the snapshot and last announced versions. Compare the live interfaces at turn boundaries and append only meaningful deltas. Announce changed behavior or permissions where relevant. An internal tool implementation edit needs no new advertisement if the interface stays the same.

Generic discovery, dispatch and `panda` see the live registry immediately. Enforce live access on every call. A removed tool in a frozen prefix yields a clear unavailable result. Refresh the prefix at compaction. Initially advertise all eligible agent-authored tools and use a configurable MCP threshold of 12. Above it, leave the MCP set behind discovery. A fork starts from its own inherited snapshot and receives the cumulative relevant changes.

**Checkpointing and compaction are independent.**

- An agent or runtime can mark a meaningful episode boundary. Summarize the bounded range once, in the background where possible. Give the summarizer the current goal and recent work as context. Keep original event ranges, links and intermediate summaries accessible.
- Preserve decisions with attribution, confirmed facts, hypotheses, rejected approaches, work in progress, obligations, unverified claims and next actions. Apply the card skill's checkpoint guidance. Distinguish an agent inference from a user instruction.
- A compaction rebuilds the context from current authoritative state, pinned findings, the latest checkpoint, relevant episode summaries and a recent verbatim working set for **every** agent. Never split a tool request from its result. Avoid recursively flattening old summaries into new ones.
- Let agents inspect consumption, pin a finding with a reason, elide or restore an exchange, search by topic or event, checkpoint and compact voluntarily. Model-visible elision preserves a pointer to the original. Batch prefix changes where possible.
- Reserve space before overflow. Bound inline outputs on ingestion. If a checkpoint or summarizer fails, restore the essentials and a bounded recent tail with explicit references to omitted material. Keep all work recoverable.

**Regression test.** After successive compactions, a worker must be able to find Sera's decision to leave impact assessments to skills, distinguish her concern about that decision from an instruction to reverse it, and retrieve a small diagnostic buried among large tool outputs.

## 9. Judgment and review

Use Jev heavily for bounded judgments. Advertise `decide` as the preferred tool when further evidence could change the answer. Use `jev` for a single pass over explicit state, with optional images and one or more narrow questions. Expose the choices and available probability data. A clear winner among weak options can still be wrong.

`decide` can ask separately whether the evidence is sufficient and whether a proposed option fits. If evidence is missing or uncertain, a research agent examines relevant caller context, the worktree, memory or other cards. Reassess against new evidence. Return unresolved on ambiguity, lack of new evidence or the configured effort bound. Log sources and stop conditions. Only send relevant, permitted material to the external service.

Skills can supply additional questions for delivery checks, context retention, duplication, progress and memory conflicts. Keep routine judgments out of the executing agent's context. Record their usefulness and outcomes. A burst of messages or a low score alone cannot suspend a project.

### A contested completion

1. Evaluate each applicable criterion. Mechanical requirements such as a missing declared output can fail directly.
2. A proposed Jev block holds the transition for an independent LLM check. Give the verifier the criterion and source evidence. Let it form its own view before showing Jev's proposed verdict.
3. Dismissal releases that concern. Record it against the criterion and evidence revisions. Confirmation returns an actionable explanation to the worker. A verifier outage remains visibly pending with retry and escalation, never a fabricated verdict.
4. The worker can correct the issue or dispute it. A dispute runs `debate`. Its prosecutor challenges the proposition and its defense attorney supports it. Each has independent context, the same initial evidence and access to research.
5. Exchange arguments and rebuttals. Both agents may concede. After each round, independently record positions. Stop immediately on agreement. Default to eight rounds maximum, configurable per call. Mantis usually reached agreement within two rounds.
6. Apply consensus to the precise disputed claim. On exhaustion return unresolved with the strongest arguments, remaining differences and transcript references. The calling skill chooses the next action. For a pending block, keep the delivery open and visibly assign the next decision. Never start the same debate indefinitely.

A normal `debate` is a tool invocation. Keep round counts, models, original positions, evidence and final verdict. If a card requests a durable debate report, publish the result as its work product.


## 10. Execution, Git and workers

### Schedule aggressively

Dispatch every eligible committed card. Keep user-selected backlog order for scanning ready work. Impose no arbitrary agent count limit. Apply provider backpressure to the affected requests. An agent waiting on a command or lease consumes no inference slot. Keep blocked, delayed and active work distinguishable.

Each board selects **Inherit**, **Paused**, **Normal** or **High**. Root boards default to Normal. An ancestor pause dominates. Pause stops autonomous admissions, records the results of in-flight work and suspends at safe boundaries before another model call. Preserve workspaces. The user can still edit cards and explicitly start discussions. Release idle leases, then reacquire them on resume.

High priority affects **only explicit resource contention**. It does not reorder ordinary provider requests, allocate a percentage of models or interrupt running work. Serve queued resource requests high first, then normal, FIFO within each class. Show queue position, owner, duration and waiting reason.

### Workers and leases

The central server owns agent context. Workers advertise capabilities, available tools, persistent locations, named resources and an optional Markdown description. Support local and remote Bash, read, write and explicit transfer. Authorize each action against the caller and target. File contents can travel between workers without entering the model context. Expose transfer status and a digest.

There is **no implicit filesystem synchronization**. A worker can retain a project's large reference dataset across cards. Clean up only card-owned paths. Project tools choose what to send and where to run it. A Keruba agent on Apple Silicon can send just a built x86_64 kernel image to an x64 worker, run a test there and receive the serial log.

Use shared and exclusive leases for machines and named resources. Support operation-scoped leases and explicit longer reservations tied to an owner. Ordinary managed workloads implicitly hold a shared machine lease while running. Once an exclusive benchmark queues, stop admitting fresh shared work to that machine, drain existing operations, grant exclusivity, then resume admissions. Other machines keep working. A nested request must not wait on its own shared lease. Acquire the entire requested set together or release and queue before entering the protected operation.

Hold resources until the protected processes finish or are fenced. A disconnect does not prove a child process stopped. Reconcile before regranting an exclusive lease. Expose long drains. A benchmark skill can verify external load and settling conditions. The scheduler controls only managed workloads.

### Git ownership

Allocate a dedicated Git worktree for each card when it needs a workspace. Record the repository, base commit and owning worker. A pure organizational card can stay unmaterialized. An input may reference an existing work product without copying it. Keep committed output reachable through durable refs and identify the exact commit reviewed.

**Integration is a card type.** Project skills choose branches, conflict resolution, review requirements, verification and whether to push, merge or retain a separate branch. One integration card can consume many commits. Record the exact combined revision and its checks. The scheduler never implicitly merges to a parent or to main.

On closure, check for unpublished files and required disposition. Retain the worktree and expose a cleanup task if delivery is incomplete. Otherwise remove the disposable checkout. Retain the transcript, immutable inputs and outputs, and enough information to reconstruct a historical checkout when its Git objects remain available.

## 11. Native interface and private access

Ship SwiftUI clients for macOS and iOS with shared application logic. The Mac emphasizes recursive boards, card editing, conversations, artifact inspection and activity. Include a view of worker load, resource queues, model usage and costs. The iPhone emphasizes the inbox, quick capture, deep links to decisions, board control and conversation. Support the full board hierarchy on both. A web frontend is out of scope.

Use Tailscale for private app, server and worker connectivity. Authenticate users and workers separately. Limit worker access to its assigned operations. The server sends outbound APNs notifications. Default to an opaque reference and a generic alert. Fetch the current card over the private connection on open. Let the user opt into useful previews. Recheck the assignment revision before accepting a response to an old notification.

The inbox survives missed, duplicated and delayed pushes. Deduplicate notifications per assignment revision. Show how many cards are waiting on the decision. If the phone is offline, keep the decision pending until the server acknowledges the response. Opening the Mac app must reveal the same state.

## 12. Build order for Marten

The rows below are a proposed first backlog. Each row can become a parent card. Start the deployment work against a tiny test server so the first deliberate failure is cheap.

| ID | Deliverable | Depends on | Demonstration |
| --- | --- | --- | --- |
| P01 | Installer, stable supervisor and local recovery commands | — | Start on login, survive app exit, reject a broken candidate and recover after supervisor interruption. |
| P02 | Durable cards, claims, inputs, revisions and transcript writer | — | Recover interrupted work, reject stale delivery, preserve an edit through rollback. |
| P03 | Local worker, worktree lifecycle and `panda` | P02 | Run Bash and a nested caller-bound tool. Retain changes after interruption. |
| P04 | Markdown resolver, model runtime and live dispatcher | P02, P03 | Author and reviewer see the same criteria. A newly added tool works without changing the frozen prefix. |
| P05 | Scheduler and native Mac board | P02 | Move Ideas to Backlog, dispatch eligible cards, pause a subtree, answer an assigned card and inspect a fork. |
| P06 | Shipped planning, specification, review, implementation, verification and integration skills | P04, P05 | A rejected spec yields revision work. Only the approved version reaches implementation. |
| P07 | Self-deploy and continuity exercise | P01–P06 | Pass sections 1 and 2 against the real server. Hand the remaining backlog to Pandaemon. |

**Before handover** include a usable provider route, local workspace, persistent conversations, basic context recovery, explicit integration and the recovery CLI. The service must work when optional judgment tools and remote providers are unavailable, with unavailable work shown as waiting.

**First work after handover** includes iOS and push delivery, remote workers and leases, remaining provider profiles, advanced checkpoints and episode retrieval, Jev-assisted checks, debate, and the browser and computer adapters. These remain product requirements. Use explicit priority and dependency changes to adjust their order. Exact replay and bidirectional workspace synchronization are outside the initial plan.

**Updated priority: browser board and spec reconciliation.** Provide an authenticated local browser client alongside the Mac app, using the same board, history, and revision checks. Support agent-driven browser tests without requiring access to the user's desktop. Do not expose a public service or authorize deployment through the board editor.

Two reviewable card types, **Create initial board from spec** and **Update board from spec changes**, compare a specification with a pinned repository and existing work. Represent individual requirements or nested scopes as appropriate. Cite evidence, distinguish implementation from verified completion, and surface conflicts or unknown coverage. Preview changes before applying them. Reconcile by stable identity rather than title, preserve manual decisions and history, and never delete work merely because the spec changed. Pilot this on an existing project in read-only mode before any migration.

## 13. Decisions to validate during implementation

- Test the readiness deadline and observation window against actual cold starts. The proposed values are tunable. A remote service outage should delay affected work independently of local release health.
- Exercise the fallback with real schema changes and the previous SwiftUI client. Keep a tested downgrade path for every automatically deployed release.
- Resolve how project scripts and agent tools obtain scoped identities on a shared worker. Test that one execution cannot impersonate a different card simply by changing arguments or environment variables.
- Measure how often Jev flags are upheld, how long debates take and which compactions lead to repeated work. Tune these from observed outcomes. No day-one replay subsystem is required.

### Implementation references

- [Apple — Creating launchd jobs](https://developer.apple.com/library/archive/documentation/MacOSX/Conceptual/BPSystemStartup/Chapters/CreatingLaunchdJobs.html) and [service registration](https://developer.apple.com/documentation/servicemanagement/smappservice/register%28%29)
- [SQLite — Consistent online backups](https://www.sqlite.org/backup.html) and [write-ahead log handling](https://www.sqlite.org/wal.html)
- [Tailscale — Private services](https://tailscale.com/docs/features/tailscale-serve) and [Apple — Remote notification servers](https://developer.apple.com/documentation/usernotifications/setting-up-a-remote-notification-server)
- [TypeSafe — Question types](https://docs.typesafe.ai/introduction) and [confidence interpretation](https://docs.typesafe.ai/confidence)
- [Marten — Tool snapshots and compaction](https://github.com/daeken/Marten/blob/main/src/Marten/Agents/AgentContext.cs), [Jev integration](https://github.com/daeken/Marten/blob/main/src/Marten/Agents/JevTool.cs) and [discovery](https://github.com/daeken/Marten/blob/main/src/Marten/Tools/ToolSearch.cs)

