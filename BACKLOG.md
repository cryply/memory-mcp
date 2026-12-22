# Backlog

What to build next, in rough order. Each item says why it matters and when it
counts as done. Ideas 1 to 5 come from comparing memory-mcp with an "agent
system integrity layer" (a hiring brief for agentic finance, December 2026):
every agent action attributable, every state transition verifiable, the
record tamper-resistant. A single-user memory needs the same properties
against its own agents.

## 1. Signed lift and retract

Why: today `lift` and `retract` are CLI commands. An agent that has a shell on
the same machine (Claude Code, OpenCode) can run `memory-mcp lift <id>` on its
own claim, and the whole trust model is gone. "Only the owner can lift" must
mean "only the owner's key", not "only the CLI".

- `lift` and `retract` events carry a signature over the event id, the target
  id and the reason, made with the owner's key (`ssh-keygen -Y sign`, so a
  hardware key such as a YubiKey works).
- The owner's public key is set once in the record config.
- `cache.rs` applies a lift or retract only if the signature verifies;
  otherwise the event stays in the log and is shown as rejected.

Done when: a test writes a lift without a valid signature and the claim stays
in quarantine; `explain` shows the rejected attempt.

## 2. Hash chain and `verify`

Why: the log is append-only by convention. Nothing stops a quiet edit of an
old line in `record/log/*.jsonl`. Git commits help only when `record/.git`
exists and history is not rewritten.

- Each event stores the hash of the previous event (`prev`), so any edit,
  deletion or reordering breaks the chain.
- `memory-mcp verify`: replays the whole record and checks the chain, every
  signature (item 1) and every state transition (no lift of a retracted
  claim, no lift by an agent, no event for an unknown target).
- `rebuild` refuses to run on a broken chain unless told `--force`.

Done when: editing any byte of an old line makes `verify` fail and name the
line.

## 3. Finer attribution: which agent, which model

Why: the actor already has a type and a session. When a poisoned fact shows
up, the next question is "what else did that agent write?".

- Record the MCP client name and version, the model if the client reports it,
  and the working directory or project of the session.
- `memory-mcp retract --session <id> --reason ...`: close every claim of one
  session in one signed step.
- `show` and the viewer filter by client and session.

Done when: one command retracts everything a single session wrote, and the
viewer shows the session of each claim.

## 4. Read audit: what did the agent know

Why: "verifiable in hindsight" covers reads too. To answer "why did the agent
decide X", you need to know which memories it was given.

- Log every `recall`: session, query, scopes, the ids returned with their
  trust level. Kept in a separate log so the claim record stays small.
- `explain <id>` lists the sessions that received the claim.

Done when: for any claim you can see which sessions read it and when.

## 5. Access policy as code

Why: today any agent can read and write any scope. A project agent should see
its project, not the personal scope.

- A policy file next to the record, in Cedar (`cedar-policy` crate): which
  client or session may `recall` and `remember` in which scopes.
- Deny by default for scopes not named in the policy.
- `memory-mcp policy check <client> <scope> <action>` for debugging.

Done when: an agent configured for `project:benepar-rs` gets nothing from
`personal` and a test proves it.

## 6. Evidence: how the author came to know it

Why: a claim already carries an author, an origin and a trust level, but not
how the author knows it. "The build uses pnpm" read out of a README, told by
the owner, or guessed from a lockfile are three different things that look
identical in the log, and an agent can quietly promote its own guess by
writing it again as a plain statement. Natural languages solve this with
obligatory evidentials; the idea came from looking at Solaikor, a constructed
language for agents whose clauses must end with one.

- Every claim carries `evidence`, a required enum with no default:
  `observed` (the author saw it in tool output; needs a pointer: file and
  line, command, message id), `stated` (the owner said it), `reported` (a
  third party or document said it; needs a source), `inferred` (derived from
  other claims; needs their ids), `proposed` (the agent's own suggestion, not
  accepted by anyone).
- The lattice: an agent may lower the evidence of a claim it wrote, never
  raise it. Raising happens only through the owner, or through a new
  `observed` claim that references the old id. The log is append-only, so a
  promotion is a new event and the history stays readable.
- `recall` defaults to `stated` and `observed` and returns the rest only when
  asked, so a guess cannot reach the next session as a fact.
- `remember` rejects a write with no `evidence`, and rejects `observed`,
  `reported` or `inferred` with no pointer, source or ids.
- `until` (optional): a date after which a claim is stale, for facts known to
  expire. Stale claims are shown, labeled, and left out of the default recall.
- The viewer colors claims by evidence level next to the trust level.

Done when: an agent writes an `inferred` claim and cannot turn it into
`observed` without a new event; a default `recall` leaves out `proposed` and
`inferred`; `remember` without `evidence` fails with a clear error.

## 7. Earlier ideas

- `as_of(t)` view.
- Valid-time intervals (only transaction time now).
- Remote transport for sandboxed agents.
- Trust management from the browser is done: `memory-mcp review`. What is
  left is the signed lift from item 1, so that the page proves the owner
  pressed the button. `tools/viewer.html` stays as the offline, read-only
  viewer of raw log files.

## Not planned

Multi-tenant row-level security, a graph database, negotiation between
organizations. Those belong to a multi-user product, not a memory one person
controls.
