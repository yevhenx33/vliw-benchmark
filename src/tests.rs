use super::*;
use std::{
    sync::atomic::{AtomicU64, Ordering},
    thread,
};
static NEXT: AtomicU64 = AtomicU64::new(0);
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("harness-bench-test-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir(&p).unwrap();
        Self(p)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn file(path: &str, text: &str) -> FrozenFile {
    FrozenFile { path: path.into(), text: text.into(), sha256: hash(text.as_bytes()) }
}
fn fixture() -> (Config, Challenge) {
    let config:Config=serde_json::from_value(json!({"schema_version":1,"seconds":1,"repeats":3,"seed":41,"tiers":["light","high"],"presets":{"solo":[0],"teams":[0,1,2,3,4,5]},
        "models":[{"id":"fixture-model","adapter":"command_v1","program":"/bin/sh","args":["-c","cat >/dev/null; printf '%s\\n' '{\"type\":\"benchmark.context\",\"id\":\"root\",\"parent\":null,\"model\":\"fixture-model\",\"effort\":\"{effort}\",\"complete\":true,\"usage\":{\"input_tokens\":100,\"cached_input_tokens\":50,\"output_tokens\":10}}'"],"tiers":{"light":"low","high":"high"},"max_workers":5,"pricing":{"label":"fixture","input_per_million":2,"cached_per_million":0.1,"output_per_million":10}}]})).unwrap();
    let ch = Challenge {
        schema_version: 1,
        id: "number".into(),
        version: "1".into(),
        prompt: "Return the number 7 using supplied checker.".into(),
        public_files: vec![file("candidate.txt", "7\n"), file("instructions.txt", "Do not edit")],
        judge_files: vec![file(
            "judge.sh",
            "test \"$(cat candidate.txt)\" = 7 || exit 1\nprintf '%s' '{\"correct\":true,\"value\":7}' > score.json\n",
        )],
        protected: vec!["instructions.txt".into()],
        candidate: "candidate.txt".into(),
        submission: "selected.txt".into(),
        receipt: "selected.json".into(),
        submission_target: "candidate.txt".into(),
        added_lines_per_candidate: Some(5),
        judge_commands: vec![vec!["/bin/sh".into(), "{judge}/judge.sh".into()]],
        judge_seconds: 1,
        score_file: "score.json".into(),
        score_pointer: "/value".into(),
        direction: "min".into(),
        initial_receipt: json!({}),
        provenance: Value::Null,
    };
    (config, ch)
}
#[test]
fn matrices_repeats_and_unsupported_are_explicit() {
    let (mut c, ch) = fixture();
    c.tiers = vec!["light".into(), "medium".into(), "high".into(), "extra-high".into()];
    validate(&c, &ch, "teams").unwrap();
    let grid = cells(&c, "teams");
    assert_eq!(grid.len(), 72);
    assert_eq!(cells(&c, "solo").len(), 12);
    assert_eq!(grid.iter().filter(|x| x.unavailable.is_some()).count(), 36);
    assert_eq!(grid.iter().map(|x| &x.id).collect::<BTreeSet<_>>().len(), 72);
    assert_eq!(serde_json::to_value(&grid).unwrap(), serde_json::to_value(cells(&c, "teams")).unwrap());
    c.repeats = 1;
    assert_eq!(cells(&c, "solo").len(), 4);
    c.models[0].max_workers = 0;
    assert!(cells(&c, "teams").iter().filter(|x| x.workers > 0).all(|x| x.unavailable.is_some()));
    c.models[0].unavailable_tiers.insert("high".into(), "provider does not offer this setting".into());
    let known = cells(&c, "solo").into_iter().find(|cell| cell.tier == "high").unwrap();
    assert_eq!(known.effort.as_deref(), Some("high"));
    assert_eq!(known.unavailable.as_deref(), Some("provider does not offer this setting"));
    c.models[0].unavailable_tiers.insert("medium".into(), "no native mapping".into());
    assert!(validate(&c, &ch, "solo").is_err());
}

#[test]
fn comparison_example_uses_same_solo_prompt_and_ten_minute_budget() {
    let config: Config = serde_json::from_str(include_str!("../examples-compare.json")).unwrap();
    let challenge: Challenge = serde_json::from_str(include_str!("../challenges/vliw.json")).unwrap();
    validate(&config, &challenge, "solo").unwrap();
    let cells = cells(&config, "solo");
    assert_eq!(config.seconds, 600);
    assert_eq!(cells.len(), 2);
    assert!(cells.iter().all(|c| c.workers == 0 && c.effort.as_deref() == Some("xhigh") && c.unavailable.is_none()));
    assert_eq!(effective_prompt(&challenge, &cells[0], config.seconds, false), effective_prompt(&challenge, &cells[1], config.seconds, false));
    let a = &config.models[0];
    let b = &config.models[1];
    assert_ne!(a.id, b.id);
    assert_eq!((&a.adapter, &a.program, &a.expected_version, &a.codex_home, &a.args), (&b.adapter, &b.program, &b.expected_version, &b.codex_home, &b.args));
}

#[test]
fn sol_astra_lab_plan_contains_24_api_funded_solo_attempts() {
    let c: Config = serde_json::from_str(include_str!("../lab-sol-astra.json")).unwrap();
    let ch: Challenge = serde_json::from_str(include_str!("../challenges/vliw.json")).unwrap();
    validate(&c, &ch, "solo").unwrap();
    let grid = cells(&c, "solo");
    assert_eq!(c.parallelism, 2);
    assert!(c.api_funded);
    assert_eq!(c.seconds, 600);
    assert_eq!(grid.len(), 24);
    assert_eq!(grid.iter().map(|x| &x.id).collect::<BTreeSet<_>>().len(), 24);
    for model in [&c.models[0], &c.models[1]] {
        assert_eq!(model.tiers.values().map(String::as_str).collect::<BTreeSet<_>>(), BTreeSet::from(["low", "medium", "high", "xhigh"]));
    }
    assert_eq!(c.models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["gpt-6.2-sol", "gpt-6.2-astra"]);
    assert!(grid.iter().all(|x| x.workers == 0 && x.unavailable.is_none()));
}

#[test]
fn api_fast_mode_is_an_explicit_codex_override() {
    let mut config: Config = serde_json::from_str(include_str!("../lab-sol-astra.json")).unwrap();
    let challenge: Challenge = serde_json::from_str(include_str!("../challenges/vliw.json")).unwrap();
    config.models[0].service_tier = Some("fast".into());
    config.models[0].program = "/bin/sh".into();
    validate(&config, &challenge, "solo").unwrap();
    let cell = cells(&config, "solo").into_iter().find(|cell| cell.model_index == 0).unwrap();
    let scratch = Temp::new();
    let command = adapters::command(&config.models[0], &cell, &scratch.0, &scratch.0, Some(("dummy", &scratch.0, 1)), None, false).unwrap();
    let args = command.get_args().collect::<Vec<_>>();
    assert!(args.windows(2).any(|pair| pair == ["-c", "service_tier=\"fast\""]));
    config.models[0].service_tier = Some("ultrafast".into());
    assert!(validate(&config, &challenge, "solo").is_err());
}

#[test]
fn solver_memory_override_leaves_the_judge_at_default() {
    let mut config: Config = serde_json::from_str(include_str!("../lab-sol-astra.json")).unwrap();
    let challenge: Challenge = serde_json::from_str(include_str!("../challenges/vliw.json")).unwrap();
    let scratch = Temp::new();
    let model = &config.models[0];
    let solver = lab::codex_command(Path::new(&model.program), &scratch.0, "dummy", 4);
    assert!(solver.get_args().any(|arg| arg == "--property=MemoryMax=4G"));
    let judge = lab::judge_command(&scratch.0, &scratch.0, &["python3".into(), "script.py".into()], 2).unwrap();
    assert!(judge.get_args().any(|arg| arg == "--property=MemoryMax=1G"));
    config.solver_memory_gib = Some(4);
    validate(&config, &challenge, "solo").unwrap();
    config.solver_memory_gib = Some(5);
    assert!(validate(&config, &challenge, "solo").is_err());
}

fn parallel_fixture(fail_first: bool) {
    let t = Temp::new();
    let gates = t.0.join("gates");
    fs::create_dir(&gates).unwrap();
    let (mut c, mut ch) = fixture();
    let lab: Config = serde_json::from_str(include_str!("../lab-sol-astra.json")).unwrap();
    c.parallelism = lab.parallelism;
    c.repeats = lab.repeats;
    c.tiers = lab.tiers;
    c.seconds = 4;
    let mut fixture_model = c.models.remove(0);
    for m in lab.models {
        fixture_model.id = m.id;
        fixture_model.tiers = m.tiers;
        fixture_model.args = vec!["-c".into(), r#"
            set -eu
            root=$1
            id=$(basename "$(dirname "$2")")
            peer=$(cat "$root/$id.peer")
            while IFS= read -r prior; do
                test -e "$root/$prior.graded"
            done < "$root/$id.prior"
            test ! -e "$root/$id.started"
            touch "$root/$id.started"
            while [ ! -e "$root/$peer.started" ]; do sleep 0.01; done
            printf '{"type":"benchmark.context","id":"%s","parent":null,"model":"%s","effort":"%s","complete":true,"usage":{"input_tokens":100,"cached_input_tokens":50,"output_tokens":10}}\n' "$id" "$3" "$4"
            touch "$root/$id.done"
            test ! -e "$root/$id.fail"
        "#.into(), "fixture".into(), gates.to_string_lossy().into_owned(), "{workspace}".into(), "{model}".into(), "{effort}".into()];
        c.models.push(fixture_model.clone());
    }
    ch.judge_files[0] = file("judge.sh", r#"
        set -eu
        id=$(basename "$(dirname "$PWD")")
        peer=$(cat "$1/$id.peer")
        test -e "$1/$id.done"
        test -e "$1/$peer.done"
        test "$(cat candidate.txt)" = 7
        printf '%s' '{"correct":true,"value":7}' > score.json
        touch "$1/$id.graded"
    "#);
    ch.judge_commands[0].push(gates.to_string_lossy().into_owned());
    let grid = cells(&c, "solo");
    let mut prior = String::new();
    for pair in grid.chunks_exact(2) {
        fs::write(gates.join(format!("{}.peer", pair[0].id)), &pair[1].id).unwrap();
        fs::write(gates.join(format!("{}.peer", pair[1].id)), &pair[0].id).unwrap();
        for cell in pair {
            fs::write(gates.join(format!("{}.prior", cell.id)), &prior).unwrap();
        }
        prior = format!("{}\n{}\n", pair[0].id, pair[1].id);
    }
    if fail_first {
        fs::write(gates.join(format!("{}.fail", grid[0].id)), b"").unwrap();
    }
    let root = t.0.join("campaign");
    prepare(c, ch, "solo", &root).unwrap();
    assert!(run_campaign(&root, Some(Path::new("/not-a-key"))).is_err());
    assert!(!root.join("started").exists());
    run(&root).unwrap();
    assert!(run(&root).is_err());

    let completed = if fail_first { 2 } else { 24 };
    for (i, cell) in grid.iter().enumerate() {
        let result_path = root.join(format!("{}.json", cell.id));
        assert_eq!(gates.join(format!("{}.started", cell.id)).exists(), i < completed);
        if i >= completed {
            assert!(!result_path.exists());
            continue;
        }
        let r: Value = load(&result_path).unwrap();
        assert_eq!(r["cell"]["id"], cell.id);
        assert_eq!(r["valid"], !(fail_first && i == 0), "{r}");
        assert_eq!(r["grading"]["score"], 7.0);
        assert_eq!(r["accounting"]["recorded_input"], 100);
    }
    let report = report_value(&root).unwrap();
    assert_eq!(report["planned_cells"], 24);
    assert_eq!(report["cells_with_cost"], completed);
    let unfinished: u64 = report["groups"].as_array().unwrap().iter().map(|g| g["unfinished"].as_u64().unwrap()).sum();
    assert_eq!(unfinished, 24 - completed as u64);
}

#[test]
fn offline_parallel_matrix_overlaps_solvers_and_drains_before_judging() {
    parallel_fixture(false);
}

#[test]
fn offline_parallel_infrastructure_failure_drains_peer_then_stops_admission() {
    parallel_fixture(true);
}

#[test]
fn api_key_input_requires_an_owner_only_regular_file() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let t = Temp::new();
    let key = t.0.join("key");
    fs::write(&key, "sk-offline-canary\n").unwrap();
    fs::set_permissions(&key, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(lab::read_key(&key).unwrap_err().to_string().contains("private regular file"));
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(lab::read_key(&key).unwrap(), "sk-offline-canary");
    let link = t.0.join("key-link");
    symlink(&key, &link).unwrap();
    assert!(lab::read_key(&link).is_err());
}
#[test]
fn plan_does_not_execute_adapter() {
    let t = Temp::new();
    let (mut c, ch) = fixture();
    c.models[0].program = "/nonexistent-model-command".into();
    let config = t.0.join("config.json");
    let challenge = t.0.join("challenge.json");
    save(&config, &c).unwrap();
    save(&challenge, &ch).unwrap();
    cli(&["bench".into(), "plan".into(), config.display().to_string(), "solo".into(), challenge.display().to_string()]).unwrap();
    assert_eq!(fs::read_dir(&t.0).unwrap().count(), 2);
}

#[test]
fn host_checkpoint_configuration_requires_solo_native_adapter_and_frozen_challenge() {
    let (mut c, ch) = fixture();
    c.checkpoint_mode = Some("host_v1".into());
    assert!(validate(&c, &ch, "solo").is_err());
    c.models[0].adapter = "codex_exec".into();
    c.models[0].args.clear();
    c.models[0].codex_home = Some("/tmp/fixture-home".into());
    let reference: Challenge = serde_json::from_str(include_str!("../challenges/vliw.json")).unwrap();
    assert!(validate(&c, &reference, "solo").is_ok());
    assert!(validate(&c, &reference, "teams").is_err());
    let mut changed = reference;
    changed.prompt.push_str(" modified");
    assert!(validate(&c, &changed, "solo").is_err());
}

#[test]
fn host_selection_request_is_allowed_only_in_the_new_configuration() {
    let t = Temp::new();
    let (_, ch) = fixture();
    materialize(&t.0, &ch.public_files).unwrap();
    fs::write(t.0.join("host-selection-request.json"), "{}").unwrap();
    assert!(source_limits_with_mailbox(&t.0, &ch, 0, false, false).is_err());
    assert!(source_limits_with_mailbox(&t.0, &ch, 0, false, true).is_ok());
    fs::create_dir(t.0.join("__pycache__")).unwrap();
    fs::write(t.0.join("__pycache__/hidden.py"), "x").unwrap();
    assert!(source_limits_with_mailbox(&t.0, &ch, 0, false, true).is_err());
}

#[test]
#[ignore = "requires a delegated systemd user scope; local fake adapter only"]
fn host_mode_preserves_observed_selection_but_does_not_claim_qualification() {
    let t = Temp::new();
    let (mut c, mut ch) = fixture();
    c.checkpoint_mode = Some("host_v1".into());
    c.tiers = vec!["light".into()];
    c.models[0].args[1].push_str("; printf '7\\n\\n' > selected.py; s=$(sha256sum selected.py | cut -d ' ' -f1); printf '{\"sequence\":1,\"sha256\":\"%s\"}' \"$s\" > request.tmp; mv request.tmp host-selection-request.json; sleep 0.1");
    ch.submission = "selected.py".into();
    let cell = cells(&c, "solo").remove(0);
    let plan = Plan { schema_version: 1, preset: "solo".into(), config: c, challenge: ch, cells: vec![cell.clone()], runner_sha256: String::new(), programs: BTreeMap::new() };
    let solver = prepare_solver(&t.0, &plan, &cell).unwrap();
    let row = finish(&plan.challenge, solve(solver, &plan, &cell, None, None).unwrap(), false);
    assert_eq!(row["valid"], false);
    assert!(row["failures"].as_array().unwrap().iter().any(|x| x == "host checkpoint configuration is not yet protocol-qualified"));
    assert_eq!(fs::read(t.0.join(&cell.id).join("host-selected")).unwrap(), b"7\n\n");
    assert_eq!(row["receipt"]["sequence"], 1);
}

#[test]
#[ignore = "requires tmpfs capacity, real Bubblewrap, rustc and a delegated systemd user scope"]
fn host_campaign_runs_offline_fake_without_certifying_an_invalid_candidate() {
    let t = Temp::new();
    let binary = t.0.join("fake-codex");
    let fixture_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake_codex.rs");
    let built = Command::new("rustc").args(["--edition", "2021"]).arg(fixture_path).arg("-o").arg(&binary).status().unwrap();
    assert!(built.success());
    let home = t.0.join("codex-home"); fs::create_dir(&home).unwrap();
    let shm = PathBuf::from(format!("/dev/shm/vliw-host-campaign-test-{}-{}", std::process::id(), epoch_ns()));
    fs::create_dir(&shm).unwrap();
    let _cleanup = Temp(shm.clone());
    let (mut config, _) = fixture();
    config.checkpoint_mode = Some("host_v1".into()); config.tiers = vec!["light".into(), "medium".into(), "high".into()]; config.repeats = 1;
    config.models[0].unavailable_tiers.insert("high".into(), "provider does not offer this setting".into());
    config.models[0].adapter = "codex_exec".into(); config.models[0].program = binary.display().to_string();
    config.models[0].args.clear(); config.models[0].max_workers = 0;
    config.models[0].expected_version = Some("codex-cli 0.164.0".into());
    config.models[0].codex_home = Some(home.display().to_string());
    let challenge: Challenge = serde_json::from_str(include_str!("../challenges/vliw.json")).unwrap();
    let root = shm.join("campaign");
    prepare(config, challenge, "solo", &root).unwrap();
    run(&root).unwrap();
    let plan: Plan = load(&root.join("plan.json")).unwrap();
    let cell = plan.cells.iter().find(|cell| cell.tier == "light").unwrap();
    let result: Value = load(&root.join(format!("{}.json", cell.id))).unwrap();
    assert_eq!(result["receipt"]["sequence"], 1);
    assert_eq!(result["grading"]["correct"], false);
    assert_eq!(result["valid"], false);
    assert!(result["failures"].as_array().unwrap().iter().any(|x| x == "host checkpoint configuration is not yet protocol-qualified"));
    assert_eq!(report_value(&root).unwrap()["groups"][0]["valid"], 0);
    let anchor = hash(&fs::read(root.join("plan.json")).unwrap());
    let export = t.0.join("export");
    receipt_export::export(&root, &anchor, &export).unwrap();
    let coverage: Value = load(&export.join("coverage.json")).unwrap();
    assert_eq!(coverage["receipts"], 2);
    assert_eq!(coverage["unavailable_without_v1_receipt"], 1);
    let unavailable = plan.cells.iter().find(|cell| cell.tier == "high").unwrap();
    let unavailable_path = export.join("receipts").join(format!("{}.json", unavailable.id));
    let unavailable_receipt: Value = load(&unavailable_path).unwrap();
    assert_eq!(unavailable_receipt["model"]["native_effort"], "high");
    assert_eq!(unavailable_receipt["execution"]["state"], "unavailable");
    assert_eq!(unavailable_receipt["execution"]["root_sessions"], Value::Null);
    assert_eq!(unavailable_receipt["grading"]["status"], "unavailable");
    assert!(Command::new("/usr/bin/jsonschema").args(["-V", "Draft202012Validator", "-i"]).arg(&unavailable_path)
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("schemas/solo-receipt-v1.schema.json")).status().unwrap().success());
    let receipt_path = export.join("receipts").join(format!("{}.json", cell.id));
    let receipt: Value = load(&receipt_path).unwrap();
    assert_eq!(receipt["grading"]["status"], "unavailable");
    assert_eq!(receipt["accounting"]["status"], "unknown");
    assert_eq!(receipt["verdict"]["protocol_status"], "unverified");
    assert!(receipt["execution"]["checkpoint_at"].is_string());
    assert!(Command::new("/usr/bin/jsonschema").args(["-V", "Draft202012Validator", "-i"]).arg(&receipt_path)
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("schemas/solo-receipt-v1.schema.json")).status().unwrap().success());
    let attempt_hash = receipt["evidence"].as_array().unwrap().iter().find(|e| e["kind"] == "attempt").unwrap()["sha256"].as_str().unwrap();
    assert_eq!(receipt_verify::provenance(&receipt, &export, &plan, attempt_hash, &mut 0).unwrap()["protocol_status"], "unverified");
    let mut changed_start = receipt.clone();
    changed_start["execution"]["started_at"] = json!("2000-01-01T00:00:00Z");
    assert!(receipt_verify::provenance(&changed_start, &export, &plan, attempt_hash, &mut 0).is_err());
    let settings = receipt_verify::settings(&receipt, &export, &plan, attempt_hash, &mut 0).unwrap();
    assert_eq!(settings["session_metadata"], "retained_consistent");
    assert_eq!(settings["cli_usage_crosscheck"], "matched");
    assert_eq!(settings["recorded_provider_configuration"], "openai");
    assert_eq!(settings["recorded_policy"], "matched");
    assert_eq!(settings["provider_identity"], "unverified");
    let receipts = export.join("receipts");
    let mut checked = receipt_verify::chain_report(&receipts, &export, &anchor).unwrap();
    assert_eq!(checked["plan_coverage"]["unavailable"], 2);
    assert_eq!(checked["plan_coverage"]["unavailable_with_receipt"], 1);
    assert_eq!(checked["plan_coverage"]["unavailable_without_native_effort"], 1);
    assert_eq!(checked["publication_eligible"], false);
    let report_path = t.0.join("report.json");
    save(&report_path, &checked).unwrap();
    assert!(receipt_verify::verify_report(&receipts, &export, &anchor, &report_path).unwrap_err().to_string().contains("report data matches"));
    let mut wrong_table = checked.clone();
    wrong_table["recomputed_accounting"][0]["claimed_cycles"] = json!(123);
    save(&report_path, &wrong_table).unwrap();
    assert!(receipt_verify::verify_report(&receipts, &export, &anchor, &report_path).unwrap_err().to_string().contains("differs"));
    checked["chart"] = json!([{"fabricated":true}]);
    save(&report_path, &checked).unwrap();
    assert!(receipt_verify::verify_report(&receipts, &export, &anchor, &report_path).unwrap_err().to_string().contains("differs"));
    let session_path = receipt["evidence"].as_array().unwrap().iter().find(|e| e["kind"] == "native_session").unwrap()["locator"].as_str().unwrap();
    fs::write(export.join(session_path), b"modified session").unwrap();
    assert!(receipt_verify::settings(&receipt, &export, &plan, attempt_hash, &mut 0).is_err());
}

#[test]
#[ignore = "requires tmpfs capacity, real Bubblewrap, rustc and a delegated systemd user scope"]
fn host_campaign_regrades_valid_baseline_but_keeps_it_ineligible() {
    let t = Temp::new();
    let binary = t.0.join("fake-codex");
    let fixture_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake_codex.rs");
    assert!(Command::new("rustc").args(["--edition", "2021", "--cfg", "vliw_valid"]).arg(fixture_path).arg("-o").arg(&binary).status().unwrap().success());
    let home = t.0.join("codex-home"); fs::create_dir(&home).unwrap();
    let shm = PathBuf::from(format!("/dev/shm/vliw-host-valid-test-{}-{}", std::process::id(), epoch_ns()));
    fs::create_dir(&shm).unwrap();
    let _cleanup = Temp(shm.clone());
    let (mut config, _) = fixture();
    config.checkpoint_mode = Some("host_v1".into()); config.tiers = vec!["light".into()]; config.repeats = 1;
    config.models[0].adapter = "codex_exec".into(); config.models[0].program = binary.display().to_string();
    config.models[0].args.clear(); config.models[0].max_workers = 0;
    config.models[0].expected_version = Some("codex-cli 0.164.0".into());
    config.models[0].codex_home = Some(home.display().to_string());
    let challenge: Challenge = serde_json::from_str(include_str!("../challenges/vliw.json")).unwrap();
    let root = shm.join("campaign");
    prepare(config, challenge, "solo", &root).unwrap();
    run(&root).unwrap();
    let plan: Plan = load(&root.join("plan.json")).unwrap();
    let result: Value = load(&root.join(format!("{}.json", plan.cells[0].id))).unwrap();
    assert_eq!(result["receipt"]["sequence"], 1);
    assert_eq!(result["grading"]["correct"], true);
    assert_eq!(result["grading"]["score"], 147734);
    assert_eq!(result["valid"], false);
    assert_eq!(report_value(&root).unwrap()["groups"][0]["valid"], 0);
    let anchor = hash(&fs::read(root.join("plan.json")).unwrap());
    let export = t.0.join("export");
    receipt_export::export(&root, &anchor, &export).unwrap();
    let receipt_path = export.join("receipts").join(format!("{}.json", plan.cells[0].id));
    let receipt: Value = load(&receipt_path).unwrap();
    assert_eq!(receipt["grading"]["status"], "verified");
    assert_eq!(receipt["grading"]["worst_cycles"], 147734);
    assert!(Command::new("/usr/bin/jsonschema").args(["-V", "Draft202012Validator", "-i"]).arg(&receipt_path)
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("schemas/solo-receipt-v1.schema.json")).status().unwrap().success());
    let verification = t.0.join("verification");
    assert!(receipt_verify::verify_score(&receipt_path, &export, &anchor, &verification, None).is_err());
    let result: Value = load(&verification.join("score-verification.json")).unwrap();
    assert_eq!(result["public_artifact_grade"], "verified");
    assert_eq!(result["protocol_status"], "unverified");
    let receipts = export.join("receipts");
    let report_dir = t.0.join("descriptive-report");
    receipt_verify::regrade_report(&receipts, &export, &anchor, &report_dir, None).unwrap();
    let report_path = report_dir.join("report.json");
    let mut report: Value = load(&report_path).unwrap();
    assert_eq!(report["chart"][0]["median_artifact_cycles"], "147734");
    assert_eq!(report["chart"][0]["cost_evidence"], "unverified_recorded_usage");
    assert_eq!(report["publication_eligible"], false);
    report["chart"][0]["median_artifact_cycles"] = json!("1");
    let altered = t.0.join("altered-report.json");
    save(&altered, &report).unwrap();
    assert!(receipt_verify::regrade_report(&receipts, &export, &anchor, &t.0.join("tampered-report-check"), Some(&altered))
        .unwrap_err().to_string().contains("report or chart differs"));
}
#[test]
fn liquid_plan_is_offline_and_reports_keep_actual_spend_separate() {
    let t=Temp::new();let (mut c,ch)=fixture();
    let supplied:Config=load(Path::new(concat!(env!("CARGO_MANIFEST_DIR"),"/liquid-solo.json"))).unwrap();
    let m=supplied.models[0].clone();
    c.models=vec![m];c.tiers=vec!["high".into()];
    let root=t.0.join("campaign");prepare(c,ch,"solo",&root).unwrap();
    let plan:Plan=load(&root.join("plan.json")).unwrap();assert_eq!(plan.cells.len(),3);
    for (i,cell) in plan.cells.iter().enumerate() {
        save(&root.join(format!("{}.json",cell.id)),&json!({"cell":cell,"valid":true,"grading":{"score":100+i},"accounting":{"settings_valid":true,"usage_complete":i==0,"liquid":{
            "token_usage":[{"provenance":(["provider_reported","estimated","unknown"][i])}],
            "settings_valid":true,"known_charge_usd":(["0.01","0.02","0.03"][i]),"complete":i!=1,"actual_charge_usd":if i==1 {None}else{Some(["0.01","0.02","0.03"][i])}}}})).unwrap();
    }
    let report=report_value(&root).unwrap();assert_eq!(report["liquid_known_charge_usd"],"0.06");assert_eq!(report["liquid_charge_complete"],false);
    assert_eq!(report["cells_with_cost"],0);assert_eq!(report["groups"][0]["actual_frontier_eligible"],false);
    assert_eq!(report["groups"][0]["exact_usage_cells"],1);
    assert_eq!(report["groups"][0]["estimated_usage_requests"],1);
    assert_eq!(report["groups"][0]["unknown_usage_requests"],1);
    let cell=&plan.cells[1];let path=root.join(format!("{}.json",cell.id));let mut row:Value=load(&path).unwrap();
    row["accounting"]["liquid"]["complete"]=json!(true);row["accounting"]["liquid"]["actual_charge_usd"]=json!("0.02");save(&path,&row).unwrap();
    let report=report_value(&root).unwrap();assert_eq!(report["liquid_charge_complete"],true);assert_eq!(report["groups"][0]["median_actual_charge_usd"],"0.02");
    assert_eq!(report["groups"][0]["actual_observed_frontier"],true);assert_eq!(report["groups"][0]["observed_frontier"],false);
}
#[test]
fn invalid_contracts_and_changed_seals_fail_before_execution() {
    let t = Temp::new();
    let (c, mut ch) = fixture();
    ch.public_files[0].text = "bad".into();
    assert!(validate(&c, &ch, "solo").is_err());
    ch.public_files[0] = file("../escape", "7");
    assert!(validate(&c, &ch, "solo").is_err());
    let (c, ch) = fixture();
    let root = t.0.join("campaign");
    prepare(c, ch, "solo", &root).unwrap();
    let (plan, _) = frozen_plan(&root).unwrap();
    assert_eq!(plan.runner_sha256, hash_file(Path::new("/proc/self/exe")).unwrap());
    fs::write(root.join("plan.sha256"), "wrong").unwrap();
    assert!(frozen_plan(&root).is_err());
}
#[test]
fn repeated_solo_campaign_and_second_challenge_use_same_runner() {
    let t = Temp::new();
    let (c, ch) = fixture();
    let root = t.0.join("campaign");
    prepare(c, ch, "solo", &root).unwrap();
    run(&root).unwrap();
    let plan: Plan = load(&root.join("plan.json")).unwrap();
    assert_eq!(plan.cells.len(), 6);
    for cell in &plan.cells {
        let r: Value = load(&root.join(format!("{}.json", cell.id))).unwrap();
        assert_eq!(r["valid"], true, "{r}");
        assert_eq!(r["grading"]["score"], 7.0);
        assert!(r["accounting"]["cost_equivalent"].as_f64().unwrap() > 0.0);
    }
    let report = report_value(&root).unwrap();
    let attempt = &report["groups"][0]["attempt_results"][0];
    assert_eq!(attempt["input_tokens"], 100);
    assert_eq!(attempt["cached_input_tokens"], 50);
    assert_eq!(attempt["output_tokens"], 10);
    assert_eq!(attempt["base_api_equivalent"]["lower_usd"], "0.000205");
    assert_eq!(attempt["base_api_equivalent"]["status"], "partial_recorded_usage");
    assert!(run(&root).is_err());
    let (_, mut ch) = fixture();
    ch.id = "other-problem".into();
    ch.direction = "max".into();
    let stage = t.0.join("second-stage");
    let judge = t.0.join("second-judge");
    materialize(&judge, &ch.judge_files).unwrap();
    assert_eq!(grade(&ch, &judge, &stage, b"7\n").unwrap()["score"], 7.0);
}

