//! Separate, fail-closed regrading of a frozen VLIW source under a host trust anchor.
//! This is not yet a complete solo-protocol receipt verifier.
use super::*;
use std::os::unix::process::CommandExt;

const JUDGE: &str = "judge.py";
const MAX_FILE: u64 = 16 * 1024 * 1024;

fn checked_challenge(manifest: &Path, expected: &str) -> Result<Challenge> {
    require(
        expected.len() == 64
            && expected
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
        "invalid trusted manifest hash",
    )?;
    let bytes = plain_bytes(manifest)?;
    require(
        hash(&bytes) == expected,
        "manifest does not match external trust anchor",
    )?;
    let ch: Challenge = serde_json::from_slice(&bytes)?;
    require(
        ch.id == "anthropic-vliw"
            && ch.version == "2.0.0"
            && ch.direction == "min"
            && ch.score_pointer == "/worst_cycles",
        "unsupported challenge identity or scoring",
    )?;
    require(
        ch.candidate == "perf_takehome.py"
            && ch.submission_target == ch.candidate
            && ch.added_lines_per_candidate == Some(500),
        "unsupported challenge candidate contract",
    )?;
    let expected_commands = vec![
        vec![
            "python3",
            "{judge}/judge.py",
            "export",
            "{stage}/perf_takehome.py",
            "{stage}/program.json",
        ],
        vec![
            "python3",
            "{judge}/judge.py",
            "verify",
            "{stage}/program.json",
            "{stage}/score.json",
        ],
        vec![
            "python3",
            "{stage}/tests/submission_tests.py",
            "CorrectnessTests",
        ],
    ];
    require(
        ch.judge_commands == expected_commands,
        "unsupported judge command contract",
    )?;
    for files in [&ch.public_files, &ch.judge_files] {
        let mut names = BTreeSet::new();
        for file in files {
            require(
                safe(&file.path)
                    && names.insert(&file.path)
                    && hash(file.text.as_bytes()) == file.sha256,
                "invalid or changed fixture",
            )?;
        }
    }
    require(
        ch.public_files.iter().any(|f| f.path == ch.candidate)
            && ch.judge_files.iter().any(|f| f.path == JUDGE),
        "missing candidate or judge",
    )?;
    require(
        ch.judge_seconds > 0 && ch.judge_seconds <= 600,
        "invalid judge deadline",
    )?;
    Ok(ch)
}

