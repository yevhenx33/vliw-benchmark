# Solo VLIW benchmark

Compare coding models on a frozen VLIW optimization challenge. Each attempt
uses one agent, a 600-second solver budget and an independent correctness and
cycle-count judge. Lower verified VLIW cycles are better.

The default campaign runs four reasoning tiers with three independent attempts
per tier. The solo preset uses zero workers; the Codex adapter disables native
multi-agent delegation and audits the resulting session. The underlying runner
still supports other configurations. The default example focuses on solo attempts.

## Run the benchmark

Requirements: Linux, Rust 1.75+, Python 3 and the selected model adapter. Build
and run the local tests; these do not launch models:

```sh
CARGO_TARGET_DIR=/tmp/vliw-benchmark-build cargo test --locked
CARGO_TARGET_DIR=/tmp/vliw-benchmark-build cargo build --locked
```

Review `examples.json` before use: the included model version and rates are
historical snapshots. Configure the installed CLI version, model, effort mapping
and appropriate pricing. `light` maps to the model's `low` effort in the
example. Model access and provider behavior are not established by a plan.
Credentials remain in the model CLI, not the configuration or repository.

Plan and freeze a solo campaign without contacting a model:

```sh
/tmp/vliw-benchmark-build/debug/harness-bench plan examples.json solo challenges/vliw.json
/tmp/vliw-benchmark-build/debug/harness-bench prepare examples.json solo challenges/vliw.json /tmp/my-benchmark
```

`prepare` requires a new directory and seals configuration, execution order,
challenge, runner and adapter hashes. The default plan is 12 attempts and up to
2 solver hours, excluding preparation and grading. Reduce `tiers` or `repeats`
to narrow the campaign. An unavailable model or effort is reported explicitly.

Only `run` contacts models and incurs usage. After reviewing the plan and costs:

```sh
/tmp/vliw-benchmark-build/debug/harness-bench run /tmp/my-benchmark
/tmp/vliw-benchmark-build/debug/harness-bench report /tmp/my-benchmark
```

Attempts run sequentially in a shuffled block per repeat, without grading
overlap. A started marker prevents accidental replay; interrupted campaigns
retain unfinished cells and do not resume automatically. Failures remain in the
report. A retry requires a new campaign and its cost remains attributable to the
experiment. Remove an owned campaign directory only after preserving the results
needed for recovery.

## Parallel API lab

`lab-sol-astra.json` defines **24 independent solo attempts** with GPT‑6.2 Sol
and Astra at low, medium, high and extra-high reasoning, three repeats per
tier, and 600 seconds per attempt. The plan starts at two slots. The runner
waits for every solver in a wave to stop before grading and admitting the next
wave. An infrastructure failure stops new waves after the current wave is
recorded. Each attempt has a private Codex home and an isolated judge. Each
scope has a one-CPU quota, a 64-task limit and a default memory limit of 1 GiB.
An API-funded plan can set `solver_memory_gib` from 1 to 4 for its solver scope.

On `rld-vps`, the lab preset pins the native Codex 0.169.1 executable. On
other hosts, set both model entries to the same absolute native executable
path and matching version before preparing a plan. API lab execution requires
Linux, a systemd user manager, Bubblewrap and system Python 3.

Check the 24-attempt plan and run the API key isolation and VLIW judge probes
locally. These commands make no model requests and require no API key.

```bash
cargo test --locked --offline
cargo build --locked --offline --release
bench=target/release/harness-bench
"$bench" plan lab-sol-astra.json solo challenges/vliw.json
mkdir -p campaigns
"$bench" prepare lab-sol-astra.json solo challenges/vliw.json campaigns/sol-astra-first
"$bench" check-api campaigns/sol-astra-first
```

To install a dedicated OpenAI project key, run this in your SSH terminal on
`rld-vps` as the user that will run the campaign. Paste the value at the
hidden prompt. The credential stays outside the checkout.

