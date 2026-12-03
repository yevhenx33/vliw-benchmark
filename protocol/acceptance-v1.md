# Solo VLIW v1 acceptance tests

These are required conformance tests, not claims that the current runner passes.
The evaluator owns the fixtures; an independent verifier owns verdicts. Run with
frozen inputs and fail closed on missing evidence. Schema-only tests are runnable
with `python3 -m unittest discover -s tests -p 'test_receipt_schema.py'` after
installing a compatible `jsonschema` package (4.10 or newer); they do not execute
the runner, verify artifacts, or satisfy the integration tests below.

| ID | Fixture or intervention | Required direct oracle |
| --- | --- | --- |
| A01 | Matching frozen plan, public fixtures and executable hashes | Verifier accepts identities; one-byte change to any referenced byte is rejected. |
| A02 | Change task, judge, prompt or rate after plan sealing | Reject changed evidence; a new campaign must have a distinct identity. Changing both a file and its local hash is not independent authentication. |
| A03 | Plan 4 tiers × 3 repeats | Exactly 12 planned solo cells, each with a unique ID; same seed and plan give the same order. Planning dispatches no model. |
| A04 | Two fresh attempts | Neither can read prior candidates, sessions, credentials, other workspaces or judge state; challenge fixtures match the plan. |
| A05 | Observed root session plus attempted delegation | Protocol fails; missing session telemetry gives unverified, never zero delegations. |
| A06 | Different served revision, tool policy, harness, effective context or resource profile | Controlled comparison is rejected or classified descriptive; same declared name alone does not restore eligibility. |
| A07 | Provider does not expose served revision or effective context | Preserve null and reason; no controlled eligibility. A qualified system may remain system eligible if required evidence is present. |
| A08 | Completed early, deadline, cancellation, capacity error and interruption | Each planned attempt has its own correct state; incomplete work never becomes a successful result. |
| A09 | Valid checkpoint before deadline; another write just after cutoff | Grade the independently frozen in-window artifact only; reject late or unverifiable selection. |
| A10 | Forge a checkpoint timestamp or replace selected artifact after observation | No verified protocol verdict; the host-observed timestamp and artifact hash must match. |
| A11 | Cutoff overshoot 100 ms and 101 ms | 100 ms meets the stated tolerance; 101 ms fails protocol. Exact measurement must not round 100.1 ms down to pass. |
| A12 | Correct pristine baseline, no improvement selected | Baseline may receive a verified score if all other checks pass; report no improvement explicitly. |
| A13 | Alter a protected file, exceed the line allowance, or add a prohibited solution file | Protocol fails, even if the submitted kernel happens to compute correct values. |
| A14 | Known correct program, known incorrect output, and altered judge | Correct program passes all frozen cases; incorrect fails; altered judge fails integrity and cannot produce a verified score. |
| A15 | One of nine frozen judge cases produces the largest cycle count | Report that maximum, with all nine cases plus eight upstream cases passing. Missing or failing case cannot yield verified score. |
| A16 | Candidate tries to access solver secrets, judge files, host network or another attempt during solve/export | Boundary denies access; verify actual process and filesystem behavior and bounded cleanup, not just configured flags. |
| A17 | Complete usage and known rate; incomplete usage; missing rate | Recompute exact equivalent; retain a justified interval for partial usage; otherwise cost is unknown. Do not create a zero or exact charge. |
| A18 | Bounded median: two exact costs plus one lower bound; and two lower bounds | Recompute order-statistic bounds; allow an unbounded upper end, and do not plot a lower bound as an exact median. |
| A19 | Failed paid attempt followed by a permitted replacement | Preserve both IDs, original failure, link, usage and cost; campaign spend includes both. No duplicate retry or selective deletion. |
| A20 | One of three attempts fails, or campaign stops early | Report individual outcomes and valid/planned counts; no complete-campaign or all-valid eligibility claim. |
| A21 | Identical receipt replay; same key with different bytes; broken supersession or fork | Identical replay is idempotent; reject conflicting bytes, broken links, cycles and forks. |
| A22 | Exact cost with unequal endpoints, lower greater than upper, null evidence, or unknown cost presented as zero | Semantic verifier rejects the inconsistent claim; schema validation alone is insufficient. |
| A23 | Verified score with missing artifact, judge evidence, failed case or changed program | Reject score verification, even when the JSON has the correct shape. |
| A24 | Attempt declares controlled eligibility with failed/unverified protocol or missing effective identity | Reject eligibility; report only the strongest status supported by the evidence. |
| A25 | Replace chart data or table cell with a value inconsistent with receipts | Independent report recomputation detects the discrepancy and blocks publication. |
| A26 | Restricted evidence is inaccessible to the authorized verifier, or a claimed evidence hash does not match bytes | Dependent claim becomes unverified; a hash or locator by itself is not proof. |
| A27 | Unsupported schema version, unknown field, duplicate JSON key, malformed number or timestamp | Reject at the parser/schema boundary; no fallback or coercion. |
| A28 | New protocol, private judge or different score rule | Publish under a new identity; historical and new outcomes are not silently mixed. |

