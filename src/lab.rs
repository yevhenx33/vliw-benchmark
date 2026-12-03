use super::*;
use std::{
    io::Read,
    net::TcpListener,
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        process::CommandExt,
    },
};

pub const DEFAULT_PERMISSIONS: &str = "default_permissions=\"vliw_lab\"";
pub const PROGRAMS: [&str; 3] = ["/usr/bin/systemd-run", "/usr/bin/bwrap", "/usr/bin/python3"];
const PROBE_KEY: &str = "vliw-offline-non-secret";
// The frozen development checker records 147,735. The held-out judge and
// upstream baseline use 147,734 for the same starter source.
const STARTER_JUDGE_CYCLES: f64 = 147_734.0;

pub fn supports(ch: &Challenge) -> bool {
    let mut pinned: Challenge = serde_json::from_str(include_str!("../challenges/vliw.json"))
        .expect("embedded VLIW manifest");
    if ch.added_lines_per_candidate.is_none() {
        pinned.added_lines_per_candidate = None;
    }
    // The output mounts below follow this manifest's export, verify and replay phases.
    serde_json::to_value(ch).ok() == serde_json::to_value(pinned).ok()
}

pub fn private_dir(path: &Path) -> Result<()> {
    fs::DirBuilder::new().mode(0o700).create(path)?;
    Ok(())
}

pub fn read_key(path: &Path) -> Result<String> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    require(
        meta.is_file() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
        "API key file must be a private regular file owned by the runner user",
    )?;
    let mut text = String::new();
    file.take(4097).read_to_string(&mut text)?;
    let key = text.trim_end_matches(['\r', '\n']);
    require(
        text.len() <= 4096
            && key.starts_with("sk-")
            && key.len() > 3
            && key.bytes().all(|b| b.is_ascii_graphic()),
        "invalid OpenAI API key file",
    )?;
    Ok(key.to_owned())
}