```bash
(
  set +x
  umask 077
  lab_key_dir="$HOME/.config/vliw-lab"
  install -d -m 700 -- "$lab_key_dir" || exit 1
  read -rsp 'OpenAI project API key: ' vliw_lab_key && printf '\n' || exit 1
  [[ "$vliw_lab_key" == sk-?* ]] || exit 1
  set -C
  printf '%s\n' "$vliw_lab_key" > "$lab_key_dir/openai-api-key"
)
```

Once the campaign spend is approved, the explicit paid entry point is
`harness-bench run-api CAMPAIGN KEY_FILE`. The ordinary `run` command rejects
an API-funded plan. `run-api` validates the private file and repeats the
offline preflight before dispatch. A campaign's started marker prevents
accidental replay. A changed binary or concurrency setting requires a newly
prepared plan. The price table is for API-equivalent reporting. Budget
approval is a prerequisite for execution and the runner does not meter a
dollar ceiling. Use `report CAMPAIGN` for all groups and per-cell JSON for
the result, checkpoint timeline and recorded tokens.

### VLIW swarm experiment card

`lab-vliw-swarm.json` schedules three GPT-6.2 Sol Low sessions on the default
tier under one 90-minute clock. The objective is the lowest independently
verified cycle count. All three start from the pristine VLIW kernel in
private workspaces. The pinned judge accepts candidates with any added-line
count, subject to the existing 1 MiB source-file limit.

| Owner | Initial direction |
| --- | --- |
| Agent 1 | Data movement and scratch pressure |
| Agent 2 | Computation and representation |
| Agent 3 | Scheduling and testing promising combinations of peer changes |
| Coordinator | Shared clock, board snapshots, submission records and judge dispatch |

Solvers can change direction and submit promoted candidates throughout the
window. The coordinator publishes common, read-only board snapshots at
minutes 30 and 60. Each solver posts one finding per review and decides what
to reuse. Reviews run while solvers continue working. Candidate submission
closes at minute 90, and independent grading follows.

On `rld-vps` the preset points to a lab-local native Codex 0.169.1 binary,
hash-matched to the solo reference. The plan seals the matching
`codex-code-mode-host` executable alongside the CLI. Use the same runner
executable for preparation, preflight and execution. To qualify a new plan
offline:

```bash
cargo build --locked --offline --release
bench=target/release/harness-bench
"$bench" plan lab-vliw-swarm.json vliw-swarm challenges/vliw.json
"$bench" prepare lab-vliw-swarm.json vliw-swarm challenges/vliw.json campaigns/my-vliw-swarm
"$bench" check-api campaigns/my-vliw-swarm
```

Use a separate campaign directory for each run. Once a run is finished, its
workspace, logs, submissions, and reports are disposable. Keep the pinned
runtime in `campaigns/.vliw-swarm-runtime/native-0.169.1` for future runs.

The swarm preflight exercises shared-board reads, write denial, peer
workspace isolation, and the public checker archive in the actual Codex
sandbox. After solver cutoff, the independent judge replays distinct
on-time submissions. The campaign report includes verified score over
time, self-reported candidate lineage, board timing, and recorded usage and
throttling. A solver uses `swarm-check` to submit and retain each promoted
candidate. The paid launch requires a fresh campaign allowance and a spend
stop threshold for the longer window.

## How it works

The challenge manifest contains public starting files, protected fixtures,
checker, independent judge, scoring direction and file hashes. The supplied
version 2 VLIW package uses the original simulator, nine held-out inputs and
eight upstream correctness cases, with portable local checker and judge
adaptations recorded in the manifest's provenance. The agent can add at most
500 lines to its candidate and must select a checkpoint before the deadline.
An explicitly uncapped campaign sets `added_lines_per_candidate` to `null`
when preparing its plan. The same judge, checkpoint deadline, and 1 MiB
source-file limit apply.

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

## Attribution and license

The Rust runner originated in the Apache-2.0-licensed
[yevhenx33/harness](https://github.com/yevhenx33/harness) project; see `LICENSE`.
The embedded fixtures are from [Anthropic's original performance take-home](https://github.com/anthropics/original_performance_takehome),
pinned to commit `5452f74bd977807ac2e74f3d29432b9df6f25197`. Their original
README and attribution are retained in the manifest. That commit contains no
standalone license file; the runner's license does not relicense those fixtures.
