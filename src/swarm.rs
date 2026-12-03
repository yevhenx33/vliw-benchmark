use super::*;
use std::{
    io::Read,
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    thread,
};

pub const MAILBOX: &str = ".swarm";
const EXTENDED_SECONDS: u64 = 5400;
const SOLVERS: usize = 3;
const MAX_SOURCE: usize = 1_048_576;
const MAX_NOTE: usize = 8_192;
const MAX_MAILBOX_ENTRIES: usize = 1024;

pub fn validate(config: &Config, challenge: &Challenge, workers: &[usize]) -> Result<()> {
    require(
        config.api_funded
            && matches!(config.seconds, 1800 | EXTENDED_SECONDS)
            && config.repeats as usize == SOLVERS
            && config.parallelism == SOLVERS
            && workers == [0]
            && config.tiers == ["light"]
            && config.models.len() == 1
            && config.models[0].id == "gpt-6.2-sol"
            && config.models[0].tiers.get("light").map(String::as_str) == Some("low")
            && config.models[0].service_tier.is_none()
            && config.solver_memory_gib.is_none()
            && challenge.added_lines_per_candidate.is_none(),
        "VLIW swarm requires three uncapped 30- or 90-minute Standard Sol Low sessions with default memory",
    )
}

pub fn schedule(seconds: u64) -> Value {
    let reviews = milestones(seconds);
    json!({"solver_wall_seconds":seconds,"finding_deadlines_seconds":reviews.map(|review| review.end),
        "expected_findings":SOLVERS * 2,"added_lines_per_candidate":null,"coordinator_model_calls":0})
}

#[derive(Clone, Copy)]
struct Review {
    minute: u64,
    start: u64,
    end: u64,
}

impl Review {
    fn finding_file(self) -> String {
        format!("finding-{}.json", self.minute)
    }

    fn snapshot_file(self) -> String {
        format!("minute-{}.json", self.minute)
    }
}

fn milestones(seconds: u64) -> [Review; 2] {
    let interval = seconds / 3;
    // Keep distinct names when the integration fixture runs on a subminute clock.
    let minutes = (interval / 60).max(1);
    [1, 2].map(|step| Review {
        minute: step * minutes,
        start: (step - 1) * interval,
        end: step * interval,
    })
}

pub struct Clock {
    pub epoch: u128,
    pub deadline: Instant,
    pub board: PathBuf,
    start: Instant,
    seconds: u64,
}

impl Clock {
    fn new(board: PathBuf, seconds: u64) -> Self {
        let start = Instant::now();
        Self {
            epoch: epoch_ns(),
            deadline: start + Duration::from_secs(seconds),
            board,
            start,
            seconds,
        }
    }

    fn epoch_at(&self, seconds: u64) -> u128 {
        self.epoch + u128::from(seconds) * 1_000_000_000
    }