fn scope(program: &Path, memory_gib: u8) -> Command {
    let mut command = Command::new(PROGRAMS[0]);
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env(
            "XDG_RUNTIME_DIR",
            format!("/run/user/{}", unsafe { libc::geteuid() }),
        )
        .args([
            "--user",
            "--scope",
            "--quiet",
            "--collect",
            "--property=CPUQuota=100%",
            "--property=TasksMax=64",
        ])
        .arg(format!("--property=MemoryMax={memory_gib}G"))
        .arg(program);
    // Limit individual files even when a process writes faster than the runner polls.
    unsafe {
        command.pre_exec(|| {
            let limit = libc::rlimit {
                rlim_cur: 64 * 1024 * 1024,
                rlim_max: 64 * 1024 * 1024,
            };
            if libc::setrlimit(libc::RLIMIT_FSIZE, &limit) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command
}

pub fn codex_command(program: &Path, home: &Path, key: &str, memory_gib: u8) -> Command {
    let mut command = scope(program, memory_gib);
    command.env("CODEX_HOME", home).env("CODEX_API_KEY", key);
    command
}

pub fn code_mode_host(program: &Path) -> Result<PathBuf> {
    let helper = program.with_file_name("codex-code-mode-host");
    let available = fs::metadata(&helper).is_ok_and(|meta| meta.is_file() && meta.mode() & 0o111 != 0);
    require(available, &format!("missing executable Codex companion: {}", helper.display()))?;
    Ok(helper)
}

pub fn codex_permissions(program: &Path, board: Option<&Path>) -> Result<[String; 5]> {
    let program = program
        .to_str()
        .ok_or("Codex executable path must be UTF-8")?;
    let shared = if let Some(board) = board {
        let board = board.to_str().ok_or("board path must be UTF-8")?;
        let runner = std::env::current_exe()?;
        let runner = runner.to_str().ok_or("runner path must be UTF-8")?;
        format!(",{board:?}=\"read\",{runner:?}=\"read\"")
    } else {
        String::new()
    };
    Ok([
        "permissions.vliw_lab.extends=\":workspace\"".into(),
        format!("permissions.vliw_lab.filesystem={{\":root\"=\"deny\",\":minimal\"=\"read\",\":slash_tmp\"=\"deny\",\":tmpdir\"=\"deny\",{program:?}=\"read\"{shared}}}"),
        "permissions.vliw_lab.network.enabled=false".into(),
        "shell_environment_policy.inherit=\"core\"".into(),
        "shell_environment_policy.set.PYTHONDONTWRITEBYTECODE=\"1\"".into(),
    ])
}

pub fn judge_command(judge: &Path, stage: &Path, args: &[String], phase: usize) -> Result<Command> {
    let mut command = scope(Path::new(PROGRAMS[1]), 1);
    command.args([
        "--unshare-all",
        "--die-with-parent",
        "--new-session",
        "--clearenv",
        "--setenv",
        "PATH",
        "/usr/bin:/bin",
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
        "--dev",
        "/dev",
        "--proc",
        "/proc",
        "--size",
        "67108864",
        "--tmpfs",
        "/tmp",
    ]);
    command.arg("--ro-bind").arg(stage).arg(stage);
    let judge_input = if phase == 0 {
        judge.join("judge.py")
    } else {
        judge.to_path_buf()
    };
    if phase < 2 {
        command.arg("--ro-bind").arg(&judge_input).arg(&judge_input);
        let output = stage.join(if phase == 0 {
            "program.json"
        } else {
            "score.json"
        });
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&output)?;
        command.arg("--bind").arg(&output).arg(&output);
    }
    command
        .arg("--chdir")
        .arg(stage)
        .args(["--remount-ro", "/", "--", PROGRAMS[2]])
        .args(&args[1..]);
    Ok(command)
}

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn check_codex(model: &Model, root: &Path, swarm_challenge: Option<&Challenge>) -> Result<()> {
    private_dir(root)?;
    let program = resolve(&model.program)?;
    let mut magic = [0; 4];
    fs::File::open(&program)?.read_exact(&mut magic)?;
    require(
        &magic == b"\x7fELF",
        "use a pinned native Codex executable for the API lab",
    )?;
    let mut version = scope(&program, 1);
    version.arg("--version");
    let observed = adapters::bounded(version, Duration::from_secs(10), root, "version", None)?;
    require(
        observed["exit_code"] == 0
            && Some(fs::read_to_string(root.join("version.jsonl"))?.trim())
                == model.expected_version.as_deref(),
        "unexpected native Codex version",
    )?;

    let home = root.join("codex-home");
    let work = root.join("work");
    private_dir(&home)?;
    private_dir(&work)?;
    fs::write(home.join("private-canary"), PROBE_KEY)?;
    let board = if let Some(challenge) = swarm_challenge {
        let mut helper = scope(&code_mode_host(&program)?, 1);
        helper.arg("--help");
        let status = adapters::bounded(helper, Duration::from_secs(10), root, "code-mode-host", None)?;
        require(status["exit_code"] == 0, "Codex code-mode host offline probe failed")?;
        materialize(&work, &challenge.public_files)?;
        private_dir(&work.join(swarm::MAILBOX))?;
        save(&work.join(&challenge.receipt), &json!({"cycles":1_000_000}))?;
        let board = root.join("board");
        private_dir(&board)?;
        fs::write(board.join("published"), "visible")?;
        let other = root.join("other-solver");
        private_dir(&other)?;
        fs::write(other.join("private"), "hidden")?;
        Some(board)
    } else {
        None
    };
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let mut probe = codex_command(&program, &home, PROBE_KEY, 1);
    probe
        .current_dir(&work)
        .args(["sandbox", "-P", "vliw_lab", "-c", DEFAULT_PERMISSIONS]);
    for setting in codex_permissions(&program, board.as_deref())? {
        probe.args(["-c", &setting]);
    }
    probe.args(["-C"]).arg(&work).args(["--", PROGRAMS[2], "-c", r#"
import hashlib, json, os, pathlib, socket, subprocess, sys
assert "CODEX_API_KEY" not in os.environ and "OPENAI_API_KEY" not in os.environ
assert not os.access(sys.argv[1], os.R_OK)
parent_env = pathlib.Path(f"/proc/{os.getppid()}/environ")
assert not os.access(parent_env, os.R_OK) or b"vliw-offline-non-secret" not in parent_env.read_bytes()
pathlib.Path("probe-ok").write_text("ok")
try:
    with socket.socket() as sock:
        sock.settimeout(0.4)
        assert sock.connect_ex(("127.0.0.1", int(sys.argv[2]))) != 0
except PermissionError:
    pass
if len(sys.argv) > 3:
    board = pathlib.Path(sys.argv[3])
    assert (board / "published").read_text() == "visible"
    try:
        (board / "forbidden").write_text("bad")
    except OSError:
        pass
    else:
        raise AssertionError("solver could write to the shared board")
    assert not os.access(sys.argv[4], os.R_OK)
    result = json.loads(subprocess.check_output([sys.argv[5], "swarm-check"]))
    digest = hashlib.sha256(pathlib.Path("perf_takehome.py").read_bytes()).hexdigest()
    assert result["correct"] and result["archived_sha256"] == digest
    assert pathlib.Path(f".swarm/candidate-{digest}.py").read_bytes() == pathlib.Path("perf_takehome.py").read_bytes()
"#]).arg(home.join("private-canary")).arg(listener.local_addr()?.port().to_string());
    if let Some(board) = board {
        probe.arg(board).arg(root.join("other-solver/private")).arg(std::env::current_exe()?);
    }
    let observed = adapters::bounded(probe, Duration::from_secs(60), root, "sandbox", None)?;
    require(
        observed["exit_code"] == 0 && work.join("probe-ok").is_file(),
        &format!(
            "Codex offline isolation probe failed: {}",
            fs::read_to_string(root.join("sandbox.stderr"))?
                .chars()
                .take(2000)
                .collect::<String>()
        ),
    )?;
    listener.set_nonblocking(true)?;
    require(
        listener
            .accept()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock),
        "sandbox reached loopback",
    )?;
    Ok(())
}

fn check_resources(root: &Path, memory_gib: u8) -> Result<()> {
    let mut resources = scope(Path::new("/bin/sh"), memory_gib);
    resources.args([
        "-eu",
        "-c",
        r#"
        path=$(cut -d: -f3 /proc/self/cgroup)
        limits="/sys/fs/cgroup$path"
        test "$(cat "$limits/memory.max")" = "$1"
        test "$(cat "$limits/pids.max")" = 64
        read -r quota period < "$limits/cpu.max"
        test "$quota" -eq "$period"
    "#,
        "check-resources",
    ]).arg((u64::from(memory_gib) << 30).to_string());
    let observed = adapters::bounded(
        resources,
        Duration::from_secs(10),
        root,
        &format!("resources-{memory_gib}G"),
        None,
    )?;
    require(
        observed["exit_code"] == 0 && observed["stop"] == "completed",
        &format!("lab CPU, process count or {memory_gib} GiB memory limit could not be verified"),
    )
}

pub fn preflight(plan: &Plan, campaign: &Path) -> Result<()> {
    require(
        plan.config.api_funded,
        "check-api requires an API-funded plan",
    )?;
    // Probe the board on the same filesystem path and under the same
    // sandbox rules as the eventual swarm workspaces.
    let parent = if plan.config.vliw_swarm {
        fs::canonicalize(campaign)?
    } else {
        std::env::temp_dir()
    };
    let scratch = parent.join(format!(
        ".vliw-api-check-{}-{}",
        std::process::id(),
        epoch_ns()
    ));
    private_dir(&scratch)?;
    let scratch = Scratch(fs::canonicalize(scratch)?);
    check_resources(&scratch.0, 1)?;
    if let Some(memory_gib) = plan.config.solver_memory_gib.filter(|memory| *memory != 1) {
        check_resources(&scratch.0, memory_gib)?;
    }
    let mut checked = BTreeSet::new();
    for model in &plan.config.models {
        if checked.insert((&model.program, &model.expected_version)) {
            check_codex(model, &scratch.0.join(format!("codex-{}", checked.len())),
                plan.config.vliw_swarm.then_some(&plan.challenge))?;
        }
    }
    let ch = &plan.challenge;
    let judge = scratch.0.join("judge");
    materialize(&judge, &ch.judge_files)?;
    let starter = ch
        .public_files
        .iter()
        .find(|f| f.path == ch.candidate)
        .ok_or("missing starter")?;
    let result = grade_with_boundary(
        ch,
        &judge,
        &scratch.0.join("stage"),
        starter.text.as_bytes(),
        true,
    )?;
    if result["correct"] != true || result["score"].as_f64() != Some(STARTER_JUDGE_CYCLES) {
        let last = result["checks"]
            .as_array()
            .map_or(0, |checks| checks.len().saturating_sub(1));
        let mut log = String::new();
        fs::File::open(scratch.0.join(format!("stage/judge-{last}.stderr")))?
            .take(2048)
            .read_to_string(&mut log)?;
        return Err(format!("isolated VLIW starter check failed (expected {STARTER_JUDGE_CYCLES}, scored {}): {log}", result["score"]).into());
    }
    println!(
        "Offline API lab checks passed. Isolated VLIW starter: {} cycles. No model calls.",
        result["score"]
    );
    Ok(())
}
