// Offline test fixture only. It does not call a provider or qualify Codex.
use std::{
    env, fs,
    io::{self, Read},
    path::PathBuf,
    process::{exit, Command},
    thread,
    time::Duration,
};
fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args == ["--version"] {
        println!("codex-cli 0.164.0");
        return;
    }
    if args.first().map(String::as_str) == Some("sandbox") {
        let cwd = args.windows(2).find(|a| a[0] == "-C").unwrap()[1].clone();
        let split = args.iter().position(|a| a == "--").unwrap();
        let status = Command::new("/usr/bin/bwrap")
            .args([
                "--unshare-all",
                "--die-with-parent",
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
                "--tmpfs",
                "/tmp",
                "--bind",
            ])
            .arg(&cwd)
            .arg(&cwd)
            .args(["--chdir", &cwd, "--remount-ro", "/", "--"])
            .args(&args[split + 1..])
            .status()
            .unwrap();
        exit(status.code().unwrap_or(1));
    }
    assert!(args.iter().any(|a| a == "exec"));
    let mut prompt = String::new();
    io::stdin().read_to_string(&mut prompt).unwrap();
    assert!(prompt.contains("host-checkpoint-v1"));
    println!("{{\"type\":\"thread.started\",\"thread_id\":\"fixture-root\"}}");
    println!("{{\"type\":\"turn.started\"}}");
    let home = PathBuf::from(env::var("CODEX_HOME").unwrap()).join("sessions/day");
    fs::create_dir_all(&home).unwrap();
    fs::write(home.join("fixture.jsonl"), concat!(
        "{\"type\":\"session_meta\",\"payload\":{\"id\":\"fixture-root\",\"parent_thread_id\":null,\"cli_version\":\"0.164.0\",\"model_provider\":\"openai\"}}\n",
        "{\"type\":\"turn_context\",\"payload\":{\"model\":\"fixture-model\",\"effort\":\"low\",\"approval_policy\":\"never\",\"sandbox_policy\":{\"network_access\":false},\"permission_profile\":{\"network\":\"restricted\"}}}\n",
        "{\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"total_token_usage\":{\"input_tokens\":100,\"cached_input_tokens\":0,\"output_tokens\":10,\"cache_write_input_tokens\":0,\"total_tokens\":110}}}}\n",
        "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\"}}\n"
    )).unwrap();
    let mut source = fs::read_to_string("perf_takehome.py").unwrap();
    if !cfg!(vliw_valid) {
        source.push_str("\n_original_build = KernelBuilder.build_kernel\ndef _invalid_build(self, *args):\n    _original_build(self, *args)\n    self.instrs.clear()\nKernelBuilder.build_kernel = _invalid_build\n");
    }
    fs::write("selected.py", source).unwrap();
    let digest = Command::new("/usr/bin/sha256sum")
        .arg("selected.py")
        .output()
        .unwrap();
    let digest = String::from_utf8(digest.stdout).unwrap();
    fs::write(
        "request.tmp",
        format!(
            "{{\"sequence\":1,\"sha256\":\"{}\"}}",
            digest.split_whitespace().next().unwrap()
        ),
    )
    .unwrap();
    fs::rename("request.tmp", "host-selection-request.json").unwrap();
    println!("{{\"type\":\"turn.completed\",\"usage\":{{\"input_tokens\":100,\"cached_input_tokens\":0,\"output_tokens\":10,\"cache_write_input_tokens\":0}}}}");
    thread::sleep(Duration::from_millis(100));
}
