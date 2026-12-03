use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
    process::Command,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
mod adapters;
mod lab;
mod swarm;
mod codex_boundary;
mod cost_reconcile;
mod host_selection;
mod independent;
mod receipt_verify;
mod receipt_export;
mod liquid;
#[cfg(test)]
mod tests;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
fn require(ok: bool, message: &str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(message.into())
    }
}
fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn load<T: serde::de::DeserializeOwned>(p: &Path) -> Result<T> {
    Ok(serde_json::from_slice(&fs::read(p)?)?)
}
fn save(p: &Path, value: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    let temporary = p.with_extension("pending");
    fs::write(&temporary, bytes)?;
    fs::rename(temporary, p)?;
    Ok(())
}
fn epoch_ns() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
}
fn safe(s: &str) -> bool {
    !s.is_empty() && Path::new(s).components().all(|p| matches!(p, Component::Normal(_)))
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Config {
    schema_version: u32,
    seconds: u64,
    repeats: u32,
    #[serde(default = "one_slot", skip_serializing_if = "is_serial")]
    parallelism: usize,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    api_funded: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    vliw_swarm: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    solver_memory_gib: Option<u8>,
    seed: u64,
    tiers: Vec<String>,
    presets: BTreeMap<String, Vec<usize>>,
    models: Vec<Model>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checkpoint_mode: Option<String>,
}
fn one_slot() -> usize {
    1
}
fn is_serial(slots: &usize) -> bool {
    *slots == one_slot()
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Model {
    id: String,
    adapter: String,
    program: String,
    #[serde(default)]
    args: Vec<String>,
    tiers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    unavailable_tiers: BTreeMap<String, String>,
    max_workers: usize,
    #[serde(default)]
    expected_version: Option<String>,
    #[serde(default)]
    codex_home: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    service_tier: Option<String>,
    #[serde(default)]
    pricing: Option<Pricing>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    liquid: Option<liquid::Settings>,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Pricing {
    label: String,
    input_per_million: f64,
    cached_per_million: f64,
    output_per_million: f64,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct FrozenFile {
    path: String,
    text: String,
    sha256: String,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Challenge {
    schema_version: u32,
    id: String,
    version: String,
    prompt: String,
    public_files: Vec<FrozenFile>,
    judge_files: Vec<FrozenFile>,
    protected: Vec<String>,
    candidate: String,
    submission: String,
    receipt: String,
    submission_target: String,
    #[serde(deserialize_with = "Option::deserialize")]
    added_lines_per_candidate: Option<usize>,
    judge_commands: Vec<Vec<String>>,
    judge_seconds: u64,
    score_file: String,
    score_pointer: String,
    direction: String,
    #[serde(default)]
    initial_receipt: Value,
    #[serde(default)]
    provenance: Value,
}
#[derive(Clone, Deserialize, Serialize, PartialEq)]
struct Cell {
    id: String,
    model_index: usize,
    tier: String,
    effort: Option<String>,
    workers: usize,
    repeat: u32,
    unavailable: Option<String>,
}
#[derive(Deserialize, Serialize)]
struct Plan {
    schema_version: u32,
    preset: String,
    config: Config,
    challenge: Challenge,
    cells: Vec<Cell>,
    runner_sha256: String,
    programs: BTreeMap<String, String>,
}
fn validate(config: &Config, challenge: &Challenge, preset: &str) -> Result<()> {
    require(config.schema_version == 1 && challenge.schema_version == 1, "unsupported schema version")?;
    let max_seconds = if config.api_funded { 14_400 } else { 3_600 };
    require((1..=max_seconds).contains(&config.seconds), &format!("solver window must be 1..{max_seconds} seconds"))?;
    require((1..=100).contains(&config.repeats), "repeats must be 1..100")?;
    require(!config.models.is_empty() && !config.tiers.is_empty(), "empty models or tiers")?;
    let workers = config.presets.get(preset).ok_or("unknown preset")?;
    require((1..=48).contains(&config.parallelism), "parallelism must be 1..48")?;
    if let Some(memory) = config.solver_memory_gib {
        require(config.api_funded && (1..=4).contains(&memory),
            "solver_memory_gib must be 1..4 and requires an API-funded plan")?;
    }
    require(!workers.is_empty() && workers.iter().all(|&w| w <= 5), "workers must be 0..5")?;
    require(workers.iter().collect::<BTreeSet<_>>().len() == workers.len(), "duplicate worker count")?;
    require(config.models.iter().map(|m| &m.id).collect::<BTreeSet<_>>().len() == config.models.len(), "duplicate model id")?;
    require(config.tiers.iter().collect::<BTreeSet<_>>().len() == config.tiers.len(), "duplicate tier")?;
    require(config.tiers.iter().all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')), "invalid tier name")?;
    require(config.models.len() * config.tiers.len() * workers.len() * config.repeats as usize <= 10000, "plan exceeds 10000 cells")?;
    if config.api_funded {
        require(lab::supports(challenge), "API-funded judging requires the pinned VLIW challenge and judge contract")?;
    }
    if config.vliw_swarm {
        swarm::validate(config, challenge, workers)?;
    }
    if let Some(mode) = &config.checkpoint_mode {
        require(!config.api_funded && !config.vliw_swarm && config.parallelism == 1, "host checkpoints require a serial non-API campaign")?;
        require(mode == "host_v1" && preset == "solo" && workers == &[0], "host checkpoint mode requires solo workers")?;
        require(config.models.iter().all(|m| m.adapter == "codex_exec"), "host checkpoint mode requires a native Codex adapter")?;
        require(config.models.len() * config.tiers.len() * config.repeats as usize <= 24, "host checkpoint campaign exceeds 24 attempts")?;
        let reference: Challenge = serde_json::from_slice(include_bytes!("../challenges/vliw.json"))?;
        require(serde_json::to_value(challenge)? == serde_json::to_value(reference)?, "host checkpoint mode requires the frozen VLIW reference manifest")?;
        require(config.models.iter().all(|m| m.codex_home.as_ref().is_some_and(|p| Path::new(p).is_absolute())), "host checkpoint mode requires an explicit absolute Codex home")?;
    }
    for m in &config.models {
        require(!m.id.is_empty() && ["codex_exec", "command_v1", "liquid_codex", "liquid_chat"].contains(&m.adapter.as_str()), "unknown adapter or empty model")?;
        liquid::validate(m)?;
        if m.adapter == "liquid_chat" {
            require(config.seconds <= 600 && config.parallelism == 1 && challenge.added_lines_per_candidate.is_some_and(|cap| cap <= 500), "Liquid Chat requires serial execution and is bounded to 600 seconds and 500 added solution lines")?;
        }
        require(m.tiers.values().all(|s| !s.is_empty()), "empty native effort mapping")?;
        require(m.unavailable_tiers.iter().all(|(tier, reason)| config.tiers.contains(tier) && m.tiers.contains_key(tier) && !reason.trim().is_empty() && reason.len() <= 512), "unavailable tiers require a known native effort and a bounded reason")?;
        require(m.max_workers <= 5 && (m.adapter != "codex_exec" || m.args.is_empty()), "invalid adapter arguments")?;
        if let Some(service_tier) = &m.service_tier {
            require(config.api_funded && m.adapter == "codex_exec" && service_tier == "fast",
                "explicit Fast mode requires an API-funded Codex campaign")?;
        }
        if config.api_funded {
            require(workers == &[0] && m.adapter == "codex_exec" && m.codex_home.is_none() && m.expected_version.is_some(),
                "API-funded campaigns require solo Codex models with a pinned version and private session state")?;
        } else if config.parallelism > 1 {
            require(m.adapter != "codex_exec", "parallel Codex runs require API-funded isolation")?;
        }
        if let Some(p) = &m.pricing {
            require(
                [p.input_per_million, p.cached_per_million, p.output_per_million].iter().all(|x| x.is_finite() && *x >= 0.0),
                "invalid prices",
            )?;
        }
    }
    require(["min", "max"].contains(&challenge.direction.as_str()), "direction must be min/max")?;
    require((1..=600).contains(&challenge.judge_seconds) && !challenge.judge_commands.is_empty(), "invalid judge bounds")?;
    if let Some(cap) = challenge.added_lines_per_candidate {
        require((1..=2000).contains(&cap), "source allowance must be 1..2000")?;
    }
    for s in [&challenge.candidate, &challenge.submission, &challenge.receipt, &challenge.submission_target, &challenge.score_file] {
        require(safe(s), "unsafe challenge path")?;
    }
    for files in [&challenge.public_files, &challenge.judge_files] {
        let mut paths = BTreeSet::new();
        for f in files {
            require(safe(&f.path) && paths.insert(&f.path), "unsafe or duplicate frozen file path")?;
            require(hash(f.text.as_bytes()) == f.sha256, "frozen file hash mismatch")?;
        }
    }
    for p in &challenge.protected {
        require(challenge.public_files.iter().any(|f| &f.path == p), "protected file absent")?;
        require(p != &challenge.submission && p != &challenge.receipt, "checkpoint cannot be protected input")?;
    }
    require(challenge.public_files.iter().any(|f| f.path == challenge.candidate), "candidate absent")?;
    require(!challenge.protected.contains(&challenge.candidate), "candidate cannot be protected")?;
    require(
        !challenge.public_files.iter().any(|f| [&challenge.receipt, &challenge.submission].contains(&&f.path)),
        "checkpoint paths must not be public inputs",
    )?;
    require(challenge.judge_commands.iter().all(|a| !a.is_empty() && !a[0].is_empty()), "empty judge command")
}
fn cells(config: &Config, preset: &str) -> Vec<Cell> {
    let mut out = vec![];
    for repeat in 1..=config.repeats {
        let mut block = vec![];
        for (i, m) in config.models.iter().enumerate() {
            for tier in &config.tiers {
                for &workers in &config.presets[preset] {
                    let effort = m.tiers.get(tier).cloned();
                    let unavailable = if effort.is_none() {
                        Some("unsupported reasoning tier".into())
                    } else if let Some(reason) = m.unavailable_tiers.get(tier) {
                        Some(reason.clone())
                    } else if workers > m.max_workers {
                        Some("unsupported worker count".into())
                    } else {
                        None
                    };
                    block.push(Cell {
                        id: format!("m{i}-{tier}-w{workers}-r{repeat}"),
                        model_index: i,
                        tier: tier.clone(),
                        effort,
                        workers,
                        repeat,
                        unavailable,
                    });
                }
            }
        }
        block.sort_by_key(|c| hash(format!("{}:{}", config.seed, c.id).as_bytes()));
        out.extend(block);
    }
    out
}
fn resolve(program: &str) -> Result<PathBuf> {
    if program.contains('/') {
        return Ok(fs::canonicalize(program)?);
    }
    for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        let p = dir.join(program);
        if p.is_file() {
            return Ok(fs::canonicalize(p)?);
        }
    }
    Err(format!("executable not found: {program}").into())
}
fn prepare(config: Config, challenge: Challenge, preset: &str, output: &Path) -> Result<()> {
    validate(&config, &challenge, preset)?;
    if config.checkpoint_mode.is_some() {
        use std::os::unix::ffi::OsStrExt;
        let parent = fs::canonicalize(output.parent().unwrap_or(Path::new(".")))?;
        let path = std::ffi::CString::new(parent.as_os_str().as_bytes())?;
        let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
        require(unsafe { libc::statfs(path.as_ptr(), &mut stat) } == 0 && stat.f_type as u64 == 0x01021994, "host checkpoint campaigns require a tmpfs output directory")?;
        let planned = config.models.len() * config.tiers.len() * config.repeats as usize;
        let required = planned as u128 * 1_342_177_280u128;
        require((stat.f_bavail as u128) * (stat.f_bsize as u128) >= required, "insufficient tmpfs free space for the campaign's bounded worst case")?;
        let intended_output = parent.join(output.file_name().ok_or("invalid output directory")?);
        for model in &config.models {
            let binary = resolve(&model.program)?;
            require(Path::new(&model.program).is_absolute() && binary == Path::new(&model.program), "host mode requires the absolute canonical native Codex path")?;
            codex_boundary::executable_hash(&binary)?;
            let home = fs::canonicalize(model.codex_home.as_ref().ok_or("missing Codex home")?)?;
            require(!home.starts_with(&intended_output), "Codex home must be outside the campaign directory")?;
        }
    }
    let mut programs = BTreeMap::new();
    for (_, p) in resolve_programs(&config, &challenge)? {
        if let std::collections::btree_map::Entry::Vacant(entry) = programs.entry(p.display().to_string()) {
            entry.insert(hash_file(&p)?);
        }
    }
    if config.checkpoint_mode.is_some() {
        for program in ["/usr/bin/systemd-run", "/usr/bin/bwrap", "/usr/bin/python3"] {
            let p = resolve(program)?;
            programs.insert(p.to_string_lossy().into(), hash_file(&p)?);
        }
    }
    let plan = Plan {
        schema_version: 1,
        preset: preset.into(),
        cells: cells(&config, preset),
        config,
        challenge,
        runner_sha256: hash_file(Path::new("/proc/self/exe"))?,
        programs,
    };
    if plan.config.api_funded || plan.config.checkpoint_mode.is_some() {
        lab::private_dir(output)?;
    } else {
        fs::create_dir(output)?;
    }
    save(&output.join("plan.json"), &plan)?;
    fs::write(output.join("plan.sha256"), hash(&fs::read(output.join("plan.json"))?))?;
    Ok(())
}
fn resolve_programs(config: &Config, challenge: &Challenge) -> Result<BTreeMap<String, PathBuf>> {
    let mut programs = config.models.iter().map(|m| m.program.as_str())
        .chain(challenge.judge_commands.iter().map(|a| a[0].as_str()))
        .chain(config.api_funded.then_some(lab::PROGRAMS).into_iter().flatten())
        .map(|name| Ok((name.to_owned(), resolve(name)?)))
        .collect::<Result<BTreeMap<_, _>>>()?;
    if config.vliw_swarm {
        let cli = &programs[&config.models[0].program];
        let helper = lab::code_mode_host(cli)?;
        let canonical = fs::canonicalize(&helper)?;
        programs.insert(helper.display().to_string(), canonical);
    }
    Ok(programs)
}
fn hash_file(path: &Path) -> Result<String> {
    let mut input = fs::File::open(path)?;
    require(input.metadata()?.is_file(), "hashed executable must be a regular file")?;
    let mut digest = Sha256::new();
    std::io::copy(&mut input, &mut digest)?;
    Ok(format!("{:x}", digest.finalize()))
}
#[derive(Eq, PartialEq)]
struct FileIdentity {
    device: u64,
    inode: u64,
    bytes: u64,
    changed_at: (i64, i64),
    modified_at: (i64, i64),
}
fn file_identity(path: &Path) -> Result<FileIdentity> {
    let meta = fs::metadata(path)?;
    Ok(FileIdentity {
        device: meta.dev(),
        inode: meta.ino(),
        bytes: meta.len(),
        changed_at: (meta.ctime(), meta.ctime_nsec()),
        modified_at: (meta.mtime(), meta.mtime_nsec()),
    })
}
struct PlanInputs {
    files: BTreeMap<PathBuf, FileIdentity>,
    programs: BTreeMap<String, PathBuf>,
}
impl PlanInputs {
    fn check(&self) -> Result<()> {
        for (path, expected) in &self.files {
            require(file_identity(path)? == *expected, &format!("frozen file changed: {}", path.display()))?;
        }
        for (program, expected) in &self.programs {
            require(resolve(program)? == *expected, "executable resolution changed")?;
        }
        Ok(())
    }
}
fn frozen_plan(root: &Path) -> Result<(Plan, PlanInputs)> {
    let plan_path = root.join("plan.json");
    let seal_path = root.join("plan.sha256");
    let mut files = BTreeMap::from([
        (plan_path.clone(), file_identity(&plan_path)?),
        (seal_path.clone(), file_identity(&seal_path)?),
    ]);
    let plan_bytes = fs::read(plan_path)?;
    require(fs::read_to_string(seal_path)? == hash(&plan_bytes), "sealed plan changed")?;
    let plan: Plan = serde_json::from_slice(&plan_bytes)?;
    require(plan.schema_version == 1, "invalid plan version")?;
    validate(&plan.config, &plan.challenge, &plan.preset)?;
    if plan.config.vliw_swarm {
        require(plan.cells == cells(&plan.config, &plan.preset), "swarm cells do not match the sealed configuration")?;
    }
    let runner = Path::new("/proc/self/exe");
    files.insert(runner.to_path_buf(), file_identity(runner)?);
    require(plan.runner_sha256 == hash_file(runner)?, "runner changed since prepare")?;
    for (p, h) in &plan.programs {
        let path = PathBuf::from(p);
        files.insert(path.clone(), file_identity(&path)?);
        require(hash_file(&path)? == *h, "adapter executable changed")?;
    }
    let programs = resolve_programs(&plan.config, &plan.challenge)?;
    for path in programs.values() {
        require(plan.programs.contains_key(&path.display().to_string()), "executable resolution changed")?;
    }
    let inputs = PlanInputs { files, programs };
    inputs.check()?;
    Ok((plan, inputs))
}
fn materialize(root: &Path, files: &[FrozenFile]) -> Result<()> {
    fs::create_dir_all(root)?;
    for f in files {
        let p = root.join(&f.path);
        fs::create_dir_all(p.parent().unwrap())?;
        fs::write(p, &f.text)?;
    }
    Ok(())
}
fn check_files(root: &Path, files: &[FrozenFile]) -> Result<()> {
    for f in files {
        let p = root.join(&f.path);
        require(!fs::symlink_metadata(&p)?.file_type().is_symlink() && hash(&fs::read(p)?) == f.sha256, "protected file changed")?;
    }
    Ok(())
}
fn plain_bytes(path: &Path) -> Result<Vec<u8>> {
    use std::{io::Read, os::unix::fs::OpenOptionsExt};
    let file = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC).open(path)?;
    let meta = file.metadata()?;
    require(meta.is_file() && meta.len() <= 1_048_576, "submission must be a regular file <=1 MiB")?;
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(1_048_577).read_to_end(&mut bytes)?;
    require(bytes.len() <= 1_048_576, "submission exceeds 1 MiB")?;
    Ok(bytes)
}
fn render(args: &[String], vars: &BTreeMap<&str, String>) -> Vec<String> {
    args.iter()
        .map(|s| {
            let mut a = s.clone();
            for (k, v) in vars {
                a = a.replace(&format!("{{{k}}}"), v);
            }
            a
        })
        .collect()
}
fn prompt(ch: &Challenge, cell: &Cell, seconds: u64) -> String {
    let roles = if cell.workers == 0 {
        "Work alone. Do not delegate or start other model sessions.".into()
    } else {
        let names = (1..=cell.workers).map(|n| format!("worker_{n}")).collect::<Vec<_>>().join(", ");
        format!("Spawn exactly {} workers, each with a fresh context, identical model/effort and a complete independent candidate in worker-1 through worker-{}. Agent task_name values: {}. Agent names use underscores; directory names use hyphens. No recursive/replacement agents. You coordinate, advise and select; do not implement another candidate. Copy a worker's candidate into {} and invoke the provided checker to select it. Never write the selected checkpoint or receipt yourself.", cell.workers, cell.workers, names, ch.candidate)
    };
    let allowance = ch.added_lines_per_candidate
        .map(|cap| format!("Each candidate may add at most {cap} lines over the pristine source; no auxiliary solution files or dependencies."))
        .unwrap_or_else(|| "There is no added-line limit. No auxiliary solution files or dependencies.".into());
    format!("{}\n\n{roles}\n\nYou have {seconds} seconds from the epoch in window.json, including reading, tools and coordination. There is no token ceiling. Finish before the deadline. Only change {} and the corresponding worker candidates. {allowance} The host grades only {} selected before the deadline. Use the supplied checker; do not write the checkpoint/receipt directly. Do not edit fixtures, simulator, checker or window.json. No network, commits, services, prior solutions, cross-attempt reads, judge access or new sessions. Worker directories already contain identical starting files.\n", ch.prompt, ch.candidate, ch.submission)
}
fn effective_prompt(ch: &Challenge, cell: &Cell, seconds: u64, host_mode: bool) -> String {
    let mut text = prompt(ch, cell, seconds);
    if host_mode {
        text.push_str("\nThis is the host-checkpoint-v1 configuration. After the development checker selects selected.py, request host selection by atomically renaming host-selection-request.json containing only {\"sequence\": N, \"sha256\": SHA256_OF_SELECTED_PY}. Use a strictly increasing positive sequence. The host copies the selected bytes only after observing a matching request before the deadline. Solver-written timestamps and selected.json are not authoritative.\n");
    }
    text
}
fn within_allowance(original: &str, text: &str, cap: usize) -> bool {
    let a: Vec<_> = original.lines().collect();
    let b: Vec<_> = text.lines().collect();
    if b.len() > a.len() + cap || a.len() > 5000 {
        return false;
    }
    let mut row = vec![0usize; a.len() + 1];
    for new in &b {
        let mut previous = 0;
        for (j, old) in a.iter().enumerate() {
            let saved = row[j + 1];
            row[j + 1] = if old == new { previous + 1 } else { row[j + 1].max(row[j]) };
            previous = saved;
        }
    }
    b.len() - row[a.len()] <= cap
}
#[cfg(test)]
fn source_limits(work: &Path, ch: &Challenge, workers: usize) -> Result<()> {
    source_limits_with_mailbox(work, ch, workers, false, false)
}
fn source_limits_with_mailbox(work: &Path, ch: &Challenge, workers: usize, mailbox: bool, host_mode: bool) -> Result<()> {
    let original = &ch.public_files.iter().find(|f| f.path == ch.candidate).unwrap().text;
    for dir in std::iter::once(work.to_owned()).chain((1..=workers).map(|n| work.join(format!("worker-{n}")))) {
        let text = String::from_utf8(plain_bytes(&dir.join(&ch.candidate))?)?;
        if let Some(cap) = ch.added_lines_per_candidate {
            require(within_allowance(original, &text, cap), "candidate source allowance exceeded")?;
        }
        let mut allowed: BTreeSet<_> = ch
            .public_files
            .iter()
            .map(|f| f.path.as_str())
            .chain(["window.json", ch.submission.as_str(), ch.receipt.as_str(), "selected.tmp", "selected-json.tmp"])
            .collect();
        if host_mode { allowed.insert("host-selection-request.json"); }
        for p in files_below(&dir, mailbox)? {
            let rel = p.strip_prefix(&dir)?.to_string_lossy();
            if (1..=workers).any(|n| rel.starts_with(&format!("worker-{n}/"))) || (!host_mode && rel.contains("__pycache__/")) {
                continue;
            }
            require(allowed.contains(rel.as_ref()), "unexpected auxiliary file")?;
        }
    }
    Ok(())
}
fn files_below(root: &Path, mailbox: bool) -> Result<Vec<PathBuf>> {
    let mut found = vec![];
    let mut dirs = vec![root.to_owned()];
    while let Some(d) = dirs.pop() {
        for e in fs::read_dir(&d)? {
            let e = e?;
            let t = e.file_type()?;
            require(!t.is_symlink(), "symlinks are not allowed")?;
            if mailbox && d == root && e.file_name() == swarm::MAILBOX {
                require(t.is_dir(), "swarm mailbox replaced")?;
                continue;
            }
            if t.is_dir() {
                dirs.push(e.path());
            } else {
                found.push(e.path());
            }
            require(found.len() + dirs.len() <= 4096, "file count limit exceeded")?;
        }
    }
    Ok(found)
}
#[cfg(test)]
fn grade(ch: &Challenge, judge: &Path, stage: &Path, artifact: &[u8]) -> Result<Value> {
    grade_with_boundary(ch, judge, stage, artifact, false)
}
fn grade_with_boundary(ch: &Challenge, judge: &Path, stage: &Path, artifact: &[u8], isolated: bool) -> Result<Value> {
    materialize(stage, &ch.public_files)?;
    fs::write(stage.join(&ch.submission_target), artifact)?;
    let vars = BTreeMap::from([("judge", judge.display().to_string()), ("stage", stage.display().to_string())]);
    let mut checks = vec![];
    for (n, args) in ch.judge_commands.iter().enumerate() {
        check_files(judge, &ch.judge_files)?;
        let args = render(args, &vars);
        let command = if isolated {
            lab::judge_command(judge, stage, &args, n)?
        } else {
            let mut command = Command::new(&args[0]);
            command.args(&args[1..]).current_dir(stage).env("PYTHONDONTWRITEBYTECODE", "1");
            command
        };
        let result = adapters::bounded(command, Duration::from_secs(ch.judge_seconds), stage, &format!("judge-{n}"), None)?;
        checks.push(json!({"command":args,"execution":result}));
        check_files(judge, &ch.judge_files)?;
        if result["exit_code"] != 0 || result["stop"] != "completed" {
            return Ok(json!({"correct":false,"checks":checks}));
        }
    }
    let score: Value = load(&stage.join(&ch.score_file))?;
    require(score["correct"] == true, "judge did not affirm correctness")?;
    let value = score.pointer(&ch.score_pointer).and_then(Value::as_f64).ok_or("missing numeric judge score")?;
    require(value.is_finite(), "non-finite score")?;
    Ok(json!({"correct":true,"score":value,"checks":checks,"detail":score}))
}
struct Solved {
    dir: PathBuf,
    artifact: Vec<u8>,
    record: Value,
    failures: Vec<String>,
}
struct Solver {
    dir: PathBuf,
    work: PathBuf,
    codex_home: Option<PathBuf>,
}
fn prepare_solver(root: &Path, plan: &Plan, cell: &Cell) -> Result<Solver> {
    let ch = &plan.challenge;
    let dir = root.join(&cell.id);
    fs::create_dir(&dir)?;
    let dir = fs::canonicalize(dir)?;
    let work = dir.join("work");
    let judge = dir.join("judge");
    materialize(&work, &ch.public_files)?;
    materialize(&judge, &ch.judge_files)?;
    let codex_home = plan.config.api_funded.then(|| dir.join("codex-home"));
    if let Some(home) = &codex_home {
        lab::private_dir(home)?;
    }
    Ok(Solver { dir, work, codex_home })
}
fn solve(solver: Solver, plan: &Plan, cell: &Cell, api_key: Option<&str>, swarm: Option<&swarm::Clock>) -> Result<Solved> {
    let ch = &plan.challenge;
    let model = &plan.config.models[cell.model_index];
    let Solver { dir, work, codex_home } = solver;
    let base = &ch.public_files.iter().find(|f| f.path == ch.candidate).unwrap().text;
    let started = Instant::now();
    let start_ns = swarm.map_or_else(epoch_ns, |clock| clock.epoch);
    let window = json!({"started_unix_ns":start_ns.to_string(),"seconds":plan.config.seconds});
    let host_mode = plan.config.checkpoint_mode.as_deref() == Some("host_v1");
    if host_mode { save(&dir.join("host-window.json"), &window)?; }
    for d in std::iter::once(work.clone()).chain((1..=cell.workers).map(|n| work.join(format!("worker-{n}")))) {
        if d != work {
            materialize(&d, &ch.public_files)?;
        }
        save(&d.join("window.json"), &window)?;
        fs::write(d.join(&ch.submission), base)?;
        let mut receipt = ch.initial_receipt.clone();
        if !receipt.is_object() {
            receipt = json!({});
        }
        receipt["sha256"] = json!(hash(base.as_bytes()));
        receipt["promoted_at_unix_ns"] = json!(start_ns.to_string());
        save(&d.join(&ch.receipt), &receipt)?;
    }
    let mut request = json!({"schema_version":1,"model":model.id,"effort":cell.effort,"workers":cell.workers,"workspace":work,
        "seconds":plan.config.seconds,"started_unix_ns":start_ns.to_string(),"prompt":effective_prompt(ch,cell,plan.config.seconds,host_mode)});
    if model.adapter == "liquid_chat" {
        let output = model.liquid.as_ref().ok_or("missing Liquid settings")?.max_output_tokens;
        request["prompt"] = json!(request["prompt"].as_str().unwrap().replace("There is no token ceiling.", &format!("Each model response allows at most {output} output tokens including reasoning.")));
    }
    if let Some(clock) = swarm {
        request["prompt"] = json!(format!("{}{}", request["prompt"].as_str().unwrap(), clock.instructions(cell)?));
    }
    if let Some(service_tier) = &model.service_tier {
        request["service_tier"] = json!(service_tier);
    }
    if let Some(memory) = plan.config.solver_memory_gib {
        request["solver_memory_gib"] = json!(memory);
    }
    save(&dir.join("request.json"), &request)?;
    let api = api_key.zip(codex_home.as_deref())
        .map(|(key, home)| (key, home, plan.config.solver_memory_gib.unwrap_or(1)));
    let mut command = if model.adapter == "liquid_chat" {
        liquid::command(model, &dir)?
    } else {
        adapters::command(model, cell, &work, &dir, api, swarm.map(|clock| clock.board.as_path()), host_mode)?
    };
    if model.adapter != "command_v1" {
        fs::write(dir.join("stdin"), request["prompt"].as_str().unwrap())?;
    } else {
        fs::write(dir.join("stdin"), serde_json::to_vec(&request)?)?;
    }
    command.stdin(fs::File::open(dir.join("stdin"))?);
    let remaining = Duration::from_secs(plan.config.seconds).saturating_sub(started.elapsed());
    require(!remaining.is_zero(), "setup exhausted the time allowance before model launch")?;
    let snapshot = (&*work.join(&ch.submission), &*dir.join("selected"), &*work.join(&ch.receipt));
    let execution = if host_mode {
        let mut monitor = host_selection::Monitor::new(&work, &dir, base, ch.added_lines_per_candidate.ok_or("host checkpoint allowance missing")?, started, Duration::from_secs(plan.config.seconds))?;
        let remaining = Duration::from_secs(plan.config.seconds).saturating_sub(started.elapsed());
        require(!remaining.is_zero(), "host setup exhausted the solver budget")?;
        adapters::bounded_host(command, remaining, &dir, "adapter", &mut monitor)?
    } else if let Some(clock) = swarm {
        adapters::bounded_until(command, clock.deadline, &dir, "adapter", Some(snapshot))?
    } else {
        adapters::bounded(command, remaining, &dir, "adapter", Some(snapshot))?
    };
    save(&dir.join("execution.json"), &execution)?;
    if model.adapter == "liquid_chat" { liquid::finish(model, &dir)?; }
    let mut accounting = adapters::account_for_home(model, cell, &dir, codex_home.as_deref());
    if host_mode {
        match adapters::retain_sessions(model, &dir, &accounting) {
            Ok(records) => accounting["retained_sessions"] = records,
            Err(e) => accounting["retained_session_error"] = json!(e.to_string()),
        }
    }
    save(&dir.join("accounting.json"), &accounting)?;
    let mut failures = vec![];
    let planned_stop = matches!(execution["stop"].as_str(), Some("deadline" | "spend_limit"));
    let infrastructure_failure = execution["exit_code"] != 0 && !planned_stop;
    if !host_mode && execution["cutoff_epoch_ns"]
        .as_str()
        .and_then(|s| s.parse::<u128>().ok())
        .is_some_and(|n| n > start_ns + plan.config.seconds as u128 * 1_000_000_000 + 100_000_000)
    {
        failures.push("cutoff exceeded 100ms tolerance".into());
    }
    if host_mode && !execution["host_cutoff_elapsed_ns"].as_str().and_then(|s| s.parse::<u128>().ok())
        .is_some_and(|n| n <= plan.config.seconds as u128 * 1_000_000_000 + 100_000_000) {
        failures.push("monotonic cutoff exceeded 100ms tolerance or is unavailable".into());
    }
    if host_mode && !execution["host_selection_error"].is_null() { failures.push("host checkpoint selection failed".into()); }
    if execution["stop"] == "cancelled" || execution["stop"] == "log_limit" {
        failures.push("execution interrupted".into());
    }
    if infrastructure_failure {
        failures.push("adapter exited unsuccessfully".into());
    }
    let artifact = if host_mode {
        plain_bytes(&dir.join("host-selected"))?
    } else if swarm.is_some() {
        plain_bytes(&dir.join("selected")).unwrap_or_default()
    } else {
        plain_bytes(&dir.join("selected"))?
    };
    if let Some(cap) = ch.added_lines_per_candidate {
        if !within_allowance(base, &String::from_utf8_lossy(&artifact), cap) {
            failures.push("selected source allowance exceeded".into());
        }
    }
    let receipt: Value = if host_mode {
        let events: Vec<Value> = load(&dir.join("host-checkpoints.json"))?;
        events.last().cloned().ok_or("host checkpoint missing")?
    } else if swarm.is_some() {
        swarm::selected_receipt(&work, ch, &artifact, start_ns, plan.config.seconds)
    } else {
        load(&work.join(&ch.receipt))?
    };
    if swarm.is_none() && receipt["sha256"] != hash(&artifact) {
        failures.push("checkpoint receipt hash mismatch".into());
    }
    let stamp = receipt["promoted_at_unix_ns"]
        .as_u64()
        .map(|v| v as u128)
        .or_else(|| receipt["promoted_at_unix_ns"].as_str().and_then(|s| s.parse().ok()));
    if !host_mode && swarm.is_none() && !stamp.is_some_and(|s| s >= start_ns && s <= start_ns + plan.config.seconds as u128 * 1_000_000_000) {
        failures.push("checkpoint outside window".into());
    }
    if host_mode && !receipt["observed_elapsed_ns"].as_str().and_then(|s| s.parse::<u128>().ok())
        .is_some_and(|n| n < plan.config.seconds as u128 * 1_000_000_000) {
        failures.push("host checkpoint outside window".into());
    }
    for d in std::iter::once(work.clone()).chain((1..=cell.workers).map(|n| work.join(format!("worker-{n}")))) {
        let protected: Vec<_> = ch.public_files.iter().filter(|f| ch.protected.contains(&f.path)).cloned().collect();
        if let Err(e) = check_files(&d, &protected) {
            failures.push(e.to_string());
        }
        if load::<Value>(&d.join("window.json")).ok().as_ref() != Some(&window) {
            failures.push("window changed".into());
        }
    }
    if let Err(e) = source_limits_with_mailbox(&work, ch, cell.workers, swarm.is_some(), host_mode) {
        failures.push(e.to_string());
    }
    if accounting["settings_valid"] != true {
        failures.push("adapter settings/delegation not verified".into());
    }
    if host_mode { failures.push("host checkpoint configuration is not yet protocol-qualified".into()); }
    let mut record = json!({"cell":cell,"infrastructure_failure":infrastructure_failure,"execution":execution,"accounting":accounting,
        "artifact_sha256":hash(&artifact),"receipt":receipt});
    if host_mode { record["host_window"] = window; }
    Ok(Solved { dir, artifact, record, failures })
}
fn finish(ch: &Challenge, mut solved: Solved, isolated: bool) -> Value {
    let grading = if adapters::cancelled() {
        json!({"correct":false,"error":"grading skipped after cancellation"})
    } else if !solved.record["host_window"].is_null() {
        let manifest = solved.dir.join("reference-manifest.json");
        let bytes = include_bytes!("../challenges/vliw.json");
        match fs::write(&manifest, bytes).map_err(Into::into).and_then(|_| independent::regrade(&manifest, &hash(bytes), &solved.dir.join("host-selected"), &solved.dir.join("independent-grade"))) {
            Ok(r) => json!({"correct":true,"score":r["worst_cycles"],"detail":r}),
            Err(e) => json!({"correct":false,"error":e.to_string()}),
        }
    } else {
        match grade_with_boundary(ch, &solved.dir.join("judge"), &solved.dir.join("stage"), &solved.artifact, isolated) {
            Ok(v) => v,
            Err(e) => json!({"correct":false,"error":e.to_string()}),
        }
    };
    if grading["correct"] != true {
        solved.failures.push("judge rejected submission".into());
    }
    solved.record["valid"] = json!(solved.failures.is_empty());
    solved.record["failures"] = json!(solved.failures);
    solved.record["grading"] = grading;
    solved.record
}
fn run(root: &Path) -> Result<()> {
    run_campaign(root, None)
}
fn run_campaign(root: &Path, key_file: Option<&Path>) -> Result<()> {
    let (plan, inputs) = frozen_plan(root)?;
    if plan.config.checkpoint_mode.is_some() && !cfg!(test) {
        return Err("host checkpoint mode is not protocol-qualified; model execution is disabled".into());
    }
    if plan.config.checkpoint_mode.is_some() {
        for (index, model) in plan.config.models.iter().enumerate() {
            codex_boundary::preflight(&resolve(&model.program)?, &root.join(format!("preflight-m{index}")))?;
        }
    }

    require(
        plan.config.api_funded == key_file.is_some(),
        "use run-api with a private key file for API-funded plans; use run for other plans",
    )?;
    let key = if let Some(path) = key_file {
        let key = lab::read_key(path)?;
        lab::preflight(&plan, root)?;
        Some(key)
    } else {
        None
    };
    liquid::admit(&plan.config.models)?;
    fs::OpenOptions::new().write(true).create_new(true).open(root.join("started"))?;
    if plan.config.vliw_swarm {
        inputs.check()?;
        swarm::run(root, &plan, key.as_deref())?;
        return report(root);
    }
    for wave in plan.cells.chunks(plan.config.parallelism) {
        if adapters::cancelled() {
            break;
        }
        inputs.check()?;
        let outcomes = std::thread::scope(|scope| {
            let handles: Vec<_> = wave
                .iter()
                .map(|cell| {
                    if cell.unavailable.is_some() || adapters::cancelled() {
                        return None;
                    }
                    let plan = &plan;
                    let key = key.as_deref();
                    Some(scope.spawn(move || {
                        prepare_solver(root, plan, cell)
                            .and_then(|solver| solve(solver, plan, cell, key, None))
                            .map_err(|e| e.to_string())
                    }))
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.map(|worker| worker.join().unwrap_or_else(|_| Err("solver thread panicked".into()))))
                .collect::<Vec<_>>()
        });
        let mut halt = false;
        for (cell, outcome) in wave.iter().zip(outcomes) {
            let row = match outcome {
                Some(Ok(solved)) => finish(&plan.challenge, solved, plan.config.api_funded),
                Some(Err(e)) => {
                    let dir = root.join(&cell.id);
                    let model = &plan.config.models[cell.model_index];
                    let accounting = load::<Value>(&dir.join("accounting.json")).ok().or_else(|| {
                        model.liquid.as_ref().map(|_| adapters::account(model, cell, &dir))
                    });
                    json!({"cell":cell,"valid":false,"error":e,"accounting":accounting})
                },
                None => match &cell.unavailable {
                    Some(reason) => json!({"cell":cell,"valid":false,"unavailable":reason}),
                    None => continue,
                }
            };
            let row_path = root.join(format!("{}.json", cell.id));
            save(&row_path, &row)?;
            println!("{}", json!({"id":cell.id,"valid":row["valid"],"score":row["grading"]["score"],"attempt_sha256":hash(&fs::read(row_path)?)}));
            halt |= row.get("error").is_some() || row["infrastructure_failure"] == true;
        }
        if halt || adapters::cancelled() {
            break;
        }
    }
    report(root)
}
fn median(mut v: Vec<f64>) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    let n = v.len();
    Some(if n % 2 == 1 { v[n / 2] } else { (v[n / 2 - 1] + v[n / 2]) / 2.0 })
}
fn recorded_tokens(accounting: &Value, key: &str) -> Option<u64> {
    let contexts = accounting["contexts"].as_array()?;
    if contexts.is_empty() { return None; }
    contexts.iter().try_fold(0u64, |sum, context| sum.checked_add(context["usage"][key].as_u64()?))
}
fn report_value(root: &Path) -> Result<Value> {
    require(fs::read_to_string(root.join("plan.sha256"))? == hash(&fs::read(root.join("plan.json"))?), "sealed plan changed")?;
    let plan: Plan = load(&root.join("plan.json"))?;
    if plan.config.vliw_swarm {
        return swarm::report(root, &plan);
    }
    let mut groups: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    let mut total = 0.0;
    let mut known = 0;
    let mut actual_total = rust_decimal::Decimal::ZERO;
    let mut actual_known = 0;
    let mut actual_complete = true;
    for cell in &plan.cells {
        let path = root.join(format!("{}.json", cell.id));
        let row = if path.exists() { load::<Value>(&path)? } else { json!({"cell":cell,"valid":false,"unfinished":true}) };
        if let Some(cost) = row["accounting"]["cost_equivalent"].as_f64() {
            total += cost;
            known += 1;
        }
        if ["liquid_codex", "liquid_chat"].contains(&plan.config.models[cell.model_index].adapter.as_str()) {
            if let Some(text) = row["accounting"]["liquid"]["known_charge_usd"].as_str() {
                actual_total = actual_total.checked_add(liquid::money(&json!(text))?).ok_or("actual charge overflow")?;
                actual_known += 1;
            }
            actual_complete &= row["accounting"]["liquid"]["complete"] == true;
        }
        groups.entry(format!("m{}-{}-w{}", cell.model_index, cell.tier, cell.workers)).or_default().push(row);
    }
    let mut summary = vec![];
    for (id, rows) in groups {
        let valid: Vec<_> = rows.iter().filter(|r| r["valid"] == true).collect();
        let scores: Vec<_> = valid.iter().filter_map(|r| r["grading"]["score"].as_f64()).collect();
        let costs: Vec<_> = rows.iter().filter_map(|r| r["accounting"]["cost_equivalent"].as_f64()).collect();
        let full = valid.len() == rows.len() && costs.len() == rows.len();
        let actual_costs: Vec<rust_decimal::Decimal> = rows.iter().map(|r|liquid::report_charge(&r["accounting"]["liquid"])).collect::<Result<Vec<_>>>()?.into_iter().flatten().collect();
        let actual_full = valid.len() == rows.len() && actual_costs.len() == rows.len()
            && rows.iter().all(|r| r["accounting"]["settings_valid"] == true && r["accounting"]["liquid"]["settings_valid"] == true);
        let c = &rows[0]["cell"];
        let mi = c["model_index"].as_u64().unwrap() as usize;
        let model = &plan.config.models[mi];
        let mut attempt_results = Vec::new();
        for row in &rows {
            let accounting = &row["accounting"];
            let equivalent = match &model.pricing {
                Some(prices) => cost_reconcile::calculate(accounting, &serde_json::to_value(prices)?, &model.id, row["cell"]["effort"].as_str().unwrap_or(""))?,
                None => json!({"status":"unknown","reason":"rate_unavailable"}),
            };
            attempt_results.push(json!({"attempt_id":row["cell"]["id"],"valid":row["valid"],"score":if row["valid"] == true { row["grading"]["score"].clone() } else { Value::Null },
                "input_tokens":recorded_tokens(accounting,"input_tokens"),"cached_input_tokens":recorded_tokens(accounting,"cached_input_tokens"),
                "output_tokens":recorded_tokens(accounting,"output_tokens"),"usage_complete":accounting["usage_complete"] == true && accounting["settings_valid"] == true,
                "base_api_equivalent":equivalent}));
        }
        summary.push(json!({"id":id,"model":plan.config.models[mi].id,"tier":c["tier"],"workers":c["workers"],"attempts":rows.len(),
            "valid":valid.len(),"unfinished":rows.iter().filter(|r|r["unfinished"]==true).count(),"unavailable":rows.iter().filter(|r|r.get("unavailable").is_some()).count(),
            "scores":scores,"median_score":median(scores.clone()),"score_min":scores.iter().copied().reduce(f64::min),"score_max":scores.iter().copied().reduce(f64::max),
            "median_wall_seconds":median(rows.iter().filter_map(|r|r["execution"]["elapsed_seconds"].as_f64()).collect()),
            "exact_usage_cells":rows.iter().filter(|r|r["accounting"]["usage_complete"]==true&&r["accounting"]["settings_valid"]==true).count(),
            "estimated_usage_requests":rows.iter().flat_map(|r|r["accounting"]["liquid"]["token_usage"].as_array().into_iter().flatten()).filter(|u|u["provenance"]=="estimated").count(),
            "unknown_usage_requests":rows.iter().flat_map(|r|r["accounting"]["liquid"]["token_usage"].as_array().into_iter().flatten()).filter(|u|u["provenance"]=="unknown").count(),
            "median_cost_equivalent":median(costs),"frontier_eligible":full,"attempt_results":attempt_results,
            "actual_charge_cells":actual_costs.len(),"median_actual_charge_usd":liquid::median_charge(actual_costs),"actual_frontier_eligible":actual_full}));
    }
    let copy = summary.clone();
    for p in &mut summary {
        let dominated = p["frontier_eligible"] == true
            && copy.iter().any(|q| {
                if q["frontier_eligible"] != true {
                    return false;
                }
                let a = p["median_score"].as_f64().unwrap();
                let b = q["median_score"].as_f64().unwrap();
                let x = p["median_cost_equivalent"].as_f64().unwrap();
                let y = q["median_cost_equivalent"].as_f64().unwrap();
                let better = if plan.challenge.direction == "min" { b <= a } else { b >= a };
                better && y <= x && (a != b || y < x)
            });
        p["observed_frontier"] = json!(p["frontier_eligible"] == true && !dominated);
        let actual_dominated = p["actual_frontier_eligible"] == true && copy.iter().any(|q| {
            if q["actual_frontier_eligible"] != true { return false; }
            let a=p["median_score"].as_f64().unwrap(); let b=q["median_score"].as_f64().unwrap();
            let x=liquid::money(&p["median_actual_charge_usd"]).unwrap(); let y=liquid::money(&q["median_actual_charge_usd"]).unwrap();
            (if plan.challenge.direction=="min" {b<=a} else {b>=a}) && y<=x && (a!=b || y<x)
        });
        p["actual_observed_frontier"] = json!(p["actual_frontier_eligible"] == true && !actual_dominated);
    }
    Ok(json!({"schema_version":1,"challenge":plan.challenge.id,"direction":plan.challenge.direction,"groups":summary,
        "parallelism":plan.config.parallelism,"api_funded":plan.config.api_funded,
        "solver_cost_equivalent_known_sum":if known == 0 { None } else { Some(total) },"cells_with_cost":known,"planned_cells":plan.cells.len(),"campaign_overhead_cost":null,"cost_note":"Fixed-rate equivalents and actual Liquid charges are separate; missing charges and overhead are not zero.",
        "liquid_known_charge_usd":if actual_known>0 {Some(actual_total.to_string())} else {None},
        "liquid_charge_complete":actual_known>0 && actual_complete}))
}
fn report(root: &Path) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(&report_value(root)?)?);
    Ok(())
}
fn cli(args: &[String]) -> Result<()> {
    match args.get(1).map(String::as_str) {
        Some("check-codex-boundary") => {
            require(args.len() == 4, "usage: harness-bench check-codex-boundary NATIVE_CODEX NEW_DIRECTORY")?;
            codex_boundary::preflight(Path::new(&args[2]), Path::new(&args[3]))?;
        }
        Some("verify-artifact") => {
            require(args.len() == 6, "usage: harness-bench verify-artifact CHALLENGE EXPECTED_SHA256 CANDIDATE NEW_DIRECTORY")?;
            independent::verify_artifact(Path::new(&args[2]), &args[3], Path::new(&args[4]), Path::new(&args[5]))?;
        }
        Some("verify-receipt") => {
            require(args.len() == 5, "usage: harness-bench verify-receipt RECEIPT EVIDENCE_DIR TRUSTED_PLAN_SHA256")?;
            receipt_verify::verify(Path::new(&args[2]), Path::new(&args[3]), &args[4])?;
        }
        Some("verify-chain") => {
            require(args.len() == 5, "usage: harness-bench verify-chain RECEIPT_DIR EVIDENCE_DIR TRUSTED_PLAN_SHA256")?;
            receipt_verify::verify_chain(Path::new(&args[2]), Path::new(&args[3]), &args[4])?;
        }
        Some("verify-accounting") => {
            require(args.len() == 5, "usage: harness-bench verify-accounting RECEIPT EVIDENCE_DIR TRUSTED_PLAN_SHA256")?;
            receipt_verify::verify_accounting(Path::new(&args[2]), Path::new(&args[3]), &args[4])?;
        }
        Some("verify-provenance") => {
            require(args.len() == 6, "usage: harness-bench verify-provenance RECEIPT EVIDENCE_DIR TRUSTED_PLAN_SHA256 TRUSTED_ATTEMPT_SHA256")?;
            receipt_verify::verify_provenance(Path::new(&args[2]), Path::new(&args[3]), &args[4], &args[5])?;
        }
        Some("verify-settings") => {
            require(args.len() == 6, "usage: harness-bench verify-settings RECEIPT EVIDENCE_DIR TRUSTED_PLAN_SHA256 TRUSTED_ATTEMPT_SHA256")?;
            receipt_verify::verify_settings(Path::new(&args[2]), Path::new(&args[3]), &args[4], &args[5])?;
        }
        Some("verify-report") => {
            require(args.len() == 6, "usage: harness-bench verify-report RECEIPT_DIR EVIDENCE_DIR TRUSTED_PLAN_SHA256 REPORT_JSON")?;
            receipt_verify::verify_report(Path::new(&args[2]), Path::new(&args[3]), &args[4], Path::new(&args[5]))?;
        }
        Some("regrade-report") => {
            require(args.len() == 6 || args.len() == 7, "usage: harness-bench regrade-report RECEIPT_DIR EVIDENCE_DIR TRUSTED_PLAN_SHA256 NEW_DIRECTORY [EXPECTED_REPORT_JSON]")?;
            receipt_verify::regrade_report(Path::new(&args[2]), Path::new(&args[3]), &args[4], Path::new(&args[5]), args.get(6).map(Path::new))?;
        }
        Some("verify-score") => {
            require(args.len() == 6 || args.len() == 7, "usage: harness-bench verify-score RECEIPT EVIDENCE_DIR TRUSTED_PLAN_SHA256 NEW_DIRECTORY [RECEIPT_DIRECTORY]")?;
            receipt_verify::verify_score(Path::new(&args[2]), Path::new(&args[3]), &args[4], Path::new(&args[5]), args.get(6).map(Path::new))?;
        }
        Some("export-host-receipts") => {
            require(args.len() == 5, "usage: harness-bench export-host-receipts CAMPAIGN TRUSTED_PLAN_SHA256 NEW_DIRECTORY")?;
            receipt_export::export(Path::new(&args[2]), &args[3], Path::new(&args[4]))?;
        }
        Some("plan" | "prepare") => {
            require(
                args.len() == if args[1] == "plan" { 5 } else { 6 },
                "usage: plan CONFIG PRESET CHALLENGE | prepare CONFIG PRESET CHALLENGE NEW_DIRECTORY",
            )?;
            let config: Config = load(Path::new(&args[2]))?;
            let mut ch: Challenge = load(Path::new(&args[4]))?;
            if config.vliw_swarm {
                ch.added_lines_per_candidate = None;
            }
            validate(&config, &ch, &args[3])?;
            if args[1] == "prepare" {
                prepare(config, ch, &args[3], Path::new(&args[5]))?;
            } else {
                let cells = cells(&config, &args[3]);
                println!(
                    "{}",
                    serde_json::to_string_pretty(
                        &{
                            let mut preview = json!({"challenge":ch.id,"cells":cells,"parallelism":config.parallelism,"api_funded":config.api_funded,
                                "max_solver_seconds":cells.iter().filter(|c|c.unavailable.is_none()).count() as u64*config.seconds,"launches_models":false});
                            if config.vliw_swarm {
                                preview["swarm"] = swarm::schedule(config.seconds);
                            }
                            preview
                        }
                    )?
                );
            }
        }
        Some("run") if args.len() == 3 => run(Path::new(&args[2]))?,
        Some("check-api") if args.len() == 3 => {
            let root = Path::new(&args[2]);
            lab::preflight(&frozen_plan(root)?.0, root)?;
        }
        Some("run-api") if args.len() == 4 => run_campaign(Path::new(&args[2]), Some(Path::new(&args[3])))?,
        Some("report") if args.len() == 3 => report(Path::new(&args[2]))?,
        Some("liquid-reconcile") if args.len() == 3 => liquid::reconcile(Path::new(&args[2]))?,
        Some("liquid-chat-worker") if args.len() == 4 => liquid::worker(Path::new(&args[2]), Path::new(&args[3]))?,
        Some("swarm-check") if args.len() == 2 => swarm::check_candidate()?,
        _ => return Err("usage: harness-bench plan|prepare|check-api|run|run-api|report|liquid-reconcile|swarm-check|verify-artifact|verify-receipt|verify-chain|verify-accounting|verify-provenance|verify-settings|verify-report|regrade-report|verify-score|export-host-receipts|check-codex-boundary (see README.md)".into()),
    }
    Ok(())
}
fn main() {
    adapters::install_signals();
    if let Err(e) = cli(&std::env::args().collect::<Vec<_>>()) {
        eprintln!("benchmark: {e}");
        std::process::exit(1);
    }
}
