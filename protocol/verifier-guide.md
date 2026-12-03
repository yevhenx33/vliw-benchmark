# Experimental verifier guide

Run these commands from the repository root. This optional verifier is not needed
to plan a basic solo comparison.

An experimental independent regrader is available for a retained candidate:

```sh
/tmp/vliw-benchmark-build/debug/harness-bench verify-artifact challenges/vliw.json EXPECTED_MANIFEST_SHA256 CANDIDATE NEW_DIRECTORY
/tmp/vliw-benchmark-build/debug/harness-bench verify-receipt RECEIPT EVIDENCE_DIRECTORY TRUSTED_PLAN_SHA256
/tmp/vliw-benchmark-build/debug/harness-bench verify-chain RECEIPT_DIRECTORY EVIDENCE_DIRECTORY TRUSTED_PLAN_SHA256
/tmp/vliw-benchmark-build/debug/harness-bench verify-accounting RECEIPT EVIDENCE_DIRECTORY TRUSTED_PLAN_SHA256
/tmp/vliw-benchmark-build/debug/harness-bench verify-provenance RECEIPT EVIDENCE_DIRECTORY TRUSTED_PLAN_SHA256 TRUSTED_ATTEMPT_SHA256
/tmp/vliw-benchmark-build/debug/harness-bench verify-settings RECEIPT EVIDENCE_DIRECTORY TRUSTED_PLAN_SHA256 TRUSTED_ATTEMPT_SHA256
/tmp/vliw-benchmark-build/debug/harness-bench verify-report RECEIPT_DIRECTORY EVIDENCE_DIRECTORY TRUSTED_PLAN_SHA256 REPORT_JSON
/tmp/vliw-benchmark-build/debug/harness-bench regrade-report RECEIPT_DIRECTORY EVIDENCE_DIRECTORY TRUSTED_PLAN_SHA256 NEW_DIRECTORY [EXPECTED_REPORT_JSON]
/tmp/vliw-benchmark-build/debug/harness-bench verify-score RECEIPT EVIDENCE_DIRECTORY TRUSTED_PLAN_SHA256 NEW_DIRECTORY [RECEIPT_DIRECTORY]
/tmp/vliw-benchmark-build/debug/harness-bench export-host-receipts CAMPAIGN TRUSTED_PLAN_SHA256 NEW_DIRECTORY
/tmp/vliw-benchmark-build/debug/harness-bench check-codex-boundary NATIVE_CODEX NEW_DIRECTORY
```

