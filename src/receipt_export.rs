//! Export provisional v1 receipts without changing or certifying the campaign.
use super::*;
use std::os::unix::fs::PermissionsExt;

const LIMIT: u64 = 256 * 1024 * 1024;

fn read(root: &Path, path: &str, used: &mut u64) -> Result<Vec<u8>> {
    let bytes = receipt_verify::read_evidence(root, path, LIMIT.saturating_sub(*used))?;
    *used = used
        .checked_add(bytes.len() as u64)
        .ok_or("evidence size overflow")?;
    Ok(bytes)
}
fn put(root: &Path, path: &str, kind: &str, bytes: &[u8]) -> Result<Value> {
    require(safe(path), "unsafe exported evidence path")?;
    let target = root.join(path);
    fs::create_dir_all(target.parent().ok_or("invalid evidence parent")?)?;
    use std::io::Write;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)?
        .write_all(bytes)?;
    Ok(json!({"kind":kind,"sha256":hash(bytes),"locator":path,"access":"restricted"}))
}
fn nanos(value: &Value) -> Option<u128> {
    value
        .as_u64()
        .map(u128::from)
        .or_else(|| value.as_str().and_then(|s| s.parse().ok()))
}
pub(super) fn utc(ns: u128) -> Option<String> {
    let seconds = libc::time_t::try_from(ns / 1_000_000_000).ok()?;
    let mut result: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::gmtime_r(&seconds, &mut result) }.is_null() {
        return None;
    }
    let year = result.tm_year + 1900;
    if !(1..=9999).contains(&year) {
        return None;
    }
    Some(format!(
        "{year:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:09}Z",
        result.tm_mon + 1,
        result.tm_mday,
        result.tm_hour,
        result.tm_min,
        result.tm_sec,
        ns % 1_000_000_000
    ))
}
fn ceil_ms(ns: u128) -> Option<u64> {
    u64::try_from(ns.checked_add(999_999)? / 1_000_000).ok()
}
pub(super) fn execution_state(unavailable: bool, has_row: bool, execution: &Value) -> &'static str {
    if unavailable {
        "unavailable"
    } else if !has_row {
        "unfinished"
    } else {
        match execution["stop"].as_str() {
            Some("completed") if execution["exit_code"] == 0 => "completed",
            Some("completed") => "infrastructure_error",
            Some("deadline") => "deadline",
            Some("cancelled") => "cancelled",
            _ => "infrastructure_error",
        }
    }
}
fn optional_json(root: &Path, path: &str, used: &mut u64) -> Result<Option<(Value, Vec<u8>)>> {
    let target = root.join(path);
    match fs::symlink_metadata(target) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
        Ok(_) => {
            let bytes = read(root, path, used)?;
            let value = receipt_verify::strict_json(&bytes)?;
            Ok(Some((value, bytes)))
        }
    }
}