fn sandbox(
    stage: &Path,
    judge: &Path,
    program: Option<&Path>,
    output: Option<&Path>,
    phase: &str,
) -> Result<Command> {
    let mut command = Command::new("/usr/bin/systemd-run");
    command.args([
        "--user",
        "--scope",
        "--quiet",
        "--collect",
        "--property=MemoryMax=1G",
        "--property=TasksMax=64",
        "--property=CPUQuota=100%",
        "/usr/bin/bwrap",
        "--unshare-all",
        "--die-with-parent",
        "--new-session",
        "--clearenv",
        "--setenv",
        "PATH",
        "/usr/bin:/bin",
        "--setenv",
        "HOME",
        "/tmp",
        "--setenv",
        "PYTHONDONTWRITEBYTECODE",
        "1",
        "--ro-bind",
        "/usr",
        "/usr",
        "--ro-bind",
        "/bin",
        "/bin",
        "--ro-bind",
        "/lib",
        "/lib",
        "--ro-bind",
        "/lib64",
        "/lib64",
        "--proc",
        "/proc",
        "--dev",
        "/dev",
        "--size",
        "67108864",
        "--tmpfs",
        "/tmp",
        "--ro-bind",
    ]);
    command.arg(stage).arg("/stage");
    match phase {
        "export" => {
            command
                .arg("--ro-bind")
                .arg(judge.join(JUDGE))
                .arg("/judge/judge.py");
        }
        "verify" => {
            command.arg("--ro-bind").arg(judge).arg("/judge");
        }
        "upstream" => {}
        "replay" => {
            command
                .arg("--ro-bind")
                .arg(
                    judge
                        .parent()
                        .ok_or("missing replay root")?
                        .join("replay_upstream.py"),
                )
                .arg("/protocol/replay_upstream.py");
        }
        _ => return Err("unknown sandbox phase".into()),
    }
    if let Some(p) = program {
        command.arg("--ro-bind").arg(p).arg("/input/program.json");
    }
    if let Some(p) = output {
        command.arg("--bind").arg(p).arg("/output/result.json");
    }
    command.args(["--chdir", "/stage", "--remount-ro", "/", "--"]);
    match phase {
        "export" => {
            command.args([
                "/usr/bin/python3",
                "/judge/judge.py",
                "export",
                "/stage/perf_takehome.py",
                "/output/result.json",
            ]);
        }
        "verify" => {
            command.args([
                "/usr/bin/python3",
                "/judge/judge.py",
                "verify",
                "/input/program.json",
                "/output/result.json",
            ]);
        }
        "upstream" => {
            command.args([
                "/usr/bin/python3",
                "/stage/tests/submission_tests.py",
                "CorrectnessTests",
            ]);
        }
        "replay" => {
            command.args(["/usr/bin/python3", "/protocol/replay_upstream.py"]);
        }
        _ => unreachable!(),
    }
    // The sandbox has a bounded tmpfs and just one writable output file. Limit that
    // file and its stdout/stderr even if a candidate floods them between polls.
    unsafe {
        command.pre_exec(|| {
            let limit = libc::rlimit {
                rlim_cur: MAX_FILE,
                rlim_max: MAX_FILE,
            };
            if libc::setrlimit(libc::RLIMIT_FSIZE, &limit) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(command)
}

fn phase(
    stage: &Path,
    judge: &Path,
    program: Option<&Path>,
    output: Option<&Path>,
    name: &str,
    log_dir: &Path,
    seconds: u64,
) -> Result<Value> {
    let command = sandbox(stage, judge, program, output, name)?;
    let result = adapters::bounded(command, Duration::from_secs(seconds), log_dir, name, None)?;
    require(
        result["exit_code"] == 0 && result["stop"] == "completed",
        &format!("isolated {name} failed: {result}"),
    )?;
    Ok(result)
}

pub fn regrade(manifest: &Path, expected: &str, candidate: &Path, output: &Path) -> Result<Value> {
    let ch = checked_challenge(manifest, expected)?;
    let source = plain_bytes(candidate)?;
    let source_text = std::str::from_utf8(&source)?;
    let baseline = &ch
        .public_files
        .iter()
        .find(|f| f.path == ch.candidate)
        .unwrap()
        .text;
    require(
        within_allowance(baseline, source_text, ch.added_lines_per_candidate.ok_or("reference allowance missing")?),
        "candidate exceeds source allowance",
    )?;
    fs::create_dir(output)?;
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(output, fs::Permissions::from_mode(0o700))?;
    }
    let root = fs::canonicalize(output)?;
    let stage = root.join("stage");
    let judge = root.join("judge");
    materialize(&stage, &ch.public_files)?;
    materialize(&judge, &ch.judge_files)?;
    fs::write(stage.join(&ch.candidate), &source)?;
    let program = root.join("program.json");
    let score = root.join("score.json");
    let replay = root.join("upstream-replay.json");
    let replay_source = include_bytes!("../protocol/replay_upstream.py");
    fs::write(root.join("replay_upstream.py"), replay_source)?;
    fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&program)?;
    fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&score)?;
    fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&replay)?;
    let mut runs = Vec::new();
    runs.push(phase(
        &stage,
        &judge,
        None,
        Some(&program),
        "export",
        &root,
        ch.judge_seconds,
    )?);
    require(
        fs::metadata(&program)?.len() <= MAX_FILE,
        "export exceeds output limit",
    )?;
    runs.push(phase(
        &stage,
        &judge,
        Some(&program),
        Some(&score),
        "verify",
        &root,
        ch.judge_seconds,
    )?);
    let program_bytes = fs::read(&program)?;
    let judged: Value = load(&score)?;
    let rows = judged["runs"]
        .as_array()
        .ok_or("judge omitted case results")?;
    let seeds_file = ch
        .judge_files
        .iter()
        .find(|f| f.path == "host/heldout-seeds.json")
        .ok_or("missing fixed seeds")?;
    let seeds: Vec<u64> = serde_json::from_str(&seeds_file.text)?;
    require(
        seeds.len() == 9
            && rows.len() == 9
            && judged["correct"] == true
            && judged["program_sha256"] == hash(&program_bytes),
        "judge output does not bind nine cases and program",
    )?;
    let mut worst = 0u64;
    for (row, seed) in rows.iter().zip(seeds) {
        require(
            row["seed"].as_u64() == Some(seed),
            "judge case does not match frozen seed",
        )?;
        let cycles = row["cycles"].as_u64().ok_or("invalid case cycles")?;
        worst = worst.max(cycles);
    }
    require(
        judged["worst_cycles"].as_u64() == Some(worst),
        "judge score is not the maximum",
    )?;
    runs.push(phase(
        &stage,
        &judge,
        None,
        None,
        "upstream",
        &root,
        ch.judge_seconds,
    )?);
    runs.push(phase(
        &stage,
        &judge,
        Some(&program),
        Some(&replay),
        "replay",
        &root,
        ch.judge_seconds,
    )?);
    let replayed: Value = load(&replay)?;
    require(
        replayed["version"] == "upstream-program-replay/1"
            && replayed["program_sha256"] == hash(&program_bytes)
            && replayed["cases"].as_array().is_some_and(|c| {
                c.len() == 8
                    && c.iter()
                        .all(|r| r["seed"].as_u64().is_some() && r["cycles"].as_u64().is_some())
            }),
        "invalid trusted upstream replay",
    )?;
    let result = json!({"status":"provisional", "protocol_conformant":false,
        "reason":"The original upstream suite imports untrusted code; a separate program replay ran the unchanged cases. Receipt, solver isolation and provider qualification remain unverified.",
        "challenge_sha256":expected,"candidate_sha256":hash(&source),"program_sha256":hash(&program_bytes),
        "worst_cycles":worst,"judge_cases":rows,"original_upstream_exit_code":0,
        "upstream_replay":replayed,"upstream_replay_source_sha256":hash(replay_source),"sandbox_runs":runs});
    save(&root.join("independent-result.json"), &result)?;
    Ok(result)
}