    pub fn instructions(&self, cell: &Cell) -> Result<String> {
        let [first, second] = milestones(self.seconds);
        let direction = if self.seconds == EXTENDED_SECONDS {
            match cell.repeat {
                1 => "Start with data movement and scratch pressure. Look for changes to gathers, cached lookups or layout that a peer can reproduce.",
                2 => "Start with computation and representation. Look for reusable hash, index or value transformations and record their correctness assumptions.",
                3 => "Start with scheduling. At board reviews, take first responsibility for testing a promising combination, if one exists. Compare it with both parent candidates and keep optimizing your own candidate when a combination has little promise.",
                _ => return Err("unexpected solver in extended swarm".into()),
            }
        } else {
            ""
        };
        Ok(format!(
            r#"
VLIW swarm. Your solver ID is {id}. Spend the full {seconds} seconds actively improving the lowest correct cycle count. You own your local search and may change direction at any time. Stay in this session until the deadline.
{direction}

Use {runner:?} swarm-check in this workspace instead of invoking dev_check.py directly for submissions. It runs the supplied public checker and archives the exact source on each promotion. Call it as soon as each improvement is ready. It prints the archived SHA-256. Scratch notes may go in .swarm/local.md. Only the supplied standalone kernel may be submitted.

Post at the {first_minute}- and {second_minute}-minute milestones. Save a useful draft as soon as you have one so a long checker run cannot cause a missed post. Create .swarm/{first_finding} or .swarm/{second_finding} via a temporary file and atomic rename, and update the relevant draft before the deadline. Each JSON object needs a short "tried", "result", and "reproduce" string. Include failed tests when useful. Optionally add "candidate_sha256" with one of your archived hashes, and "used_peer_findings" with an array of peer finding IDs you acted on. The coordinator closes each post slot at the milestone and publishes {board:?}/{first_snapshot} or {second_snapshot} for everyone. Keep working through both milestones and check the published snapshot at your next natural break. You may use, combine, answer, or set aside the findings. The snapshot points to any shared source copies inside the same read-only board.

For a submitted candidate, optionally write .swarm/lineage-<sha256>.json with a "parents" array of your base and any peer candidate hashes, a "used_peer_findings" array of finding IDs, and a short "change" string. Record attribution while you work, before the final deadline. Other workspaces and the coordinator state are private. Only the published board is shared.
"#,
            id = cell.id,
            runner = std::env::current_exe()?,
            board = self.board,
            seconds = self.seconds,
            first_minute = first.minute,
            second_minute = second.minute,
            first_finding = first.finding_file(),
            second_finding = second.finding_file(),
            first_snapshot = first.snapshot_file(),
            second_snapshot = second.snapshot_file(),
        ))
    }
}

// A descriptor anchors mailbox reads to the directory created by the runner.
// All reads reject links and special files and enforce independent byte limits.
struct Mailbox(fs::File);

struct Entry {
    bytes: Vec<u8>,
    stamp: u128,
}

impl Mailbox {
    fn open(path: &Path) -> Result<Self> {
        Ok(Self(
            fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(path)?,
        ))
    }

    fn path(&self) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", self.0.as_raw_fd()))
    }

    fn read(&self, name: &str, limit: usize) -> Result<Option<Entry>> {
        read_entry(&self.path().join(name), limit)
    }
}

fn changed(meta: &fs::Metadata) -> u128 {
    meta.ctime() as u128 * 1_000_000_000 + meta.ctime_nsec() as u128
}

fn read_entry(path: &Path, limit: usize) -> Result<Option<Entry>> {
    let file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let before = file.metadata()?;
    require(
        before.is_file() && before.nlink() == 1 && before.len() <= limit as u64,
        "invalid swarm file type or size",
    )?;
    let mut bytes = Vec::new();
    (&file).take(limit as u64 + 1).read_to_end(&mut bytes)?;
    require(
        bytes.len() <= limit && changed(&before) == changed(&file.metadata()?),
        "swarm file changed during capture",
    )?;
    Ok(Some(Entry {
        bytes,
        stamp: changed(&before),
    }))
}

fn as_sha(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub fn check_candidate() -> Result<()> {
    let work = std::env::current_dir()?;
    let dir = work.join(MAILBOX);
    Mailbox::open(&dir)?;
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(dir.join("checker.lock"))?;
    require(
        lock.metadata()?.is_file(),
        "checker lock must be a regular file",
    )?;
    require(
        unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0,
        "one public check may run at a time in each solver workspace",
    )?;
    let candidate =
        read_entry(&work.join("perf_takehome.py"), MAX_SOURCE)?.ok_or("missing candidate")?;
    let staged = dir.join("checking.py");
    // An interrupted tool call may have left a staged file behind.
    if let Err(error) = fs::remove_file(&staged) {
        if error.kind() != std::io::ErrorKind::NotFound {
            return Err(error.into());
        }
    }
    let outcome = (|| -> Result<()> {
        use std::io::Write;
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staged)?
            .write_all(&candidate.bytes)?;
        let checked = Command::new("/usr/bin/python3")
            .args(["dev_check.py", ".swarm/checking.py"])
            .current_dir(&work)
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .output()?;
        require(
            checked.status.success(),
            &format!(
                "public check failed: {}",
                String::from_utf8_lossy(&checked.stderr)
            ),
        )?;
        let mut result: Value = serde_json::from_slice(&checked.stdout)?;
        if result["correct"] == true && result["promoted"] == true {
            let sha = hash(&candidate.bytes);
            require(
                load::<Value>(&work.join("selected.json"))?["sha256"] == sha
                    && plain_bytes(&staged)? == candidate.bytes,
                "public promotion does not match the staged source",
            )?;
            let archived = dir.join(format!("candidate-{sha}.py"));
            if !archived.exists() {
                fs::rename(&staged, &archived)?;
            }
            result["archived_sha256"] = json!(sha);
        }
        println!("{}", result);
        Ok(())
    })();
    match fs::remove_file(&staged) {
        Ok(()) => outcome,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => outcome,
        Err(error) => outcome.and(Err(error.into())),
    }
}

