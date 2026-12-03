# Host-owned checkpoint configuration v1

This is a separate configuration from frozen `anthropic-vliw` 2.0.0. It changes
selection semantics and task instructions; do not pool or rank its results with
historical v2 attempts. The runner implements this configuration experimentally;
model execution is disabled until protocol qualification is complete.

The solver can use the existing development checker to obtain feedback, then
atomically rename `host-selection-request.json` in its workspace with exactly:

```json
{"sequence": 1, "sha256": "lowercase-sha256-of-selected.py"}
```

`sequence` is a positive, strictly increasing integer. The request contains no
solver-provided time. The host reads the request, selected bytes, and request
again; requires stable request bytes, matching content hash, UTF-8 and the
frozen line allowance; and captures the selected bytes and its own monotonic
observation time before the attempt deadline. It writes `host-selected` and
`host-checkpoints.json` outside the solver-accessible workspace. A request with
extra fields, an invalid hash, an out-of-order sequence, changed content, or a
forged timestamp fails the host selection path. Identical repeated observations
of the latest request are idempotent; requests observed after cutoff are ignored.
The initial fallback is the pristine baseline, recorded by the host.

Each host checkpoint records its monotonic elapsed observation and a separate
wall-clock sample. Deadline decisions use monotonic time; a wall-clock timestamp
is omitted from the receipt if it cannot be ordered with the recorded window.

The selector does not prove correctness or that the development checker ran.
The frozen selected source must pass the independent judge. A host-only path is
not a security boundary unless actual model tools cannot read or write it. The
separately versioned configuration must not be treated as protocol-qualified until
the real solver tool boundary, provider access, bounded resources, checkpoint
lifecycle, receipt producer, independent verifier and reporting pass the acceptance
tests. A fake adapter or an isolated regrade alone does not qualify Codex or another
live provider. The test build deliberately marks every host-mode result invalid for
its strict report, retaining the independently regraded score as provisional evidence.

`examples-host-checkpoint.json` is a template, not a runnable campaign: set the
exact native Codex executable, dedicated Codex home and qualified version. Host
mode requires an output on tmpfs, no more than 24 attempts, and available tmpfs
space of 1.25 GiB per planned attempt at preparation. It uses a systemd user
scope with 1 GiB memory, 64 processes and one CPU, plus a workspace-only Codex
profile; setup runs a no-model sandbox preflight. Campaign data remains on tmpfs
and must be preserved to durable storage by the operator. A preflight success
does not attest a subsequent model session. Host-mode `run` currently fails before
model dispatch; the historical `run` path can still contact a provider and incur usage.