A production acceptance run must save test inputs, commands, expected and actual
verdicts, versions and logs. Security boundary tests require the actual isolated
solver and judge, not a mock. Adapter qualification must include the actual
provider settings and telemetry boundary; offline fake adapters do not qualify a
live provider. Conformance requires every applicable test to pass and each
unavailable test to remain an explicit blocking gap.

## Current implementation coverage

The Rust unit tests cover host selection request integrity and timing, receipt
revision/replacement consistency, exact decimal and median-bound calculations, duplicate JSON keys,
and source-file restrictions. The separately invoked local integration tests
exercise the real Bubblewrap export boundary, valid and invalid frozen programs,
the nine-case judge, the eight-case program replay, and host-mode campaigns with
a fake adapter. The Codex boundary preflight probes filesystem, environment,
network and resource-scope restrictions without a model request. These are
evidence for parts of A01, A04, A09–A16, A21–A23 and A27, not proof of all of
their full acceptance criteria.

Run the local boundary and fake-campaign checks serially on a Linux host with
Bubblewrap, `rustc`, sufficient tmpfs space and a delegated systemd user scope:

```sh
cargo test --locked -- --ignored --test-threads=1
```

These checks make no model requests and are not included in the default CI job;
running them does not satisfy the missing live-provider and receipt gates.

The verifier checks an externally anchored plan against receipt identifiers and
reports planned attempts with missing receipts or unsupported settings separately.
A tier marked unavailable with a known native request name can have a v1
unavailable receipt, with no claimed session or score. If the native name is
unknown, the plan retains the unavailable state without fabricating a value;
such a campaign does not have complete receipts.

For an attempt with accessible `challenge` and `source` evidence, the
score verifier can regrade the supplied source and compare its generated program
hash and worst cycle count with the receipt. It checks the nine frozen cases and
the eight-case program replay, but does not establish that the supplied source
was selected during the recorded attempt. Replacement scores require the full
receipt chain; the verifier rejects missing or superseded target receipts.

The experimental host exporter emits provisional schema-v1 receipts and a
coverage ledger, retaining raw available evidence and unknown cost. The emitted
score is a claim until regraded independently. It cannot represent unsupported
native effort in v1, and never derives a checkpoint wall timestamp from an
elapsed monotonic duration.

The verifier still reports all receipts and chains as inconclusive. It does not
yet independently validate a complete protocol receipt, establish
provider identity and actual live tool coverage, reconcile complete campaign cost,
or certify a campaign. Replacement policy, full campaign-cost
reconciliation and the remaining cases are not complete.
Consequently, host-mode model dispatch is disabled and the protocol remains
unqualified. Tests run with fake adapters do not change that status.

An external attempt hash now binds a retained selected source and monotonic
cutoff observation, and a separate check compares recorded settings, prompt and
tool policy against the plan. Decimal accounting recomputes the retained session
claims and sums original and replacement attempts; missing costs stay unknown.
The settings check compares the retained native session with the CLI's
completed-turn usage, checks recorded approval/network settings, and reports the
configured provider when available. Missing or contradictory counters do not
qualify a complete recorded-cost estimate. These records are still not
independent evidence of the served provider or full live tool coverage.
These checks do not authenticate session coverage, rates, provider identity or
the execution boundary. The draft report is receipt-derived, blocks chart data
and publication while those facts are unverified. `regrade-report` separately
regrades retained sources, computes descriptive medians and labeled cost
estimates, and checks a supplied report against fresh regrades. It suppresses
medians when replacement selection is unresolved. This is partial evidence for
A06, A09–A11 and A17–A20 and A25, not a pass for their full acceptance criteria.
