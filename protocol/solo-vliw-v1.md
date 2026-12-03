# Solo VLIW evaluation protocol 1.0.0

**Status: proposed; not implemented or conformance-certified.** This contract
specifies a future solo evaluation and is distinct from challenge version 2.0.0.
The current runner, historical results, and existing chart do not establish
conformance. Conformance requires the independent checks in
[acceptance tests](acceptance-v1.md), including tests that do not yet exist.

## Owner and evidence path

The benchmark maintainer owns releases of this protocol, the challenge and judge.
An evaluator creates and freezes a campaign plan; the runner produces attempt
artifacts and observations; a separate verifier validates evidence and derives
verdicts; a report consumes verified receipts and the original plan. The solver
may write only permitted candidate/checkpoint files in its isolated workspace.
The verifier and report must not accept the solver's claims as authoritative.

The plan, retained artifacts and evidence are the source of truth. A receipt is
an indexed claim about them, not proof merely because it has valid JSON or hashes.
The evaluator must preserve enough evidence for an authorized verifier to check
each claim. Hashes prove content identity relative to a trusted reference; they
do not prove authenticity, isolation or provider behavior.

## Frozen campaign

Before dispatch, publish or commit a uniquely identified plan containing the
protocol, challenge, judge and scoring versions; exact fixture and prompt hashes;
model/provider/adapter identities and requested native effort; service tier,
precision and generation limits; tool and network policy; environment and
resource limits; seeded execution order; attempts per
cell; time and cost limits; predeclared replacement rules and analysis. One cell
is a model, native reasoning setting and comparison configuration. Never change
the plan after dispatch. If it must change, start a new campaign and retain the
original plan and all spend. A plan hash alone is not an attestation.

The reference challenge is `anthropic-vliw` version `2.0.0` at the pinned
manifest hash, with a pristine candidate, 500 added lines and a 600-second
solver window. The score is the maximum verified cycle count across its nine
specified judge cases; all nine plus the eight upstream correctness cases must
pass. Lower is better. The fixed public judge seeds are public verification
cases, not confidential tests. A private or rotated test set, changed score,
fixture, resource policy or deadline is a new, separately identified benchmark
configuration; do not mix its scores into the reference series.

## Required invariants

1. **Solo:** one root model session, no delegation, replacement model session,
   concurrent candidate agents or unreported model calls within an attempt.
   Unknown session coverage is unverified, not zero. Replacements are new,
   separately identified attempts linked to the original.
2. **Start state:** each attempt starts fresh from the same authorized files,
   prompt and tool policy. No prior submissions, other attempt files, host
   credentials or judge state are exposed. Actual effective context must be
   captured when observable; hidden or unavailable provider context is unknown.
3. **Execution:** the full attempt, including startup and tools, uses its frozen
   wall-clock budget. Record monotonic elapsed time and an independently observed
   checkpoint before cutoff. Kill descendants at cutoff; overshoot over 100 ms
   invalidates protocol compliance. An agent-provided timestamp is not proof.
4. **Selection:** grade only the source whose hash was independently selected
   and frozen within the window. The pristine baseline may be selected and count
   as a valid score; report it as no selected improvement. Check allowances,
   protected files and absence of unauthorized solution files.
5. **Judge:** export and execute the selected source in a bounded grading
   environment separated from the solver; validate frozen judge files, all case
   outcomes, program hash and score. A wrong case cannot yield a verified score.
   The public suite cannot support a secrecy or uncontaminated-training claim.
6. **Isolation:** fresh solver and grading environments must enforce their
   declared file, process, memory, CPU, storage and network limits. The grading
   boundary is inaccessible to the solver. Validate with negative probes, not
   configuration flags alone. Operator/host compromise is outside this protocol.
7. **Identity:** record requested model, provider, observed served revision,
   native effort, adapter and harness hashes, effective context and tool policy.
   A name, provider receipt or native session alone does not prove hidden model
   weights, reasoning computation or equivalence to another provider's tier.
8. **Accounting:** retain raw usage, pricing snapshot and provider receipts when
   available, including failed and replacement attempts. Standard API equivalent
   is separate from actual billed cost and host/researcher costs. Missing usage
   is never zero. `exact_equivalent` requires complete usage and rate evidence;
   `bounded_equivalent` requires a justified lower bound and either a justified
   upper bound or null for unbounded; otherwise use `unknown` with null bounds.
9. **Completeness:** record every planned attempt, including unavailable,
   interrupted and unfinished cells, and retain failed attempts and their costs.
   No silent retry, substitution, selective omission or post hoc stopping.
