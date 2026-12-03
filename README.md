# Solo VLIW benchmark

Compare coding models on the same frozen VLIW optimization task. Each attempt
runs one model alone with the same harness prompt and a ten-minute limit. The
same tests check correctness and measure VLIW cycles; fewer cycles are better.

The default campaign runs four reasoning tiers with three independent attempts
per tier. The solo preset uses zero workers; the Codex adapter disables native
multi-agent delegation and audits the resulting session. The underlying runner
still supports other configurations. The default example focuses on solo attempts.

## Run the benchmark

Requirements: Linux, Rust 1.75+, Python 3 and the selected model adapter. Build
and run the local tests; these do not launch models:

```sh
cargo test --locked
cargo build --locked
```

Review `examples-compare.json` and set the same installed Codex CLI version for
both models. It has two attempts, so the solver windows total up to 20 minutes;
setup and grading are additional. Increase `repeats` when you need a median.
The pricing values are API-equivalent estimates, not a bill.

Plan and prepare without calling a model. Preparation seals the configuration,
execution order, challenge, runner, and adapter binaries:

```sh
target/debug/harness-bench plan examples-compare.json solo challenges/vliw.json
target/debug/harness-bench prepare examples-compare.json solo challenges/vliw.json /tmp/my-vliw-comparison
```

Only `run` calls the models:

```sh
target/debug/harness-bench run /tmp/my-vliw-comparison
target/debug/harness-bench report /tmp/my-vliw-comparison
```

The report includes each attempt's recorded input, cached-input and output
tokens and their base-rate API equivalent. If the session is interrupted, the
recorded usage and equivalent are lower bounds. They are not billed charges.
A campaign can start only once. The two comparison attempts run sequentially
on the same host; the runner does not reserve identical CPU or
memory availability. It records the selected checkpoint in the agent workspace,
so its selection provenance is not independently attested.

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

## Liquid Inference solo setup

The `liquid-solo.json` preset selects the streaming Chat Completions adapter
and a pinned provider, deployment, and precision. It runs one solo attempt
with the frozen VLIW judge, up to 600 seconds, 500 added lines, and the
configured per-attempt dollar cap.

Build with `cargo build --locked` and use the resulting
`target/debug/harness-bench` to plan and prepare the preset. The normal
`run` command requires both `VLIW_LIQUID_ENABLE_PAID=1` and a private
`LIQUID_API_KEY` for Liquid execution. `liquid-reconcile CAMPAIGN` updates
known receipts and reports actual charges separately from estimated costs.
The older `liquid_codex` adapter remains readable for reconciliation.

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

Reports retain individual scores, validity, observed time and accounting.

The optional [experimental verifier guide](protocol/verifier-guide.md) and
[proposed protocol](protocol/solo-vliw-v1.md) describe stronger checks. The
basic comparison is not certified against that protocol.

## Attribution and license

The Rust runner originated in the Apache-2.0-licensed
[yevhenx33/harness](https://github.com/yevhenx33/harness) project; see `LICENSE`.
The embedded fixtures are from [Anthropic's original performance take-home](https://github.com/anthropics/original_performance_takehome),
pinned to commit `5452f74bd977807ac2e74f3d29432b9df6f25197`. Their original
README and attribution are retained in the manifest. That commit contains no
standalone license file; the runner's license does not relicense those fixtures.