fn receipt_stamp(receipt: &Value) -> Option<u128> {
    receipt["promoted_at_unix_ns"]
        .as_u64()
        .map(u128::from)
        .or_else(|| receipt["promoted_at_unix_ns"].as_str()?.parse().ok())
}

pub fn selected_receipt(
    work: &Path,
    ch: &Challenge,
    bytes: &[u8],
    epoch: u128,
    seconds: u64,
) -> Value {
    let end = epoch + u128::from(seconds) * 1_000_000_000;
    (|| {
        let receipt = read_entry(&work.join(&ch.receipt), MAX_NOTE).ok()??;
        let selected = read_entry(&work.join(&ch.submission), MAX_SOURCE).ok()??;
        if receipt.stamp < epoch
            || receipt.stamp > end
            || selected.stamp < epoch
            || selected.stamp > end
            || selected.bytes != bytes
        {
            return None;
        }
        let receipt: Value = serde_json::from_slice(&receipt.bytes).ok()?;
        let submitted = receipt_stamp(&receipt)?;
        (submitted >= epoch && submitted <= end && receipt["sha256"] == hash(bytes))
            .then_some(receipt)
    })()
    .unwrap_or(Value::Null)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Finding {
    tried: String,
    result: String,
    reproduce: String,
    candidate_sha256: Option<String>,
    #[serde(default)]
    used_peer_findings: Vec<String>,
}

struct Lane<'a> {
    cell: &'a Cell,
    mailbox: Mailbox,
}

fn capture_candidate(
    mailbox: &Mailbox,
    sha: &str,
    start: u128,
    end: u128,
) -> Result<Option<Entry>> {
    require(as_sha(sha), "invalid candidate digest")?;
    let Some(entry) = mailbox.read(&format!("candidate-{sha}.py"), MAX_SOURCE)? else {
        return Ok(None);
    };
    require(hash(&entry.bytes) == sha, "candidate digest mismatch")?;
    Ok((entry.stamp >= start && entry.stamp <= end).then_some(entry))
}

fn finding(clock: &Clock, lane: &Lane<'_>, review: Review) -> Result<Value> {
    let Some(entry) = lane.mailbox.read(&review.finding_file(), MAX_NOTE)? else {
        return Ok(json!({"status":"missing"}));
    };
    let start = clock.epoch_at(review.start);
    let end = clock.epoch_at(review.end);
    if entry.stamp < start || entry.stamp > end {
        return Ok(
            json!({"status": if entry.stamp > end {"late"} else {"early"},
            "posted_unix_ns":entry.stamp.to_string()}),
        );
    }
    let note: Finding = serde_json::from_slice(&entry.bytes)?;
    require(
        [&note.tried, &note.result, &note.reproduce]
            .iter()
            .all(|s| !s.trim().is_empty()),
        "finding requires tried, result and reproduce",
    )?;
    let shared = if let Some(sha) = &note.candidate_sha256 {
        match capture_candidate(&lane.mailbox, sha, clock.epoch, entry.stamp) {
            Ok(Some(candidate)) => {
                let name = format!("candidate-{sha}.py");
                if !clock.board.join(&name).exists() {
                    fs::write(clock.board.join(&name), candidate.bytes)?;
                }
                json!({"file":name,"sha256":sha})
            }
            Ok(None) => json!({"error":"checkpoint unavailable at post time"}),
            Err(error) => json!({"error":error.to_string()}),
        }
    } else {
        Value::Null
    };
    Ok(
        json!({"status":"on_time","posted_unix_ns":entry.stamp.to_string(),"finding":note,"shared_candidate":shared}),
    )
}