10. **Claims:** distinguish correctness, protocol, accounting and comparison
    verdicts. A median describes admitted valid attempts and is accompanied by
    valid/planned counts and individual results. No general model-capability
    ranking or statistical significance follows from three runs on one task.

## Comparison and reporting

A `controlled_eligible` attempt needs verified score and protocol, verified
model/provider/revision and effective configuration, and a qualified common
harness. A controlled comparison additionally requires identical frozen task,
judge, timing, harness, context and tool policy and comparable recorded resource
limits, apart from the predeclared model and native effort being studied.
Provider-hidden internals that cannot be observed must be disclosed; do not claim
identical model internals. Unknown effective harness context, environment or
served revision prevents controlled eligibility. Compare only matching protocol
versions and explicitly defined equivalence classes.

`system_eligible` requires verified score and protocol and an identified,
qualified agent system; comparisons must disclose harness and provider differences.
`descriptive_only` permits a verifiable score without enough evidence for either
track. `ineligible` covers incorrect, unavailable or unverified scores. A failed
or unverified protocol cannot be labeled controlled or system eligible. An exact
cost is not required for score eligibility, but an exact-cost ranking requires
complete prices for every included planned attempt. Bounded or unbounded costs
may be reported as such; charts must clearly label estimates and bounds.

Median cycles and median cost are independent summaries, not necessarily from
the same attempt. Retain all valid scores, failures, planned/valid counts, and
all campaign spend, including failures and replacements. An incomplete campaign
is incomplete; never equate a median of available scores with a completed result.
The campaign plan must state replacement and selection policy and a confirmatory
sample-size/uncertainty method in advance. Three runs are descriptive only.

## Receipt, lifecycle, compatibility

[Receipt schema](../schemas/solo-receipt-v1.schema.json) defines one attempt
receipt, including unfinished attempts. The verifier MUST apply this protocol's
semantic checks in addition to JSON Schema and must validate `date-time` format.
All USD amounts are non-negative decimal strings; `null` means unknown, not zero.
Hashes are lowercase SHA-256 of exact artifact bytes. Evidence entries identify
content by hash and specify a locator and access policy; restricted evidence must
remain available to an authorized independent verifier. `unavailable` evidence
cannot establish a verified claim. Sensitive traces and credentials are not public
by default. Missing required evidence downgrades the dependent verdict.

`identity` binds the attempt to its planned campaign and cell. `inputs` hashes
the frozen plan, challenge, judge, prompt, environment and tool policy; an
unknown environment is null. `model` records the requested and observed identity,
service tier and precision, and hashes of the adapter, harness and effective
context; unobserved provider, served model, revision, tier, precision or context
is null. `execution` records the terminal or unfinished state, timing,
selected artifact, session count and delegations. Times use UTC RFC 3339 with
`Z`, excluding leap seconds, and up to nine fractional digits; elapsed and
overshoot are integer milliseconds, rounded up for gate comparisons. The full
precision monotonic observations remain in the referenced evidence.

`grading` carries the source-derived program hash, case counts, maximum cycle
score and judge evidence. The verifier checks the per-case results and all 17
required cases, not just the counts. `accounting` separates a USD-equivalent
interval, rate and usage evidence, and optional provider-billed USD; billed
amounts require their own provider evidence. Exact-equivalent bounds must be
equal; bounded lower must not exceed a finite upper. All checks use decimal
arithmetic. `verdict` states independent protocol and comparison decisions plus
reason codes. The verifier derives these states; producer-supplied states alone
do not establish them. Each referenced hash must match an accessible evidence
entry or a directly retained artifact before a dependent claim is verified.

The unique key is `(campaign_id, attempt_id, revision)`. Each attempt has one
current receipt: revision 1 has null `supersedes_sha256`; a later revision names
the exact previous receipt hash and increments revision by one. Reconciliation is
append-only and never changes the originally frozen artifact or grade. Duplicate
identical bytes are idempotent; duplicate keys with differing bytes, broken links,
cycles or forks are rejected. Replacement attempts have their own IDs, point to
an earlier attempt in the same cell, and never replace its receipt or expense.

Schema 1.0.0 rejects unknown fields and versions. Any schema change requires a
new explicit schema version and reader support; do not silently reinterpret old
receipts. Material changes to protocol, oracle, task, or comparison policy create
a new protocol/configuration identity. Old reports remain attached to the old
identity and may be superseded only with an auditable correction and provenance.
Historical aggregates without attempt evidence remain descriptive and must not be
backfilled with invented receipts.