#[test]
fn missing_token_records_stay_unknown() {
    assert_eq!(recorded_tokens(&json!({}), "input_tokens"), None);
    assert_eq!(recorded_tokens(&json!({"contexts":[]}), "input_tokens"), None);
    assert_eq!(recorded_tokens(&json!({"contexts":[{"usage":{"input_tokens":2}},{"usage":{}}]}), "input_tokens"), None);
}
#[test]
fn deadline_and_normal_exit_kill_late_writers() {
    let t = Temp::new();
    fs::write(t.0.join("selected"), "early").unwrap();
    for (n, script) in ["(sleep 0.2; printf late > selected) & sleep 5", "(sleep 0.2; printf late > selected) &"].iter().enumerate() {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", script]).current_dir(&t.0);
        let r = adapters::bounded(
            c,
            Duration::from_millis(60),
            &t.0,
            &format!("child{n}"),
            Some((&t.0.join("selected"), &t.0.join("snapshot"), &t.0.join("receipt"))),
        )
        .unwrap();
        assert_eq!(r["stop"], if n == 0 { "deadline" } else { "completed" });
        thread::sleep(Duration::from_millis(250));
        assert_eq!(fs::read(t.0.join("selected")).unwrap(), b"early");
        assert_eq!(fs::read(t.0.join("snapshot")).unwrap(), b"early");
    }
}
#[test]
fn missing_artifact_still_retains_model_cost() {
    let t = Temp::new();
    let (mut c, ch) = fixture();
    c.models[0].args[1].push_str("; rm selected.txt");
    c.tiers = vec!["light".into()];
    let root = t.0.join("campaign");
    prepare(c, ch, "solo", &root).unwrap();
    run(&root).unwrap();
    let p: Plan = load(&root.join("plan.json")).unwrap();
    let r: Value = load(&root.join(format!("{}.json", p.cells[0].id))).unwrap();
    assert_eq!(r["valid"], false);
    assert!(r["accounting"]["cost_equivalent"].as_f64().unwrap() > 0.0);
    assert_eq!(report_value(&root).unwrap()["groups"][0]["unfinished"], 2);
}
#[test]
fn incomplete_duplicate_and_wrong_settings_never_get_a_price() {
    let t = Temp::new();
    let (c, _) = fixture();
    let cell = cells(&c, "solo").remove(0);
    let model = &c.models[0];
    let mut event = json!({"type":"benchmark.context","id":"root","parent":null,"model":model.id,"effort":cell.effort,"complete":true,"usage":{"input_tokens":100,"cached_input_tokens":50,"output_tokens":10}});
    let write =
        |events: &[Value]| fs::write(t.0.join("adapter.jsonl"), events.iter().map(|e| format!("{e}\n")).collect::<String>()).unwrap();
    write(&[event.clone()]);
    assert!(adapters::account(model, &cell, &t.0)["cost_equivalent"].as_f64().is_some());
    event["complete"] = json!(false);
    write(&[event.clone()]);
    assert!(adapters::account(model, &cell, &t.0)["cost_equivalent"].is_null());
    event["complete"] = json!(true);
    event["effort"] = json!("wrong");
    write(&[event.clone()]);
    assert_eq!(adapters::account(model, &cell, &t.0)["settings_valid"], false);
    event["effort"] = json!(cell.effort);
    write(&[event.clone(), event]);
    assert_eq!(adapters::account(model, &cell, &t.0)["settings_valid"], false);
}
#[test]
fn protected_edits_wrong_results_and_symlinks_are_rejected() {
    let t = Temp::new();
    let (_, ch) = fixture();
    let judge = t.0.join("judge");
    materialize(&judge, &ch.judge_files).unwrap();
    assert_eq!(grade(&ch, &judge, &t.0.join("bad-stage"), b"8").unwrap()["correct"], false);
    fs::write(judge.join("judge.sh"), "exit 0").unwrap();
    assert!(grade(&ch, &judge, &t.0.join("changed-stage"), b"7").is_err());
    std::os::unix::fs::symlink("/etc/passwd", t.0.join("link")).unwrap();
    assert!(plain_bytes(&t.0.join("link")).is_err());
    let (c, mut ch) = fixture();
    ch.public_files.push(file("selected.txt", "x"));
    ch.protected.push("selected.txt".into());
    assert!(validate(&c, &ch, "solo").is_err());
}
#[test]
fn frozen_vliw_manifest_and_judge_preserve_legacy_rules() {
    let ch: Challenge = serde_json::from_str(include_str!("../challenges/vliw.json")).unwrap();
    let (c, _) = fixture();
    validate(&c, &ch, "solo").unwrap();
    let liquid: Config = serde_json::from_str(include_str!("../liquid-solo.json")).unwrap();
    validate(&liquid, &ch, "solo").unwrap();
    assert_eq!((liquid.seconds, liquid.repeats), (600, 1));
    assert_eq!(liquid.tiers, ["high"]);
    assert_eq!(liquid.presets["solo"], [0]);
    assert_eq!(liquid.models.len(), 1);
    let settings = liquid.models[0].liquid.as_ref().unwrap();
    assert_eq!(liquid.models[0].id, "deepseek-v4.1-flash");
    assert_eq!(settings.provider, "boundless");
    assert_eq!(settings.deployment, "boundless/deepseek-v4.1-flash");
    assert_eq!(settings.precision, "fp8");
    assert_eq!(settings.attempt_cap_usd, "10.00");
    assert_eq!(ch.added_lines_per_candidate, Some(500));
    assert!(within_allowance("base\n", &format!("base\n{}", "new\n".repeat(500)), 500));
    assert!(!within_allowance("base\n", &format!("base\n{}", "new\n".repeat(501)), 500));
    let seeds = &ch.judge_files.iter().find(|f| f.path == "host/heldout-seeds.json").unwrap().text;
    assert_eq!(serde_json::from_str::<Vec<u64>>(seeds).unwrap().len(), 9);
    let old = ch.judge_files[0]
        .text
        .replace("BASE = pathlib.Path(__file__).resolve().parent", "BASE = pathlib.Path('/tmp/harness-vliw-factorial-_qsidhtf')");
    assert_eq!(hash(old.as_bytes()), ch.provenance["original_judge_sha256"]);
}
#[test]
fn uncapped_vliw_preserves_the_judge_and_accepts_large_source() {
    let mut ch: Challenge = serde_json::from_str(include_str!("../challenges/vliw.json")).unwrap();
    let t = Temp::new();
    materialize(&t.0, &ch.public_files).unwrap();
    let starter = fs::read_to_string(t.0.join(&ch.candidate)).unwrap();
    let expanded = format!("{starter}\n{}", "# extra line\n".repeat(501));
    fs::write(t.0.join(&ch.candidate), &expanded).unwrap();
    assert!(source_limits(&t.0, &ch, 0).is_err());
    ch.added_lines_per_candidate = None;
    assert!(lab::supports(&ch));
    source_limits(&t.0, &ch, 0).unwrap();
    let judge = t.0.join("judge");
    materialize(&judge, &ch.judge_files).unwrap();
    let result = grade(&ch, &judge, &t.0.join("stage"), expanded.as_bytes()).unwrap();
    assert_eq!(result["correct"], true);
    assert_eq!(result["score"], 147_734.0);
    ch.judge_seconds -= 1;
    assert!(!lab::supports(&ch));
}
#[test]
fn repeated_lines_count_as_additions_and_reports_preserve_failures() {
    assert!(!within_allowance("a\nb\n", "a\na\na\nb\n", 1));
    let t = Temp::new();
    let (c, ch) = fixture();
    let root = t.0.join("report");
    prepare(c, ch, "solo", &root).unwrap();
    let plan: Plan = load(&root.join("plan.json")).unwrap();
    for cell in &plan.cells {
        let low = cell.tier == "light";
        let score = if low { 8 + cell.repeat * 2 } else { 9 };
        save(
            &root.join(format!("{}.json", cell.id)),
            &json!({"cell":cell,"valid":true,"grading":{"score":score},"accounting":{"cost_equivalent":if low {0.5} else {1.0}}}),
        )
        .unwrap();
    }
    let r = report_value(&root).unwrap();
    let gs = r["groups"].as_array().unwrap();
    assert!(gs.iter().all(|g| g["observed_frontier"] == true));
    assert_eq!(gs.iter().find(|g| g["tier"] == "light").unwrap()["median_score"], 12.0);
    let cell = &plan.cells[0];
    let p = root.join(format!("{}.json", cell.id));
    let mut row: Value = load(&p).unwrap();
    row["valid"] = json!(false);
    save(&p, &row).unwrap();
    let r = report_value(&root).unwrap();
    assert_eq!(r["solver_cost_equivalent_known_sum"], 4.5);
    assert!(r["groups"].as_array().unwrap().iter().any(|g| g["frontier_eligible"] == false));
    fs::write(p, "corrupt").unwrap();
    assert!(report_value(&root).is_err());
}
#[test]
fn native_adapter_audits_worker_identity_and_rejects_compaction_cost() {
    let t = Temp::new();
    let logs = t.0.join("home/sessions/day");
    fs::create_dir_all(&logs).unwrap();
    let (mut c, _) = fixture();
    let m = &mut c.models[0];
    m.adapter = "codex_exec".into();
    m.codex_home = Some(t.0.join("home").display().to_string());
    m.expected_version = Some("codex-cli 0.163.0".into());
    let cell = Cell {
        id: "native".into(),
        model_index: 0,
        tier: "light".into(),
        effort: Some("low".into()),
        workers: 1,
        repeat: 1,
        unavailable: None,
    };
    fs::write(t.0.join("adapter.jsonl"), "{\"type\":\"thread.started\",\"thread_id\":\"root\"}\n").unwrap();
    for (id, parent, spawn) in [("root", Value::Null, 1), ("worker", json!("root"), 0)] {
        let mut events = vec![
            json!({"type":"session_meta","payload":{"id":id,"parent_thread_id":parent,"cli_version":"0.163.0"}}),
            json!({"type":"turn_context","payload":{"model":"fixture-model","effort":"low"}}),
            json!({"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"cached_input_tokens":50,"output_tokens":10,"total_tokens":110}}}}),
            json!({"type":"event_msg","payload":{"type":"task_complete"}}),
        ];
        for _ in 0..spawn {
            events.push(json!({"type":"response_item","payload":{"type":"function_call","name":"spawn_agent"}}));
        }
        fs::write(logs.join(format!("{id}.jsonl")), events.iter().map(|e| format!("{e}\n")).collect::<String>()).unwrap();
    }
    let r = adapters::account(m, &cell, &t.0);
    assert_eq!(r["settings_valid"], true);
    assert_eq!(r["recorded_input"], 200);
    assert!(r["cost_equivalent"].as_f64().is_some());
    use std::io::Write;
    let root_path = logs.join("root.jsonl");
    let original = fs::read(&root_path).unwrap();
    for failure in [json!({"message":"upstream_failed"}), Value::Null] {
        fs::OpenOptions::new().append(true).open(&root_path).unwrap().write_all(format!("{}\n", json!({"type":"event_msg","payload":{"type":"task_complete","error":failure}})).as_bytes()).unwrap();
        let r = adapters::account(m, &cell, &t.0);
        assert_eq!(r["usage_complete"], false);
        assert!(r["cost_equivalent"].is_null());
    }
    fs::write(&root_path, original).unwrap();
    fs::OpenOptions::new().append(true).open(t.0.join("adapter.jsonl")).unwrap().write_all(b"{\"type\":\"turn.failed\",\"error\":{\"message\":\"upstream_failed\"}}\n").unwrap();
    assert_eq!(adapters::account(m, &cell, &t.0)["usage_complete"], false);
    fs::write(t.0.join("adapter.jsonl"), "{\"type\":\"thread.started\",\"thread_id\":\"root\"}\n").unwrap();
    fs::OpenOptions::new().append(true).open(logs.join("worker.jsonl")).unwrap().write_all(b"{\"type\":\"compacted\"}\n").unwrap();
    assert!(adapters::account(m, &cell, &t.0)["cost_equivalent"].is_null());
    fs::OpenOptions::new().append(true).open(logs.join("root.jsonl")).unwrap().write_all(b"{invalid json}\n").unwrap();
    assert_eq!(adapters::account(m, &cell, &t.0)["settings_valid"], false);
}

#[test]
fn team_agent_names_match_count_and_tool_grammar() {
    let (config, challenge) = fixture();
    let mut cell = cells(&config, "solo").remove(0);
    for workers in 1..=5 {
        cell.workers = workers;
        let text = prompt(&challenge, &cell, 600);
        let names = text.split("Agent task_name values: ").nth(1).unwrap().split('.').next().unwrap();
        let names: Vec<_> = names.split(", ").collect();
        assert_eq!(names.len(), workers);
        for name in names {
            assert!(!name.is_empty());
            assert!(name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'));
        }
    }
}

#[test]
fn swarm_runs_through_both_milestones_and_keeps_the_best_verified_archive() {
    let tmp = Temp::new();
    let (mut config, mut challenge) = fixture();
    config.seconds = 6;
    config.parallelism = 3;
    config.vliw_swarm = true;
    config.tiers = vec!["light".into()];
    challenge.added_lines_per_candidate = None;
    challenge.public_files[0] = file("candidate.txt", "100\n");
    challenge.judge_files = vec![file(
        "judge.sh",
        "n=$(cat candidate.txt); case \"$n\" in 7|8) printf '{\"correct\":true,\"value\":%s}' \"$n\" > score.json;; *) exit 1;; esac\n",
    )];
    config.models[0].args = vec!["-eu".into(), "-c".into(), r#"
        sleep 0.2
        id=$(basename "$(dirname "$PWD")")
        board=$(realpath ../../board)
        publish() {
            printf '%s\n' "$1" > .swarm/temp
            digest=$(sha256sum .swarm/temp | cut -d ' ' -f1)
            mv .swarm/temp ".swarm/candidate-$digest.py"
        }
        publish 8
        if [ "${id##*-}" = r1 ]; then
            publish 7
            printf '{"parents":[],"used_peer_findings":[],"change":"kept original improvement"}' > ".swarm/lineage-$digest.json"
        fi
        printf '{"tried":"schedule","result":"locally valid","reproduce":"inspect source","candidate_sha256":"%s"}' "$digest" > .swarm/finding-1.json
        while [ ! -f "$board/minute-1.json" ]; do sleep 0.05; done
        if [ "${id##*-}" = r1 ]; then
            publish 1
        fi
        if [ "${id##*-}" = r3 ]; then
            while [ ! -f "$board/minute-2.json" ]; do sleep 0.05; done
            sleep 0.1
        fi
        printf '{"tried":"combine","result":"compared","reproduce":"reuse schedule"}' > .swarm/finding-2.json
        while [ ! -f "$board/minute-2.json" ]; do sleep 0.05; done
        printf '%s\n' '{"type":"benchmark.context","id":"root","parent":null,"model":"fixture-model","effort":"low","complete":false,"usage":{"input_tokens":100,"cached_input_tokens":20,"output_tokens":10}}'
        sleep 60
    "#.into()];
    let plan = Plan {
        schema_version: 1, preset: "solo".into(), cells: cells(&config, "solo"),
        config, challenge, runner_sha256: String::new(), programs: BTreeMap::new(),
    };
    let spend_stop = std::env::var_os("VLIW_SWARM_SPEND_STOP_FIXTURE").is_some();
    let stopper = spend_stop.then(|| {
        adapters::install_signals();
        let snapshot = tmp.0.join("board/minute-2.json");
        thread::spawn(move || {
            let limit = Instant::now() + Duration::from_secs(5);
            while !snapshot.is_file() && Instant::now() < limit {
                thread::sleep(Duration::from_millis(20));
            }
            thread::sleep(Duration::from_millis(450));
            unsafe { libc::kill(libc::getpid(), libc::SIGUSR1) };
        })
    });
    swarm::run(&tmp.0, &plan, None).unwrap();
    if let Some(stopper) = stopper {
        stopper.join().unwrap();
    }
    let report = swarm::report(&tmp.0, &plan).unwrap();
    assert_eq!(report["all_solvers_reached_cutoff"], !spend_stop);
    assert_eq!(report["stopped_for_spend"], spend_stop);
    assert_eq!(report["all_solvers_valid"], true);
    assert_eq!(report["board"]["on_time"], 5, "{report}");
    assert_eq!(report["board"]["snapshots"][0]["posts"].as_array().unwrap().len(), 3);
    let deadline_1: Value = load(&tmp.0.join("board/minute-1.json")).unwrap();
    assert_eq!(deadline_1["posts"], report["board"]["snapshots"][0]["posts"]);
    assert_eq!(report["best_verified"]["score"].as_f64(), Some(7.0));
    assert_eq!(report["best_verified"]["lineage"]["change"], "kept original improvement");
    assert_eq!(fs::read(tmp.0.join("board").join(format!("candidate-{}.py", hash(b"7\n")))).unwrap(), b"7\n");
    let lanes = report["solvers"].as_array().unwrap();
    let early = lanes.iter().find(|r| r["cell"]["repeat"] == 1).unwrap();
    assert!(early["submissions"].as_array().unwrap().iter().any(|c| c["sha256"] == hash(b"1\n") && c["grading"]["correct"] == false));
    let late = lanes.iter().find(|r| r["cell"]["repeat"] == 3).unwrap();
    assert_eq!(late["late_findings"][0]["minute"], 2);
    let known_windows: BTreeSet<_> = plan.cells.iter().map(|cell| fs::read(tmp.0.join(&cell.id).join("work/window.json")).unwrap()).collect();
    assert_eq!(known_windows.len(), 1);
    assert_eq!(report["usage"]["recorded"]["input_tokens"], 300);
    assert_eq!(report["usage"]["usage_complete"], false);
}

#[test]
fn swarm_spend_stop_still_grades_archived_candidates() {
    // Keep the runner-wide signal flag within a dedicated test process.
    let status = Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("tests::swarm_runs_through_both_milestones_and_keeps_the_best_verified_archive")
        .env("VLIW_SWARM_SPEND_STOP_FIXTURE", "1")
        .status()
        .unwrap();
    assert!(status.success());
}