fn publish(clock: &Clock, lanes: &[Lane<'_>], review: Review) -> Result<Value> {
    let posts: Vec<_> = lanes
        .iter()
        .map(|lane| {
            let mut value = finding(clock, lane, review)
                .unwrap_or_else(|error| json!({"status":"invalid","error":error.to_string()}));
            value["solver"] = json!(lane.cell.id);
            value["id"] = json!(format!("{}@{}", lane.cell.id, review.minute));
            value
        })
        .collect();
    let mut snapshot = json!({"deadline_seconds":review.end,"deadline_unix_ns":clock.epoch_at(review.end).to_string(),
        "posts":posts});
    save(&clock.board.join(review.snapshot_file()), &snapshot)?;
    snapshot["published_unix_ns"] = json!(epoch_ns().to_string());
    Ok(snapshot)
}

fn coordinate(clock: &Clock, lanes: &[Lane<'_>]) -> Vec<Value> {
    let mut snapshots = vec![];
    for review in milestones(clock.seconds) {
        let due = clock.start + Duration::from_secs(review.end);
        while !adapters::cancelled() && !adapters::spend_stopped() && Instant::now() < due {
            thread::sleep(
                Duration::from_millis(100).min(due.saturating_duration_since(Instant::now())),
            );
        }
        if adapters::cancelled() || adapters::spend_stopped() {
            break;
        }
        snapshots.push(publish(clock, lanes, review).unwrap_or_else(
            |error| json!({"deadline_seconds":review.end,"error":error.to_string()}),
        ));
    }
    snapshots
}

struct Submission {
    sha: String,
    entry: Entry,
    lineage: Option<Value>,
}

fn archived_digests(lane: &Lane<'_>) -> Result<Vec<String>> {
    let mut digests = vec![];
    for (index, entry) in fs::read_dir(lane.mailbox.path())?.enumerate() {
        require(
            index < MAX_MAILBOX_ENTRIES,
            "swarm mailbox entry limit exceeded",
        )?;
        let entry = entry?;
        let name = entry.file_name();
        let Some(sha) = name
            .to_str()
            .and_then(|s| s.strip_prefix("candidate-"))
            .and_then(|s| s.strip_suffix(".py"))
        else {
            continue;
        };
        digests.push(sha.to_owned());
    }
    digests.sort_unstable();
    Ok(digests)
}

fn lineage(clock: &Clock, lane: &Lane<'_>, sha: &str) -> Option<Value> {
    lane.mailbox
        .read(&format!("lineage-{sha}.json"), MAX_NOTE)
        .ok()
        .flatten()
        .filter(|entry| (clock.epoch..=clock.epoch_at(clock.seconds)).contains(&entry.stamp))
        .and_then(|entry| serde_json::from_slice::<Value>(&entry.bytes).ok())
        .filter(Value::is_object)
}

fn audit_lane(
    clock: &Clock,
    lane: &Lane<'_>,
    root: &Path,
    ch: &Challenge,
    outcome: std::result::Result<Solved, String>,
    verification: &mut BTreeMap<String, Value>,
    isolated: bool,
) -> Result<Value> {
    let dir = root.join(&lane.cell.id);
    let (mut record, mut failures, selected) = match outcome {
        Ok(solved) => (solved.record, solved.failures, Some(solved.artifact)),
        Err(error) => (
            json!({"cell":lane.cell,"infrastructure_failure":true,"error":error,
            "execution":load::<Value>(&dir.join("execution.json")).ok(),
            "accounting":load::<Value>(&dir.join("accounting.json")).ok()}),
            vec![error],
            None,
        ),
    };

    let planned_end = clock.epoch_at(clock.seconds);
    let capture_end = if record["execution"]["stop"] == "spend_limit" {
        record["execution"]["cutoff_epoch_ns"]
            .as_str()
            .and_then(|stamp| stamp.parse::<u128>().ok())
            .ok_or("missing spend stop timestamp")?
            .min(planned_end)
    } else {
        planned_end
    };
    let digests = archived_digests(lane).unwrap_or_else(|error| {
        failures.push(format!("mailbox audit failed: {error}"));
        vec![]
    });
    let mut issues = vec![];
    let mut source = digests.into_iter().filter_map(|sha| {
        match capture_candidate(&lane.mailbox, &sha, clock.epoch, capture_end) {
            Ok(Some(entry)) => Some(Submission {
                lineage: lineage(clock, lane, &sha),
                sha,
                entry,
            }),
            Ok(None) => {
                issues.push(format!(
                    "{sha}: archive outside the submission window or disappeared"
                ));
                None
            }
            Err(error) => {
                issues.push(format!("{sha}: {error}"));
                None
            }
        }
    });
    // A promotion may have written its receipt just before cutoff while
    // its archive rename was still pending.
    let mut fallback = selected
        .zip(receipt_stamp(&record["receipt"]).filter(|&stamp| stamp <= capture_end))
        .map(|(bytes, stamp)| {
            let sha = hash(&bytes);
            Submission {
                lineage: lineage(clock, lane, &sha),
                sha,
                entry: Entry { bytes, stamp },
            }
        });

    let mut scored = vec![];
    let mut best: Option<(f64, u128, Value)> = None;
    while let Some(submitted) = source.next().or_else(|| fallback.take()) {
        let Submission {
            sha,
            entry,
            lineage,
        } = submitted;
        if fallback
            .as_ref()
            .is_some_and(|candidate| candidate.sha == sha)
        {
            fallback = None;
        }
        let grade = verification.entry(sha.clone()).or_insert_with(|| {
            let started = epoch_ns();
            let mut value = if adapters::cancelled() {
                json!({"correct":false,"error":"grading skipped after cancellation"})
            } else {
                grade_with_boundary(
                    ch,
                    &dir.join("judge"),
                    &root.join("verification").join(&sha),
                    &entry.bytes,
                    isolated,
                )
                .unwrap_or_else(|error| json!({"correct":false,"error":error.to_string()}))
            };
            value["started_unix_ns"] = json!(started.to_string());
            value["completed_unix_ns"] = json!(epoch_ns().to_string());
            value
        });
        let elapsed = (entry.stamp - clock.epoch) as f64 / 1e9;
        let scored_candidate = json!({"sha256":sha,"submitted_unix_ns":entry.stamp.to_string(),
            "elapsed_seconds":elapsed,"lineage":lineage,"grading":grade});
        if let Some(score) = grade["score"].as_f64().filter(|_| grade["correct"] == true) {
            if best.as_ref().map_or(true, |(old, stamp, _)| {
                score < *old || (score == *old && entry.stamp < *stamp)
            }) {
                best = Some((score, entry.stamp, scored_candidate.clone()));
            }
        }
        scored.push(scored_candidate);
    }
    scored.sort_by(|a, b| {
        a["elapsed_seconds"]
            .as_f64()
            .unwrap()
            .total_cmp(&b["elapsed_seconds"].as_f64().unwrap())
    });
    if best.is_none() {
        failures.push("no eligible submission passed the independent judge".into());
    }
    record["valid"] = json!(failures.is_empty());
    record["failures"] = json!(failures);
    record["submission_issues"] = json!(issues);
    record["submissions"] = json!(scored);
    record["late_findings"] = json!(milestones(clock.seconds)
        .into_iter()
        .filter_map(|review| {
            let entry = lane.mailbox.read(&review.finding_file(), MAX_NOTE).ok()??;
            (entry.stamp > clock.epoch_at(review.end))
                .then(|| json!({"minute":review.minute,"posted_unix_ns":entry.stamp.to_string()}))
        })
        .collect::<Vec<_>>());
    record["best"] = json!(best.map(|(_, _, result)| result));
    record["throttling"] = adapters::throttling(&dir);
    Ok(record)
}

pub fn run(root: &Path, plan: &Plan, key: Option<&str>) -> Result<()> {
    let root = fs::canonicalize(root)?;
    let root = root.as_path();
    let board = root.join("board");
    lab::private_dir(&board)?;
    let mut solvers = vec![];
    let mut lanes = vec![];
    for cell in &plan.cells {
        require(cell.unavailable.is_none(), "swarm solver unavailable")?;
        let solver = prepare_solver(root, plan, cell)?;
        let mailbox = solver.work.join(MAILBOX);
        lab::private_dir(&mailbox)?;
        lanes.push(Lane {
            cell,
            mailbox: Mailbox::open(&mailbox)?,
        });
        solvers.push(solver);
    }
    require(!adapters::cancelled(), "cancelled before swarm launch")?;
    let clock = Clock::new(board, plan.config.seconds);
    save(
        &root.join("swarm-clock.json"),
        &json!({"started_unix_ns":clock.epoch.to_string(),"schedule":schedule(clock.seconds)}),
    )?;
    let (outcomes, snapshots) = thread::scope(|scope| {
        let clock = &clock;
        let lanes = &lanes;
        let board = scope.spawn(move || coordinate(clock, lanes));
        let outcomes = solvers
            .into_iter()
            .zip(lanes)
            .map(|(solver, lane)| {
                scope.spawn(move || {
                    solve(solver, plan, lane.cell, key, Some(clock))
                        .map_err(|error| error.to_string())
                })
            })
            .collect::<Vec<_>>();
        let outcomes = outcomes
            .into_iter()
            .map(|handle| {
                handle
                    .join()
                    .unwrap_or_else(|_| Err("solver thread panicked".into()))
            })
            .collect::<Vec<_>>();
        let snapshots = board
            .join()
            .unwrap_or_else(|_| vec![json!({"error":"coordinator thread panicked"})]);
        (outcomes, snapshots)
    });
    save(&root.join("swarm-board.json"), &snapshots)?;
    let mut verification = BTreeMap::new();
    for (lane, outcome) in lanes.iter().zip(outcomes) {
        let record = audit_lane(
            &clock,
            lane,
            root,
            &plan.challenge,
            outcome,
            &mut verification,
            key.is_some(),
        )?;
        save(&root.join(format!("{}.json", lane.cell.id)), &record)?;
    }
    Ok(())
}

fn usage_totals(plan: &Plan, rows: &[Value]) -> Value {
    const KEYS: [&str; 6] = [
        "input_tokens",
        "cached_input_tokens",
        "cache_write_input_tokens",
        "output_tokens",
        "reasoning_output_tokens",
        "total_tokens",
    ];
    let recorded: BTreeMap<_, _> = KEYS
        .into_iter()
        .map(|key| {
            let count = rows
                .iter()
                .flat_map(|r| r["accounting"]["contexts"].as_array().into_iter().flatten())
                .filter_map(|c| c["usage"][key].as_u64())
                .reduce(|a, b| a.saturating_add(b));
            (key, count)
        })
        .collect();
    let complete = rows.iter().all(|r| {
        r["accounting"]["usage_complete"] == true && r["accounting"]["settings_valid"] == true
    });
    let estimated = plan.config.models[0].pricing.as_ref().and_then(|pricing| {
        rows.iter()
            .flat_map(|r| r["accounting"]["contexts"].as_array().into_iter().flatten())
            .filter_map(|c| {
                let usage = &c["usage"];
                let input = usage["input_tokens"].as_u64()?;
                let cached = usage["cached_input_tokens"].as_u64()?;
                let output = usage["output_tokens"].as_u64()?;
                Some(
                    (input.checked_sub(cached)? as f64 * pricing.input_per_million
                        + cached as f64 * pricing.cached_per_million
                        + output as f64 * pricing.output_per_million)
                        / 1e6,
                )
            })
            .reduce(|a, b| a + b)
    });
    json!({"recorded":recorded,"usage_complete":complete,"estimated_standard_cost_usd":estimated,
        "cost_basis":if complete {"recorded complete usage"} else {"recorded usage only; may omit in-flight work"},
        "billed_cost_usd":null})
}

pub fn report(root: &Path, plan: &Plan) -> Result<Value> {
    let rows = plan
        .cells
        .iter()
        .map(|cell| {
            let path = root.join(format!("{}.json", cell.id));
            if path.exists() {
                load(&path)
            } else {
                Ok(json!({"cell":cell,"unfinished":true}))
            }
        })
        .collect::<Result<Vec<Value>>>()?;
    let snapshots = if root.join("swarm-board.json").exists() {
        load::<Vec<Value>>(&root.join("swarm-board.json"))?
    } else {
        vec![]
    };
    let posted = snapshots
        .iter()
        .flat_map(|s| s["posts"].as_array().into_iter().flatten())
        .filter(|p| p["status"] == "on_time")
        .count();
    let mut verified = rows
        .iter()
        .filter(|r| r["valid"] == true)
        .flat_map(|r| {
            r["submissions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|v| v["grading"]["correct"] == true)
                .map(|v| (r["cell"]["id"].clone(), v))
        })
        .collect::<Vec<_>>();
    verified.sort_by(|(_, a), (_, b)| {
        a["elapsed_seconds"]
            .as_f64()
            .unwrap()
            .total_cmp(&b["elapsed_seconds"].as_f64().unwrap())
    });
    let mut progression = vec![];
    let mut best_score = f64::INFINITY;
    for (solver, candidate) in verified {
        if let Some(score) = candidate["grading"]["score"]
            .as_f64()
            .filter(|&s| s < best_score)
        {
            best_score = score;
            progression.push(
                json!({"solver":solver,"score":score,"elapsed_seconds":candidate["elapsed_seconds"],
                "sha256":candidate["sha256"],"lineage":candidate["lineage"],
                "submitted_unix_ns":candidate["submitted_unix_ns"],
                "judge_completed_unix_ns":candidate["grading"]["completed_unix_ns"]}),
            );
        }
    }
    let expected = SOLVERS * 2;
    let finished = rows.iter().all(|r| r["unfinished"] != true);
    let full_window = rows.iter().all(|r| r["execution"]["stop"] == "deadline");
    let stopped_for_spend = rows.iter().any(|r| r["execution"]["stop"] == "spend_limit");
    let valid = rows.iter().all(|r| r["valid"] == true);
    Ok(
        json!({"schema_version":1,"challenge":plan.challenge.id,"experiment":"vliw-swarm","finished":finished,
        "all_solvers_reached_cutoff":full_window,"stopped_for_spend":stopped_for_spend,"all_solvers_valid":valid,"schedule":schedule(plan.config.seconds),
        "board":{"expected":expected,"on_time":posted,"complete":posted == expected,"snapshots":snapshots},
        "best_verified":progression.last(),"verified_progression":progression,"usage":usage_totals(plan, &rows),
        "solvers":rows}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extended_plan_teaches_the_same_reviews_that_the_board_publishes() {
        let config: Config = serde_json::from_str(include_str!("../lab-vliw-swarm.json")).unwrap();
        let mut challenge: Challenge =
            serde_json::from_str(include_str!("../challenges/vliw.json")).unwrap();
        assert!(validate(&config, &challenge, &[0]).is_err());
        challenge.added_lines_per_candidate = None;
        validate(&config, &challenge, &[0]).unwrap();

        let clock = Clock::new(PathBuf::from("fixture-board"), config.seconds);
        assert_eq!(
            schedule(config.seconds)["finding_deadlines_seconds"],
            json!([1800, 3600])
        );
        assert_eq!(
            schedule(1800)["finding_deadlines_seconds"],
            json!([600, 1200])
        );
        let expected = [
            "data movement",
            "computation and representation",
            "Start with scheduling",
        ];
        for cell in cells(&config, "vliw-swarm") {
            let prompt = clock.instructions(&cell).unwrap();
            assert!(prompt.contains(expected[cell.repeat as usize - 1]));
            for review in milestones(config.seconds) {
                assert!(prompt.contains(&review.finding_file()));
                assert!(prompt.contains(&review.snapshot_file()));
            }
            assert!(prompt.contains("5400 seconds"));
            assert!(!prompt.contains("minute-10.json"));
        }
        let [first, second] = milestones(config.seconds);
        assert_eq!(first.snapshot_file(), "minute-30.json");
        assert_eq!(second.snapshot_file(), "minute-60.json");
        assert_eq!(second.start, first.end);
    }
}