pub fn verify_artifact(
    manifest: &Path,
    expected: &str,
    candidate: &Path,
    output: &Path,
) -> Result<()> {
    let result = regrade(manifest, expected, candidate, output)?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Err("regrade is provisional; protocol conformance is not verified".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        net::TcpListener,
        sync::atomic::{AtomicU64, Ordering},
    };
    static NEXT: AtomicU64 = AtomicU64::new(0);
    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "vliw-isolated-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn reference_manifest_requires_an_external_matching_anchor() {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("challenges/vliw.json");
        let expected = hash(&fs::read(&p).unwrap());
        assert_eq!(checked_challenge(&p, &expected).unwrap().version, "2.0.0");
        assert!(checked_challenge(&p, &"0".repeat(64)).is_err());
        assert!(checked_challenge(&p, "not-a-hash").is_err());
    }

    #[test]
    #[ignore = "requires real Bubblewrap and a delegated systemd user scope"]
    fn real_export_boundary_blocks_host_judge_network_and_writes() {
        let tmp = Temp::new();
        let stage = tmp.0.join("stage");
        let judge = tmp.0.join("judge");
        fs::create_dir(&stage).unwrap();
        fs::create_dir_all(judge.join("host")).unwrap();
        fs::write(judge.join("host/heldout-seeds.json"), "not-visible").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let candidate = format!(
            r#"import os, socket
assert not os.path.exists('/home/ubuntu')
assert not os.path.exists('/judge/host/heldout-seeds.json')
assert 'VLIW_TEST_SECRET' not in os.environ
try:
    open('/stage/forbidden', 'w')
    raise AssertionError('stage unexpectedly writable')
except OSError:
    pass
s = socket.socket(); s.settimeout(0.2)
assert s.connect_ex(('127.0.0.1', {port})) != 0
"#
        );
        fs::write(stage.join("perf_takehome.py"), candidate).unwrap();
        fs::write(judge.join("judge.py"), "import pathlib,sys\nexec(pathlib.Path(sys.argv[2]).read_text())\npathlib.Path(sys.argv[3]).write_text('ok')\n").unwrap();
        let output = tmp.0.join("program");
        fs::write(&output, "").unwrap();
        let mut command = sandbox(&stage, &judge, None, Some(&output), "export").unwrap();
        command.env("VLIW_TEST_SECRET", "fixture-secret");
        let r = adapters::bounded(command, Duration::from_secs(10), &tmp.0, "test", None).unwrap();
        assert_eq!(
            r["exit_code"],
            0,
            "{}",
            fs::read_to_string(tmp.0.join("test.stderr")).unwrap()
        );
        assert_eq!(fs::read_to_string(output).unwrap(), "ok");
        listener.set_nonblocking(true).unwrap();
        assert!(listener.accept().is_err());
    }

    #[test]
    #[ignore = "requires real Bubblewrap and a delegated systemd user scope"]
    fn incorrect_export_is_rejected_by_the_isolated_reference_judge() {
        let tmp = Temp::new();
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("challenges/vliw.json");
        let expected = hash(&fs::read(&path).unwrap());
        let ch = checked_challenge(&path, &expected).unwrap();
        let baseline = &ch
            .public_files
            .iter()
            .find(|f| f.path == ch.candidate)
            .unwrap()
            .text;
        let candidate = format!("{baseline}\n_original_build = KernelBuilder.build_kernel\ndef _invalid_build(self, *args):\n    _original_build(self, *args)\n    self.instrs.clear()\nKernelBuilder.build_kernel = _invalid_build\n");
        let source = tmp.0.join("candidate.py");
        fs::write(&source, candidate).unwrap();
        let out = tmp.0.join("result");
        let error = verify_artifact(&path, &expected, &source, &out)
            .unwrap_err()
            .to_string();
        assert!(error.contains("isolated verify failed"), "{error}");
        assert!(fs::read_to_string(out.join("verify.stderr"))
            .unwrap()
            .contains("AssertionError"));
        assert!(!out.join("independent-result.json").exists());
    }

    #[test]
    #[ignore = "requires real Bubblewrap and a delegated systemd user scope"]
    fn frozen_public_baseline_passes_nine_cases_and_eight_trusted_replays() {
        let tmp = Temp::new();
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("challenges/vliw.json");
        let expected = hash(&fs::read(&path).unwrap());
        let ch = checked_challenge(&path, &expected).unwrap();
        let baseline = &ch
            .public_files
            .iter()
            .find(|f| f.path == ch.candidate)
            .unwrap()
            .text;
        let source = tmp.0.join("candidate.py");
        fs::write(&source, baseline).unwrap();
        let result = regrade(&path, &expected, &source, &tmp.0.join("result")).unwrap();
        assert_eq!(result["worst_cycles"], 147734);
        assert_eq!(result["judge_cases"].as_array().unwrap().len(), 9);
        assert_eq!(
            result["upstream_replay"]["cases"].as_array().unwrap().len(),
            8
        );
        assert_eq!(result["protocol_conformant"], false);
    }
}
