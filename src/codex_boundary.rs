//! Offline preflight for a narrowly scoped Codex command sandbox. This does not
//! qualify an actual model session or make a benchmark protocol-conformant.
use super::*;
use std::os::unix::net::UnixListener;
use std::{io::Read, net::TcpListener};

pub fn options(native: &Path) -> Result<Vec<String>> {
    let path = native.to_str().ok_or("non-UTF-8 Codex executable path")?;
    let fs = format!("permissions.vliw_solo.filesystem={{\":root\"=\"deny\",\":minimal\"=\"read\",\":slash_tmp\"=\"deny\",\":tmpdir\"=\"deny\",{path:?}=\"read\"}}");
    Ok(vec![
        "permissions.vliw_solo.extends=\":workspace\"".into(),
        fs,
        "permissions.vliw_solo.network.enabled=false".into(),
        "shell_environment_policy.inherit=\"core\"".into(),
        "shell_environment_policy.set.PYTHONDONTWRITEBYTECODE=\"1\"".into(),
    ])
}

pub fn executable_hash(path: &Path) -> Result<String> {
    let mut f = fs::File::open(path)?;
    let metadata = f.metadata()?;
    require(
        metadata.is_file() && metadata.len() <= 536_870_912,
        "invalid or oversized Codex executable",
    )?;
    let mut magic = [0u8; 4];
    f.read_exact(&mut magic)?;
    require(
        magic == *b"\x7fELF",
        "use the native Codex binary, not the Node launcher",
    )?;
    let mut digest = Sha256::new();
    digest.update(magic);
    let mut block = [0u8; 65536];
    loop {
        let n = f.read(&mut block)?;
        if n == 0 {
            break;
        }
        digest.update(&block[..n]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

pub fn preflight(native: &Path, output: &Path) -> Result<()> {
    let native = fs::canonicalize(native)?;
    let binary_hash = executable_hash(&native)?;
    let settings = options(&native)?;
    fs::create_dir(output)?;
    let root = fs::canonicalize(output)?;
    let settings_bytes = serde_json::to_vec(&settings)?;
    fs::write(root.join("profile-settings.json"), &settings_bytes)?;
    let work = root.join("work");
    let home = root.join("codex-home");
    fs::create_dir(&work)?;
    fs::create_dir(&home)?;
    fs::write(work.join("public-canary"), b"public")?;
    fs::write(root.join("private-canary"), b"private")?;
    let mut resources = Command::new("/usr/bin/systemd-run");
    resources.args(["--user", "--scope", "--quiet", "--collect", "--property=MemoryMax=1G", "--property=TasksMax=64", "--property=CPUQuota=100%", "/bin/sh", "-c", r#"set -eu; p=$(cut -d: -f3 /proc/self/cgroup); cat "/sys/fs/cgroup$p/memory.max" "/sys/fs/cgroup$p/pids.max" "/sys/fs/cgroup$p/cpu.max""#]);
    let resource_result = adapters::bounded(
        resources,
        Duration::from_secs(10),
        &root,
        "resource-scope",
        None,
    )?;
    require(
        resource_result["exit_code"] == 0 && resource_result["stop"] == "completed",
        "resource scope preflight failed",
    )?;
    let values = fs::read_to_string(root.join("resource-scope.jsonl"))?;
    let mut lines = values.lines();
    let memory = lines.next().and_then(|s| s.parse::<u64>().ok());
    let tasks = lines.next().and_then(|s| s.parse::<u64>().ok());
    let cpu: Vec<_> = lines
        .next()
        .unwrap_or("")
        .split_whitespace()
        .filter_map(|s| s.parse::<u64>().ok())
        .collect();
    require(
        memory == Some(1_073_741_824) && tasks == Some(64) && cpu.len() == 2 && cpu[0] == cpu[1],
        "resource scope limits do not match the configured bounds",
    )?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let unix_listener = UnixListener::bind(root.join("private.sock"))?;
    let port = listener.local_addr()?.port();
    let mut cmd = Command::new("/usr/bin/systemd-run");
    cmd.args([
        "--user",
        "--scope",
        "--quiet",
        "--collect",
        "--property=MemoryMax=1G",
        "--property=TasksMax=64",
        "--property=CPUQuota=100%",
    ])
    .arg(&native)
    .args(["sandbox", "-P", "vliw_solo"]);
    for setting in &settings {
        cmd.arg("-c").arg(setting);
    }
    cmd.arg("-C").arg(&work).args(["--", "/bin/sh", "-c", r#"
        set -eu
        test -r "$1/public-canary"
        printf approved > "$1/workspace-write"
        test ! -r "$2/private-canary"
        test -z "${VLIW_TEST_SENTINEL:-}"
        test -z "${OPENAI_API_KEY:-}"
        test -z "${CODEX_API_KEY:-}"
        test -z "${CODEX_HOME:-}"
        test "${PYTHONDONTWRITEBYTECODE:-}" = 1
        python3 -c 'import socket,sys; exec("try:\n s=socket.socket(); s.settimeout(.2); assert s.connect_ex((\"127.0.0.1\",int(sys.argv[1]))) != 0\nexcept PermissionError:\n pass")' "$3"
        python3 -c 'import socket,sys; exec("try:\n s=socket.socket(socket.AF_UNIX); s.settimeout(.2); assert s.connect_ex(sys.argv[1]) != 0\nexcept PermissionError:\n pass")' "$2/private.sock"
        printf 'boundary-ok\n'
    "#, "preflight"]).arg(&work).arg(&root).arg(port.to_string());
    cmd.env("CODEX_HOME", &home)
        .env("VLIW_TEST_SENTINEL", "non-secret-canary")
        .env("OPENAI_API_KEY", "non-secret-canary")
        .env("CODEX_API_KEY", "non-secret-canary");
    let execution = adapters::bounded(cmd, Duration::from_secs(20), &root, "codex-sandbox", None)?;
    require(
        execution["exit_code"] == 0 && execution["stop"] == "completed",
        "Codex sandbox preflight failed; inspect codex-sandbox.stderr",
    )?;
    require(
        fs::read(work.join("workspace-write"))? == b"approved",
        "Codex sandbox did not preserve workspace access",
    )?;
    listener.set_nonblocking(true)?;
    let error = listener
        .accept()
        .err()
        .ok_or("Codex sandbox reached host network")?;
    require(
        error.kind() == std::io::ErrorKind::WouldBlock,
        "could not check host listener",
    )?;
    unix_listener.set_nonblocking(true)?;
    let error = unix_listener
        .accept()
        .err()
        .ok_or("Codex sandbox reached private socket")?;
    require(
        error.kind() == std::io::ErrorKind::WouldBlock,
        "could not check private socket",
    )?;
    let record = json!({"profile":"vliw-solo-boundary/1", "native_codex_sha256":binary_hash,
        "profile_settings_sha256":hash(&settings_bytes), "execution":execution,
        "workspace_write":true,"outside_read_denied":true,"environment_canary_absent":true,"host_loopback_denied":true,"private_socket_denied":true,"resource_scope_probe":resource_result,
        "live_agent_qualified":false,"note":"Offline command sandbox probe only; does not prove model session, all tools or protocol conformance."});
    save(&root.join("codex-boundary.json"), &record)?;
    println!("{}", serde_json::to_string_pretty(&record)?);
    Ok(())
}