pub fn export(root: &Path, anchor: &str, output: &Path) -> Result<()> {
    let (plan, mut used) = receipt_verify::anchored_plan(root, anchor)?;
    require(
        plan.config.checkpoint_mode.as_deref() == Some("host_v1"),
        "receipt export requires host checkpoint mode",
    )?;
    require(
        serde_json::to_value(&plan.cells)?
            == serde_json::to_value(cells(&plan.config, &plan.preset))?,
        "plan cells do not match frozen configuration",
    )?;
    let source_root = fs::canonicalize(root)?;
    let parent = fs::canonicalize(output.parent().unwrap_or(Path::new(".")))?;
    let intended = parent.join(output.file_name().ok_or("invalid output directory")?);
    require(
        !intended.starts_with(&source_root) && !source_root.starts_with(&intended),
        "export must be outside the campaign directory",
    )?;
    fs::create_dir(output)?;
    fs::set_permissions(output, fs::Permissions::from_mode(0o700))?;
    let output = fs::canonicalize(output)?;
    fs::create_dir(output.join("receipts"))?;
    let plan_bytes = read(&source_root, "plan.json", &mut used)?;
    require(
        hash(&plan_bytes) == anchor,
        "campaign plan changed during export",
    )?;
    fs::write(output.join("plan.json"), &plan_bytes)?;
    let manifest = include_bytes!("../challenges/vliw.json");
    let frozen: Challenge = serde_json::from_slice(manifest)?;
    require(
        serde_json::to_value(&frozen)? == serde_json::to_value(&plan.challenge)?,
        "frozen challenge differs from plan",
    )?;
    let challenge_ev = put(&output, "evidence/challenge.json", "challenge", manifest)?;
    let judge = plan
        .challenge
        .judge_files
        .iter()
        .find(|f| f.path == "judge.py")
        .ok_or("missing judge")?;
    let judge_ev = put(&output, "evidence/judge.py", "judge", judge.text.as_bytes())?;
    let mut ledger = Vec::new();
    let mut receipt_count = 0usize;
    for cell in &plan.cells {
        let model = &plan.config.models[cell.model_index];
        let effort = match &cell.effort {
            Some(value) => value,
            None => {
                ledger.push(json!({"attempt_id":cell.id,"state":"unavailable_no_v1_receipt","reason":cell.unavailable}));
                continue;
            }
        };
        let adapter_hash = plan
            .programs
            .get(&model.program)
            .ok_or("canonical adapter hash absent from plan")?;
        let mut evidence = vec![
            json!({"kind":"plan","sha256":anchor,"locator":"plan.json","access":"restricted"}),
            challenge_ev.clone(),
            judge_ev.clone(),
            json!({"kind":"adapter","sha256":adapter_hash,"locator":null,"access":"unavailable"}),
            json!({"kind":"harness","sha256":plan.runner_sha256,"locator":null,"access":"unavailable"}),
        ];
        let prompt = effective_prompt(&plan.challenge, cell, plan.config.seconds, true);
        let prompt_ev = put(
            &output,
            &format!("evidence/{}-prompt.txt", cell.id),
            "prompt",
            prompt.as_bytes(),
        )?;
        let policy_bytes =
            serde_json::to_vec(&codex_boundary::options(Path::new(&model.program))?)?;
        let policy_ev = put(
            &output,
            &format!("evidence/{}-tool-policy.json", cell.id),
            "tool_policy",
            &policy_bytes,
        )?;
        evidence.extend([prompt_ev.clone(), policy_ev.clone()]);
        let prefix = &cell.id;
        let row_path = format!("{prefix}.json");
        let row_data = optional_json(&source_root, &row_path, &mut used)?;
        let row = row_data.as_ref().map(|(value, _)| value);
        if let Some(r) = &row {
            require(
                r["cell"] == serde_json::to_value(cell)?,
                "attempt row does not match plan",
            )?;
            evidence.push(put(
                &output,
                &format!("evidence/{prefix}-attempt.json"),
                "attempt",
                &row_data.as_ref().unwrap().1,
            )?);
        }
        let stdin_path = format!("{prefix}/stdin");
        if source_root.join(&stdin_path).exists() {
            require(
                read(&source_root, &stdin_path, &mut used)? == prompt.as_bytes(),
                "actual prompt differs from frozen plan",
            )?;
        }
        let execution_path = format!("{prefix}/execution.json");
        let execution = optional_json(&source_root, &execution_path, &mut used)?;
        if let Some((_, bytes)) = &execution {
            evidence.push(put(
                &output,
                &format!("evidence/{prefix}-execution.json"),
                "execution",
                bytes,
            )?);
        }
        let execution = execution.as_ref().map(|(v, _)| v).unwrap_or(&Value::Null);
        let window_path = format!("{prefix}/host-window.json");
        let window = optional_json(&source_root, &window_path, &mut used)?;
        if let (Some((value, _)), Some(attempt)) = (&window, row) {
            require(
                attempt["host_window"] == *value,
                "host window differs from retained attempt",
            )?;
        }
        if let Some((_, bytes)) = &window {
            evidence.push(put(
                &output,
                &format!("evidence/{prefix}-window.json"),
                "window",
                bytes,
            )?);
        }
        let start = window
            .as_ref()
            .and_then(|(v, _)| nanos(&v["started_unix_ns"]));
        let cutoff = nanos(&execution["cutoff_epoch_ns"]);
        let started_at = start.and_then(utc);
        // UTC comes only from the separately sampled host wall clock, never by
        // adding monotonic elapsed time to a wall-clock timestamp.
        let observed_wall = row.and_then(|r| nanos(&r["receipt"]["observed_unix_ns"]));
        let checkpoint_at = if start
            .zip(observed_wall)
            .zip(cutoff)
            .is_some_and(|((s, c), e)| s <= c && c <= e)
        {
            observed_wall.and_then(utc)
        } else {
            None
        };
        let cutoff_at = cutoff.and_then(utc);
        let elapsed = nanos(&execution["host_cutoff_elapsed_ns"]);
        let budget_ns = plan.config.seconds as u128 * 1_000_000_000;
        let elapsed_ms = elapsed.and_then(ceil_ms);
        let overshoot_ms = elapsed.and_then(|n| ceil_ms(n.saturating_sub(budget_ns)));
        let state = execution_state(cell.unavailable.is_some(), row.is_some(), execution);
        let selection_path = format!("{prefix}/host-checkpoints.json");
        if let Some((_, bytes)) = optional_json(&source_root, &selection_path, &mut used)? {
            evidence.push(put(
                &output,
                &format!("evidence/{prefix}-host-checkpoints.json"),
                "host_checkpoints",
                &bytes,
            )?);
        }
        let source_path = format!("{prefix}/host-selected");
        let source_hash = if let Some(expected) =
            row.as_ref().and_then(|r| r["artifact_sha256"].as_str())
        {
            let source = read(&source_root, &source_path, &mut used)?;
            require(
                hash(&source) == expected && row.as_ref().unwrap()["receipt"]["sha256"] == expected,
                "host-selected artifact does not match attempt",
            )?;
            let ev = put(
                &output,
                &format!("evidence/{prefix}-source.py"),
                "source",
                &source,
            )?;
            let h = ev["sha256"].clone();
            evidence.push(ev);
            h
        } else {
            Value::Null
        };
        let account_path = format!("{prefix}/accounting.json");
        let account = optional_json(&source_root, &account_path, &mut used)?;
        let account_hash = if let Some((_, bytes)) = &account {
            let ev = put(
                &output,
                &format!("evidence/{prefix}-accounting.json"),
                "usage",
                bytes,
            )?;
            let h = ev["sha256"].clone();
            evidence.push(ev);
            h
        } else {
            Value::Null
        };
        if let Some((accounting, _)) = &account {
            if let Some(records) = accounting["retained_sessions"].as_array() {
                require(records.len() <= 64, "too many retained sessions")?;
                for (index, record) in records.iter().enumerate() {
                    let name = format!("session-{index}.json");
                    require(
                        record["index"] == index
                            && record["name"] == name
                            && record["sha256"] == accounting["contexts"][index]["native_sha256"],
                        "invalid retained session mapping",
                    )?;
                    let bytes = read(
                        &source_root,
                        &format!("{prefix}/retained-sessions/{name}"),
                        &mut used,
                    )?;
                    require(
                        record["sha256"] == hash(&bytes),
                        "retained session hash mismatch",
                    )?;
                    evidence.push(put(
                        &output,
                        &format!("evidence/{prefix}-{name}"),
                        "native_session",
                        &bytes,
                    )?);
                }
            }
        }
        if let Some(expected) = execution["stdout_sha256"].as_str() {
            let bytes = read(&source_root, &format!("{prefix}/adapter.jsonl"), &mut used)?;
            require(
                hash(&bytes) == expected,
                "adapter event log differs from execution",
            )?;
            evidence.push(put(
                &output,
                &format!("evidence/{prefix}-adapter.jsonl"),
                "adapter_events",
                &bytes,
            )?);
        }
        let rate_hash = if let Some(rate) = &model.pricing {
            let ev = put(
                &output,
                &format!("evidence/{prefix}-rates.json"),
                "rate_snapshot",
                &serde_json::to_vec(rate)?,
            )?;
            let h = ev["sha256"].clone();
            evidence.push(ev);
            h
        } else {
            Value::Null
        };
        let contexts = account.as_ref().and_then(|(a, _)| {
            if a["settings_valid"] == true {
                a["contexts"].as_array()
            } else {
                None
            }
        });
        let roots = contexts.map(|v| v.iter().filter(|c| c["parent"].is_null()).count() as u64);
        let delegations = contexts.and_then(|v| {
            v.iter()
                .try_fold(0u64, |sum, c| sum.checked_add(c["spawn_calls"].as_u64()?))
        });
        let mut grading = json!({"status":"unavailable","program_sha256":null,"cases_passed":null,"cases_total":null,"worst_cycles":null,"score_evidence_sha256":null});
        if row
            .as_ref()
            .is_some_and(|r| r["grading"]["correct"] == true)
        {
            let grade_path = format!("{prefix}/independent-grade/independent-result.json");
            let grade_bytes = read(&source_root, &grade_path, &mut used)?;
            let grade = receipt_verify::strict_json(&grade_bytes)?;
            let r = row.as_ref().unwrap();
            require(
                r["grading"]["detail"] == grade
                    && grade["candidate_sha256"] == source_hash
                    && grade["worst_cycles"] == r["grading"]["score"],
                "grading evidence does not match attempt",
            )?;
            let program_path = format!("{prefix}/independent-grade/program.json");
            let program = read(&source_root, &program_path, &mut used)?;
            let seeds: Vec<u64> = serde_json::from_str(
                &plan
                    .challenge
                    .judge_files
                    .iter()
                    .find(|f| f.path == "host/heldout-seeds.json")
                    .ok_or("missing fixed seeds")?
                    .text,
            )?;
            let cases = grade["judge_cases"]
                .as_array()
                .ok_or("missing case results")?;
            let mut maximum = 0u64;
            require(
                seeds.len() == 9 && cases.len() == 9,
                "incomplete fixed cases",
            )?;
            for (case, seed) in cases.iter().zip(seeds) {
                require(
                    case["seed"].as_u64() == Some(seed),
                    "case seed differs from frozen judge",
                )?;
                maximum = maximum.max(case["cycles"].as_u64().ok_or("invalid case cycles")?);
            }
            require(
                program.len() <= 16 * 1024 * 1024
                    && grade["program_sha256"] == hash(&program)
                    && grade["worst_cycles"].as_u64() == Some(maximum)
                    && grade["original_upstream_exit_code"] == 0
                    && grade["upstream_replay"]["version"] == "upstream-program-replay/1"
                    && grade["upstream_replay"]["program_sha256"] == hash(&program)
                    && grade["upstream_replay"]["cases"]
                        .as_array()
                        .is_some_and(|v| {
                            v.len() == 8
                                && v.iter().all(|r| {
                                    r["seed"].as_u64().is_some() && r["cycles"].as_u64().is_some()
                                })
                        }),
                "grading evidence is incomplete",
            )?;
            let pe = put(
                &output,
                &format!("evidence/{prefix}-program.json"),
                "program",
                &program,
            )?;
            let ge = put(
                &output,
                &format!("evidence/{prefix}-grade.json"),
                "score",
                &grade_bytes,
            )?;
            grading = json!({"status":"verified","program_sha256":pe["sha256"],"cases_passed":17,"cases_total":17,
                "worst_cycles":grade["worst_cycles"],"score_evidence_sha256":ge["sha256"]});
            evidence.extend([pe, ge]);
        }
        let comparison = if grading["status"] == "verified" {
            "descriptive_only"
        } else {
            "ineligible"
        };
        let mut reasons = vec!["protocol-unverified"];
        if row.is_none() {
            reasons.push("receipt-exported-before-attempt");
        }
        if cell.unavailable.is_some() {
            reasons.push("planned-tier-unavailable");
        } else if checkpoint_at.is_none() {
            reasons.push("checkpoint-wall-time-unavailable");
        }
        if cell.unavailable.is_none() && row.as_ref().is_some_and(|r| r["valid"] == false) {
            reasons.push("runner-reported-failure");
        }
        let receipt = json!({"schema_version":"1.0.0","protocol":"solo-vliw/1.0.0",
            "identity":{"campaign_id":anchor,"cell_id":format!("m{}-{}-w{}",cell.model_index,cell.tier,cell.workers),"attempt_id":cell.id,"revision":1,"supersedes_sha256":null,"replacement_of":null},
            "inputs":{"plan_sha256":anchor,"challenge_id":plan.challenge.id,"challenge_version":plan.challenge.version,"challenge_sha256":challenge_ev["sha256"],
                "judge_version":"vliw-v2+upstream-program-replay/1","judge_sha256":judge_ev["sha256"],"prompt_sha256":prompt_ev["sha256"],"environment_sha256":null,"tool_policy_sha256":policy_ev["sha256"]},
            "model":{"requested":model.id,"provider":null,"served_model":null,"served_revision":null,"service_tier":null,"precision":null,"native_effort":effort,
                "adapter":model.adapter,"adapter_sha256":adapter_hash,"harness_sha256":plan.runner_sha256,"effective_context_sha256":null},
            "execution":{"state":state,"started_at":started_at,"cutoff_at":cutoff_at,"budget_seconds":plan.config.seconds,"elapsed_ms":elapsed_ms,
                "cutoff_overshoot_ms":overshoot_ms,"selected_source_sha256":source_hash,"checkpoint_at":checkpoint_at,"root_sessions":roots,"delegations":delegations},
            "grading":grading,"accounting":{"status":"unknown","lower_usd":null,"upper_usd":null,"rate_snapshot_sha256":rate_hash,"usage_evidence_sha256":account_hash,"billed_usd":null},
            "verdict":{"protocol_status":"unverified","comparison_status":comparison,"reasons":reasons},"evidence":evidence});
        save(
            &output.join("receipts").join(format!("{prefix}.json")),
            &receipt,
        )?;
        ledger
            .push(json!({"attempt_id":cell.id,"state":"provisional_v1_receipt","execution":state}));
        receipt_count += 1;
    }
    let missing = plan.cells.len() - receipt_count;
    let summary = json!({"status":"provisional","planned":plan.cells.len(),"receipts":receipt_count,"unavailable_without_v1_receipt":missing,
        "protocol_conformant":false,"attempts":ledger});
    save(&output.join("coverage.json"), &summary)?;
    println!("{}", serde_json::to_string_pretty(&summary)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unsuccessful_process_is_not_a_completed_attempt() {
        assert_eq!(
            execution_state(false, true, &json!({"stop":"completed","exit_code":1})),
            "infrastructure_error"
        );
        assert_eq!(
            execution_state(false, true, &json!({"stop":"completed","exit_code":0})),
            "completed"
        );
        assert_eq!(
            execution_state(false, true, &json!({"stop":"deadline","exit_code":null})),
            "deadline"
        );
        assert_eq!(execution_state(false, false, &Value::Null), "unfinished");
    }
}