The manifest and plan digests must be obtained independently, not from the same
untrusted receipt. Regrading needs Linux, `/usr/bin/bwrap`, a working delegated
systemd user scope, and the frozen challenge. Receipt shape validation also uses
`/usr/bin/jsonschema`. The verification commands return a nonzero status after an
inconclusive result: they do not certify the original solver execution or provider.
Receipt-chain checks admit at most 64 receipts and read at most 256 MiB of
evidence in total; missing evidence remains unverified. Cost medians in its
output are provisional bounds over claimed scored attempts, not campaign spend
or independently verified prices. The evidence directory must contain the
externally anchored `plan.json`; primary receipt attempt IDs must match the plan's
attempt IDs. An unavailable tier with a known native request name can produce a
v1 unavailable receipt; an unknown native name remains in the plan without one.
The host receipt exporter copies available evidence into a new private directory,
emits provisional v1 receipts for representable attempts, and lists unsupported
tiers in `coverage.json`. Its scores are claims until independently regraded;
cost and protocol conformance remain unknown or unverified. A campaign with an
unsupported tier with no known native name cannot satisfy v1's
receipt-per-attempt requirement. To mark a tier unavailable while retaining its
known native request name, list it in the model's `unavailable_tiers` map with
a reason and retain its entry in `tiers`. This is a frozen evaluator declaration,
not independent proof of the provider's support or availability.
An independently retained attempt hash lets `verify-provenance` check that the
selected bytes and monotonic cutoff match the anchored host observation;
the hash must come from a separately trusted record, not from the receipt being
checked. The current runner does not independently attest that hash.
The experimental host runner prints each exact attempt-record hash after writing
it; an evaluator must retain that value through a separate trusted channel.
`verify-settings` checks recorded model/effort, prompt and policy against the
plan. Neither proves that the process or provider actually enforced them. The
host retains bounded native session logs in the private campaign directory;
exports retain them as restricted evidence and may contain sensitive prompts or
outputs. The settings check compares their root, model, effort and usage records
with the anchored runner observation and reports the recorded provider and
approval/network settings when present. The recorded provider is a CLI
configuration observation, not authentication of a served model. It does not establish hidden provider
context or complete model-call coverage. The settings check also compares the
CLI's completed-turn usage with the retained
session counters, including cache writes. A missing field, inconsistent value,
or multiple-turn stream cannot be treated as complete usage. OpenAI documents
the JSON event stream and its
`turn.completed` usage fields in [non-interactive mode](https://learn.chatgpt.com/docs/non-interactive-mode).
The accounting check recomputes decimal amounts from retained usage and frozen rates,
including replacements in the campaign total; it labels those numbers as
unverified recorded usage and does not establish an actual bill. Missing inputs
remain unknown. `verify-chain` emits a draft JSON report with an empty chart,
and `verify-report` rejects any change to that receipt-derived data or chart;
the current report is not eligible for publication. `regrade-report` independently
regrades every claimed score, then creates a descriptive report and chart data.
It includes a cost point only when each planned artifact is regraded and its
recorded usage has a complete arithmetic estimate. The cost remains explicitly
unverified. Missing or bounded costs are not plotted as exact; unresolved
replacements suppress the cell's medians. An optional expected report is checked
against a fresh regrade, including its table and chart. Success of that check
does not certify the original execution or make the report publication-eligible.
The command accepts at most 24 planned cells, 48 receipt records, and 32 total
attempts including replacements. Each scored attempt runs four isolated judge
phases, each with the frozen challenge's timeout; allow for their cumulative
runtime and temporary evidence storage before invoking it.
`verify-score` independently regrades a receipt's source, requiring
`challenge` and `source` evidence entries with accessible matching hashes. It
checks the generated program and cycle count against the receipt; a passing
artifact grade does not prove that the source was selected during the run.
Replacement attempts require the optional directory containing their complete
receipt chain, and superseded receipt revisions cannot be regraded as current.
The regrader preserves the original upstream test and adds a separately versioned,
deterministic replay against the exported program; see
[protocol status](acceptance-v1.md). The basic `run` and `report` paths used by
`examples.json` and `examples-compare.json` retain the historical configuration and are not
protected by these new boundaries. The separate [host checkpoint template](../examples-host-checkpoint.json)
uses an experimental runner path; model dispatch is disabled pending qualification.
Its requirements are described in the [configuration](host-checkpoint-v1.md).

The challenge manifest contains public starting files, protected fixtures,
checker, independent judge, scoring direction and file hashes. The supplied
version 2 VLIW package uses the original simulator, nine held-out inputs and
eight upstream correctness cases, with portable local checker and judge
adaptations recorded in the manifest's provenance. The agent can add at most
500 lines to its candidate and must select a checkpoint before the deadline.

The runner freezes the process and selected artifact at cutoff, checks the
selection receipt, source limits, protected files and adapter settings, then
grades the frozen copy with pristine fixtures. A cutoff overshoot above 100 ms
invalidates the attempt. Planning, preparation, grading and reporting are outside
the solver time limit. The process boundary is not a container or confidential
judge: use an external sandbox for untrusted or adversarial campaigns.

`codex_exec` uses a pinned non-interactive Codex CLI, disables user config,
host skill discovery, apps, tool network access and multi-agent delegation for
solo cells, and audits native session settings and token counters. The
`command_v1` adapter accepts a trusted agent loop, not a raw completion endpoint;
it must honor the same solo tools, deadline and checkpoint contract and report
one root context with actual model, effort and usage. Qualify adapters before
claiming comparable results. Missing or inconsistent telemetry does not become an
exact price. Adapter authentication is external to the configuration.

Reports retain individual scores, validity, observed time and accounting. The
runner's strict computed frontier includes only groups with every repeat valid
and exactly priced; the chart above instead displays all eight groups and makes
incomplete-cost bounds explicit here and in the data. This repository is an
extraction from the harness benchmark package; local tests use fake adapters
and judges and do not establish live model performance.

