use super::*;
use reqwest::blocking::Client;
use rust_decimal::Decimal;
use std::{
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    os::unix::process::CommandExt,
    thread,
};

const MODEL: &str = "deepseek-v4.1-flash-1017";
const ROUTER: &str = "https://router.inference.ai.exchange/v1";
const BYTE_LIMIT: u64 = 64 * 1024 * 1024;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub provider: String,
    pub deployment: String,
    pub precision: String,
    pub attempt_cap_usd: String,
    #[serde(default = "default_output_limit")]
    pub max_output_tokens: u64,
}
fn default_output_limit() -> u64 { 32768 }
pub fn money(value: &Value) -> Result<Decimal> {
    let text = value.as_str().map(str::to_owned).unwrap_or_else(|| value.to_string());
    let amount = if let Some((base, _)) = text.split_once(['e', 'E']) {
        Decimal::from_str_exact(base)?;
        Decimal::from_scientific(&text)?
    } else {
        Decimal::from_str_exact(&text)?
    };
    require(amount >= Decimal::ZERO, "negative or malformed Liquid charge")?;
    Ok(amount)
}
pub fn validate(model: &Model) -> Result<()> {
    if !["liquid_codex", "liquid_chat"].contains(&model.adapter.as_str()) {
        return require(model.liquid.is_none(), "Liquid settings require liquid_codex");
    }
    let s = model.liquid.as_ref().ok_or("missing Liquid settings")?;
    require(
        [MODEL, "deepseek-v4.1-flash"].contains(&model.id.as_str()) && model.max_workers == 0 && model.args.is_empty() && model.codex_home.is_none(),
        "Liquid adapter requires solo DeepSeek V4.1 Flash and an isolated home",
    )?;
    require(
        model.pricing.is_none(),
        "Liquid actual receipts must not be replaced by fixed prices",
    )?;
    require(
        !s.provider.is_empty() && s.provider.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "pin one exact Liquid provider handle",
    )?;
    require(
        s.deployment.starts_with(&format!("{}/", s.provider))
            && s.deployment.len() > s.provider.len() + 1
            && s.deployment.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_/.:".contains(&b)),
        "pin one exact Liquid deployment symbol",
    )?;
    require(
        !s.precision.is_empty() && model.tiers.values().all(|v| ["low", "medium", "high"].contains(&v.as_str())),
        "unsupported Liquid precision or effort",
    )?;
    require(model.adapter != "liquid_chat" || (model.program == "/usr/bin/bwrap" && model.expected_version.is_none()), "Chat loop requires the pinned Bubblewrap sandbox")?;
    require((1..=393216).contains(&s.max_output_tokens), "invalid explicit output limit")?;
    let cap = money(&json!(s.attempt_cap_usd))?;
    require(cap > Decimal::ZERO && cap <= Decimal::from(10), "Liquid cap must be positive and at most $10")
}
pub fn native_model(model: &Model, dir: &Path) -> Model {
    let mut native = model.clone();
    if model.adapter == "liquid_codex" {
        native.codex_home = Some(dir.join("codex-home").display().to_string());
    }
    native
}
fn persist(path: &Path, value: &Value) -> Result<()> {
    save(path, value)?;
    fs::File::open(path)?.sync_all()?;
    fs::File::open(path.parent().unwrap())?.sync_all()?;
    Ok(())
}
fn identity_ok(receipt: &Value, model: &Model) -> Result<()> {
    let s = model.liquid.as_ref().unwrap();
    require(
        receipt["provider_slug"] == s.provider
            && receipt["addressing"]["requested"] == s.deployment
            && receipt["addressing"]["served_model"] == model.id
            && receipt["addressing"]["served_precision"] == s.precision,
        "Liquid served settings mismatch",
    )?;
    require(
        receipt["addressing"]["synthetic"] == false && receipt["addressing"]["unverified"] == false,
        "Liquid receipt lacks verified real deployment identity",
    )?;
    require(
        receipt["offer_id"].as_str().is_some_and(|v| !v.is_empty()),
        "Liquid offer identity missing",
    )?;
    Ok(())
}
fn receipt_ok(receipt: &Value, row: &Value, model: &Model) -> Result<Decimal> {
    let s = model.liquid.as_ref().unwrap();
    require(
        ["settled", "credited"].contains(&receipt["status"].as_str().unwrap_or("")),
        "Liquid receipt pending",
    )?;
    require(
        receipt["job_id"].as_str().is_some_and(|id| !id.is_empty()) && receipt["job_id"] == row["job_id"],
        "Liquid job identity mismatch",
    )?;
    identity_ok(receipt, model)?;
    for key in ["tokens_in", "tokens_cached", "tokens_cache_write", "tokens_out"] {
        require(receipt["usage"][key].as_u64().is_some(), "Liquid token usage missing")?;
    }
    require(
        receipt["usage"]["tokens_cached"]
            .as_u64()
            .unwrap()
            .checked_add(receipt["usage"]["tokens_cache_write"].as_u64().unwrap())
            .is_some_and(|n| n <= receipt["usage"]["tokens_in"].as_u64().unwrap()),
        "Liquid cache usage exceeds input",
    )?;
    let charge = money(&receipt["charge"]["total_usd"])?;
    let cap = money(&receipt["charge"]["cap_usd"])?;
    require(
        charge <= cap && cap <= money(&row["reserved_cap_usd"])? && cap <= money(&json!(s.attempt_cap_usd))?,
        "Liquid receipt exceeds cap",
    )?;
    money(&receipt["charge"]["fee_usd"])?;
    money(&receipt["charge"]["credits_usd"])?;
    Ok(charge)
}
fn summary(model: &Model, ledger: &Value) -> Result<Value> {
    let rows = ledger["requests"].as_array().ok_or("malformed Liquid ledger")?;
    let mut ids = BTreeSet::new();
    let mut sum = Decimal::ZERO;
    let mut complete = !rows.is_empty() && ledger["closed"] == true;
    let mut settings = !rows.is_empty();
    let mut known = 0;
    let mut errors = vec![];
    let mut token_usage = vec![];
    let mut usage_complete = complete;
    for row in rows {
        let receipt = &row["receipt"];
        if let Some(id) = row["job_id"].as_str() {
            require(ids.insert(id), "duplicate Liquid job id")?;
        }
        // Charges remain visible even when the deployment failed the benchmark contract.
        if ["settled", "credited"].contains(&receipt["status"].as_str().unwrap_or(""))
            && receipt["job_id"] == row["job_id"]
            && !receipt["job_id"].is_null()
        {
            if let Ok(charge) = money(&receipt["charge"]["total_usd"]) {
                sum = sum.checked_add(charge).ok_or("Liquid charge overflow")?;
                known += 1;
            }
        }
        if let Err(error) = identity_ok(receipt, model).and_then(|_| {
            require(receipt["job_id"] == row["job_id"] && row["receipt_conflict"] != true, "receipt identity/conflict mismatch")?;
            if ["settled", "credited"].contains(&receipt["status"].as_str().unwrap_or("")) { receipt_ok(receipt, row, model)?; }
            Ok(())
        }) {
            settings = false;
            errors.push(error.to_string());
        }
        let metadata = row.get("receipt_metadata").unwrap_or(receipt);
        let meters = &metadata["meters"];
        let input = ["uncached_input", "cache_read", "cache_write_short", "cache_write_long"].iter()
            .try_fold(0u64, |sum, key| sum.checked_add(meters[*key].as_u64()?));
        let writes = meters["cache_write_short"].as_u64().zip(meters["cache_write_long"].as_u64()).and_then(|(a,b)| a.checked_add(b));
        let matches = receipt_ok(receipt, row, model).is_ok() && (metadata == receipt || (metadata["job_id"] == receipt["job_id"]
            && metadata["provider_slug"] == receipt["provider_slug"]
            && money(&metadata["buyer_charge_usd"]).ok().zip(money(&receipt["charge"]["total_usd"]).ok()).is_some_and(|(a,b)| a==b)
            && input.is_some() && input == receipt["usage"]["tokens_in"].as_u64()
            && meters["cache_read"] == receipt["usage"]["tokens_cached"] && writes == receipt["usage"]["tokens_cache_write"].as_u64()
            && meters["generation"] == receipt["usage"]["tokens_out"]));
        let p = &metadata["usage_provenance"];
        let reported = p["prompt_tokens"].as_u64().or(p["input_tokens"].as_u64()) == receipt["usage"]["tokens_in"].as_u64()
            && p["completion_tokens"].as_u64().or(p["output_tokens"].as_u64()) == receipt["usage"]["tokens_out"].as_u64();
        let estimated = if !matches { None } else if p["estimated"] == true
            || metadata["tokenizer_id"].as_str().is_some_and(|s| s.starts_with("liquid.estimate@")) { Some(true) }
            else if p["estimated"] == false || reported { Some(false) } else { None };
        let provenance = match estimated { Some(true) => "estimated", Some(false) => "provider_reported", None => "unknown" };
        usage_complete &= estimated == Some(false) && row["response_complete"] == true
            && (ledger["protocol"] != "chat_completions" || row["accepted"] == true)
            && !["error", "length"].contains(&receipt["finish_reason"].as_str().unwrap_or("")) && receipt["timing"]["service"] != "failed";
        token_usage.push(json!({"job_id":row["job_id"],"usage":receipt["usage"],"provenance":provenance,
            "estimated":estimated,"usage_provenance":if matches {metadata["usage_provenance"].clone()} else {Value::Null},
            "tokenizer_id":if matches {metadata["tokenizer_id"].clone()} else {Value::Null},"finish_reason":receipt["finish_reason"]}));
        complete &= row["receipt_conflict"] != true;
    }
    complete &= known == rows.len();
    Ok(json!({"actual_charge_usd":if complete {Some(sum.to_string())} else {None},
        "known_charge_usd":sum.to_string(),"complete":complete,"settings_valid":settings,
        "requests":rows.len(),"settled_requests":known,"errors":errors,"ledger_closed":ledger["closed"],
        "usage_complete":usage_complete&&complete&&settings,"token_usage":token_usage}))
}
pub fn median_charge(mut values: Vec<Decimal>) -> Option<String> {
    if values.is_empty() {
        return None;
    }
    values.sort();
    let n = values.len();
    Some(
        (if n % 2 == 1 {
            values[n / 2]
        } else {
            (values[n / 2 - 1] + values[n / 2]) / Decimal::from(2)
        })
        .to_string(),
    )
}
pub fn account(model: &Model, dir: &Path) -> Value {
    load::<Value>(&dir.join("liquid/ledger.json"))
        .and_then(|v| summary(model, &v))
        .unwrap_or_else(|e| json!({"complete":false,"settings_valid":false,"actual_charge_usd":null,"error":e.to_string()}))
}
pub fn report_charge(accounting: &Value) -> Result<Option<Decimal>> {
    if accounting.is_null() {
        return Ok(None);
    }
    if accounting["complete"] == true {
        return money(&accounting["actual_charge_usd"]).map(Some);
    }
    require(
        accounting["actual_charge_usd"].is_null(),
        "incomplete Liquid accounting has an actual total",
    )?;
    Ok(None)
}
fn sanitize(value: &Value, secrets: &[&str]) -> Value {
    match value {
        Value::Object(fields) => Value::Object(fields.iter().map(|(k,v)| {
            let credential = matches!(k.to_ascii_lowercase().replace(['_', '-'], "").as_str(),
                "authorization"|"apikey"|"accesskey"|"accesstoken"|"refreshtoken"|"token"|"password"|"secret"|"credential"|"cookie"|"xapikey");
            let key = secrets.iter().filter(|s|!s.is_empty()).fold(k.clone(), |s,secret|s.replace(*secret,"[REDACTED]"));
            (key, if credential {json!("[REDACTED]")} else {sanitize(v, secrets)})
        }).collect()),
        Value::Array(values) => Value::Array(values.iter().map(|v|sanitize(v, secrets)).collect()),
        Value::String(s) => {
            let mut text = s.clone();
            for secret in secrets.iter().filter(|s|!s.is_empty()) { text = text.replace(*secret, "[REDACTED]"); }
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                if v.is_object() || v.is_array() { return json!(sanitize(&v, secrets).to_string()); }
            }
            json!(text)
        },
        _ => value.clone(),
    }
}
fn capture_request(dir: &Path, index: usize, body: &Value, secrets: &[&str], allowance: u64) -> Result<Value> {
    let bytes = serde_json::to_vec(&sanitize(body, secrets))?;
    require(bytes.len() as u64 <= 8 * 1024 * 1024 && (bytes.len() as u64) < allowance, "Liquid capture exceeds evidence budget")?;
    let name = format!("request-{index}.json");
    let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(dir.join("liquid").join(&name))?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    fs::File::open(dir.join("liquid"))?.sync_all()?;
    Ok(json!({"path":name,"sha256":hash(&bytes),"bytes":bytes.len(),"sanitized":true,"schema_version":1}))
}

pub fn admit(models: &[Model]) -> Result<()> {
    for model in models.iter().filter(|m| m.liquid.is_some()) {
        require(model.adapter == "liquid_chat", "Responses adapter retired; prepare a new liquid_chat campaign")?;
        require(std::env::var("VLIW_LIQUID_ENABLE_PAID").as_deref() == Ok("1"), "Liquid paid execution disabled")?;
        require(std::env::var("LIQUID_API_KEY").is_ok_and(|v| !v.is_empty()), "LIQUID_API_KEY is required")?;
        require(!model.liquid.as_ref().unwrap().provider.starts_with("REPLACE"), "pin a real Liquid provider")?;
    }
    Ok(())
}
fn client() -> Result<Client> {
    Ok(Client::builder().redirect(reqwest::redirect::Policy::none()).no_proxy().connect_timeout(Duration::from_secs(2)).build()?)
}
fn bounded_body(mut reader: impl Read, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = vec![];
    reader.by_ref().take(limit + 1).read_to_end(&mut bytes)?;
    require(bytes.len() as u64 <= limit, "Liquid body exceeds byte limit")?;
    Ok(bytes)
}
fn remaining(deadline: u128) -> Duration {
    Duration::from_nanos(deadline.saturating_sub(epoch_ns()).min(u64::MAX as u128) as u64)
}
pub fn command(model: &Model, dir: &Path) -> Result<Command> {
    fs::create_dir(dir.join("liquid"))?;
    save(&dir.join("liquid/model.json"), model)?;
    let mut command = Command::new(std::env::current_exe()?);
    command.args(["liquid-chat-worker".as_ref(), dir.join("liquid/model.json").as_os_str(), dir.join("request.json").as_os_str()]);
    Ok(command)
}
pub fn worker(model_path: &Path, request_path: &Path) -> Result<()> {
    let model: Model = load(model_path)?;
    validate(&model)?;
    admit(std::slice::from_ref(&model))?;
    let request: Value = load(request_path)?;
    require(request["model"] == model.id && request["workers"] == 0, "worker request settings mismatch")?;
    let key = std::env::var("LIQUID_API_KEY")?;
    let dir = request_path.parent().ok_or("missing attempt directory")?;
    let result = chat_loop(&model, &request, dir, ROUTER, &key);
    if request["replay_probe"] == true {
        let receipts = finish(&model, dir);
        println!("{}", account(&model, dir));
        return result.and(receipts);
    }
    result
}
fn shell_command(model: &Model, work: &Path, script: &str) -> Result<Command> {
    let mut command = Command::new(resolve(&model.program)?);
    command.env_clear().env("PATH", "/usr/local/bin:/usr/bin:/bin").env("HOME", "/tmp")
        .env("PYTHONDONTWRITEBYTECODE", "1").env("LC_ALL", "C.UTF-8")
        .args(["--die-with-parent", "--new-session", "--unshare-all", "--ro-bind", "/usr", "/usr",
            "--ro-bind", "/bin", "/bin", "--ro-bind", "/lib", "/lib", "--ro-bind", "/lib64", "/lib64",
            "--ro-bind", "/etc", "/etc", "--tmpfs", "/tmp", "--bind"])
        .arg(work).arg(work).args(["--proc", "/proc", "--dev", "/dev", "--chdir"]).arg(work)
        .args(["--", "/bin/sh", "-c", script]).current_dir(work);
    // Bound both tool logs and generated files, inherited by every descendant.
    unsafe { command.pre_exec(|| {
        let limit = libc::rlimit { rlim_cur: 1048576, rlim_max: 1048576 };
        if libc::setrlimit(libc::RLIMIT_FSIZE, &limit) != 0 { return Err(std::io::Error::last_os_error()); }
        Ok(())
    }); }
    Ok(command)
}
#[derive(Default)]
struct ChatStream {
    text: String,
    reasoning: String,
    details: BTreeMap<u64, Value>,
    calls: BTreeMap<u64, Value>,
    finish: Option<String>,
    receipt: Option<Value>,
    usage: Option<Value>,
    done: bool,
    bytes: Vec<u8>,
    first_delta_seconds: Option<f64>,
    capture: Option<fs::File>,
}
impl ChatStream {
    fn chunk(&mut self, value: &Value) -> Result<()> {
        if let Some(receipt) = value.get("exchange") {
            require(self.receipt.as_ref().map_or(true, |old| old == receipt), "conflicting stream receipts")?;
            self.receipt = Some(receipt.clone());
        }
        require(value.get("error").is_none(), "upstream stream error")?;
        if value["usage"].is_object() { self.usage = Some(value["usage"].clone()); }
        let Some(choices) = value["choices"].as_array() else {
            return require(value["exchange"].is_object(), "missing streamed choices");
        };
        require(choices.len() <= 1, "multiple choices are unsupported")?;
        let Some(choice) = choices.first() else { return Ok(()); };
        require(choice["index"] == 0, "unexpected choice index")?;
        if let Some(finish) = choice["finish_reason"].as_str() {
            require(self.finish.as_deref().map_or(true, |old| old == finish), "conflicting stop reasons")?;
            self.finish = Some(finish.into());
        }
        let delta = &choice["delta"];
        require(delta["tool_calls"].is_null() || delta["tool_calls"].is_array(), "malformed tool delta")?;
        require(delta["reasoning_details"].is_null() || delta["reasoning_details"].is_array(), "malformed reasoning delta")?;
        require(delta["reasoning_content"].is_null() || delta["reasoning_content"].is_string(), "malformed reasoning alias")?;
        for (field, target) in [("content", &mut self.text), ("reasoning", &mut self.reasoning)] {
            if let Some(text) = delta[field].as_str() { target.push_str(text); }
            else { require(delta[field].is_null(), "non-text stream delta")?; }
        }
        if let Some(text) = delta["reasoning_content"].as_str() {
            require(delta["reasoning"].is_null() || delta["reasoning"] == text, "ambiguous reasoning aliases")?;
            if delta["reasoning"].is_null() { self.reasoning.push_str(text); }
        }
        if let Some(parts) = delta["reasoning_details"].as_array() {
            for part in parts {
                let index = part["index"].as_u64().ok_or("missing reasoning block index")?;
                require(index < 1024, "too many reasoning blocks")?;
                let block = self.details.entry(index).or_insert_with(|| json!({}));
                for (key, value) in part.as_object().ok_or("malformed reasoning block")? {
                    if key == "index" { continue; }
                    if value.is_null() { continue; }
                    if ["text", "data", "signature"].contains(&key.as_str()) {
                        let fragment = value.as_str().ok_or("non-text reasoning fragment")?;
                        let mut text = block[key].as_str().unwrap_or("").to_owned(); text.push_str(fragment); block[key] = json!(text);
                    } else {
                        require(block.get(key).map_or(true, |old| old == value), "reasoning block metadata changed")?;
                        block[key] = value.clone();
                    }
                }
            }
        }
        if let Some(calls) = delta["tool_calls"].as_array() {
            for call in calls {
                let index = call["index"].as_u64().ok_or("missing tool index")?;
                require(index < 8, "too many tool calls")?;
                let tool = self.calls.entry(index).or_insert_with(|| json!({"type":"function","function":{"name":"","arguments":""}}));
                if let Some(id) = call["id"].as_str() {
                    require(tool["id"].is_null() || tool["id"] == id, "tool identity changed")?; tool["id"] = json!(id);
                }
                require(call["type"].is_null() || call["type"] == "function", "unsupported tool type")?;
                for key in ["name", "arguments"] {
                    if let Some(fragment) = call["function"][key].as_str() {
                        let mut text = tool["function"][key].as_str().unwrap().to_owned(); text.push_str(fragment); tool["function"][key] = json!(text);
                    }
                }
            }
        }
        Ok(())
    }
    fn read(&mut self, mut reader: impl Read, deadline: u128, limit: usize) -> Result<()> {
        let began = Instant::now();
        let mut pending = Vec::new();
        let mut event = String::new();
        let mut buffer = [0u8; 8192];
        loop {
            require(!adapters::cancelled() && !remaining(deadline).is_zero(), "stream deadline/cancellation")?;
            let n = reader.read(&mut buffer)?;
            if n == 0 { break; }
            require(self.bytes.len() + n <= limit, "stream evidence limit exceeded")?;
            if let Some(file) = self.capture.as_mut() { file.write_all(&buffer[..n])?; }
            self.bytes.extend_from_slice(&buffer[..n]); pending.extend_from_slice(&buffer[..n]);
            while let Some(end) = pending.iter().position(|b| *b == b'\n') {
                let line: Vec<_> = pending.drain(..=end).collect();
                let line = std::str::from_utf8(&line)?.trim_end_matches(['\r', '\n']);
                if line.is_empty() {
                    if !event.is_empty() {
                        require(!self.done, "data after stream terminator")?;
                        if event.trim() == "[DONE]" { self.done = true; }
                        else {
                            self.chunk(&serde_json::from_str::<Value>(&event)?)?;
                            if self.first_delta_seconds.is_none() && (!self.text.is_empty() || !self.reasoning.is_empty() || !self.details.is_empty() || !self.calls.is_empty()) {
                                self.first_delta_seconds = Some(began.elapsed().as_secs_f64());
                            }
                        }
                        event.clear();
                    }
                } else if let Some(data) = line.strip_prefix("data:") {
                    if !event.is_empty() { event.push('\n'); } event.push_str(data.strip_prefix(' ').unwrap_or(data));
                }
            }
            if self.done { break; }
        }
        require(self.done && pending.is_empty() && event.is_empty() && self.finish.is_some(), "incomplete stream")
    }
    fn assistant(&self) -> Result<Value> {
        let mut message = json!({"role":"assistant","content":self.text});
        if !self.reasoning.is_empty() { message["reasoning"] = json!(self.reasoning); }
        let mut details = self.details.values().cloned().collect::<Vec<_>>();
        if details.is_empty() && !self.reasoning.is_empty() { details.push(json!({"type":"reasoning.text","text":self.reasoning})); }
        if !details.is_empty() { message["reasoning_details"] = json!(details); }
        if !self.calls.is_empty() { message["tool_calls"] = json!(self.calls.values().collect::<Vec<_>>()); }
        Ok(message)
    }
}
fn read_receipt(client: &Client, endpoint: &str, key: &str, row: &mut Value, deadline: u128) -> Result<()> {
    let id = row["job_id"].as_str().ok_or("missing Liquid job id")?.to_owned();
    require(!id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'), "unsafe Liquid job id")?;
    let provisional = row["receipt"].is_null() || ["pending", "reserved"].contains(&row["receipt"]["status"].as_str().unwrap_or(""));
    let timeout = remaining(deadline).min(Duration::from_secs(1));
    require(!timeout.is_zero(), "receipt read window closed")?;
    let response = client.get(format!("{endpoint}/exchange/jobs/{id}")).bearer_auth(key).timeout(timeout).send()?;
    require(response.status().is_success(), "canonical receipt unavailable")?;
    let metadata: Value = serde_json::from_slice(&bounded_body(response, 65536)?)?;
    let receipt = if metadata["exchange"].is_object() { metadata["exchange"].clone() } else { metadata.clone() };
    require(receipt["job_id"] == id, "canonical receipt job mismatch")?;
    let immutable = ["/job_id", "/provider_slug", "/offer_id", "/status", "/finish_reason",
        "/usage/tokens_in", "/usage/tokens_cached", "/usage/tokens_cache_write", "/usage/tokens_out", "/addressing/requested", "/addressing/served_model", "/addressing/served_precision", "/addressing/synthetic", "/addressing/unverified"];
    let same_money = ["total_usd", "cap_usd", "fee_usd", "credits_usd"].iter().all(|k|
        money(&row["receipt"]["charge"][*k]).ok().zip(money(&receipt["charge"][*k]).ok()).is_some_and(|(a,b)| a==b));
    if provisional || (same_money && immutable.iter().all(|p| row["receipt"].pointer(p) == receipt.pointer(p))) { row["receipt"] = receipt; }
    else { row["receipt_conflict"] = json!(true); }
    row["receipt_metadata"] = metadata;
    Ok(())
}
fn chat_loop(model: &Model, request: &Value, dir: &Path, endpoint: &str, key: &str) -> Result<()> {
    let seconds = request["seconds"].as_u64().ok_or("missing solver window")?;
    require((1..=600).contains(&seconds) && model.tiers.values().any(|v| Some(v.as_str()) == request["effort"].as_str()), "invalid worker window/effort")?;
    let probe = request["replay_probe"] == true;
    if probe {
        let s = model.liquid.as_ref().unwrap();
        require(seconds <= 120 && request["effort"] == "high" && s.max_output_tokens <= 2048
            && money(&json!(s.attempt_cap_usd))? <= money(&json!("0.10"))?, "replay probe bounds exceeded")?;
    }
    let deadline = request["started_unix_ns"].as_str().ok_or("missing start time")?.parse::<u128>()? + seconds as u128 * 1_000_000_000;
    let work = PathBuf::from(request["workspace"].as_str().ok_or("missing workspace")?);
    let settings = model.liquid.as_ref().unwrap();
    let path = dir.join("liquid/ledger.json");
    let mut ledger = json!({"schema_version":2,"closed":false,"requests":[],"model":model.id,"provider":settings.provider,"precision":settings.precision,"effort":request["effort"],"protocol":"chat_completions","loop_complete":false});
    persist(&path, &ledger)?;
    let mut messages = vec![json!({"role":"system","content":"You are an autonomous coding agent. Use the shell tool to inspect, edit and test the supplied workspace. Work incrementally and preserve correct checkpoints with the supplied checker. Continue until the task is complete or the original deadline expires. Follow the task's limits; do not delegate. Shell tools have no network and receive no API keys."}),
        json!({"role":"user","content":request["prompt"]})];
    if probe { messages[0]["content"] = json!("Follow the user's two-turn reasoning memory test. Use the shell tool exactly once, then give the requested final answer. Do not inspect files or perform any other actions."); }
    let client = client()?;
    let (mut retained, mut tool_count) = (0u64, 0usize);
    let mut canary = None;
    let result = (|| -> Result<()> {
        for index in 0..if probe { 2 } else { 128 } {
            require(!adapters::cancelled() && !remaining(deadline).is_zero(), "solver deadline/cancellation")?;
            let mut reserved = Decimal::ZERO;
            for row in ledger["requests"].as_array().unwrap() {
                reserved = reserved.checked_add(receipt_ok(&row["receipt"], row, model).unwrap_or(money(&row["reserved_cap_usd"])?)).ok_or("budget overflow")?;
            }
            let cap = money(&json!(settings.attempt_cap_usd))?.checked_sub(reserved).ok_or("budget overflow")?;
            require(cap > Decimal::ZERO, "Liquid attempt cap exhausted or reserved")?;
            let body = json!({"model":settings.deployment,"messages":messages,"tools":[{"type":"function","function":{"name":"shell","description":"Run a shell command in the isolated benchmark workspace; use it to read, edit and test files.","parameters":{"type":"object","properties":{"command":{"type":"string"}},"required":["command"],"additionalProperties":false}}}],
                "tool_choice":"auto","parallel_tool_calls":false,"stream":true,"stream_options":{"include_usage":true},"reasoning_effort":request["effort"],"max_tokens":settings.max_output_tokens,
                "exchange":{"allowed_providers":[settings.provider],"response_cache":false,"cache":"off","cap_usd":serde_json::from_str::<Value>(&cap.to_string())?}});
            if probe && index == 1 {
                let mut visible = body.clone();
                for message in visible["messages"].as_array_mut().unwrap() {
                    message.as_object_mut().unwrap().remove("reasoning");
                    message.as_object_mut().unwrap().remove("reasoning_details");
                }
                require(!visible.to_string().contains(canary.as_deref().ok_or("missing probe canary")?), "canary leaked outside reasoning")?;
            }
            let capture = capture_request(dir, index, &body, &[key], BYTE_LIMIT.saturating_sub(retained))?;
            retained += capture["bytes"].as_u64().unwrap();
            ledger["requests"].as_array_mut().unwrap().push(json!({"index":index,"reserved_cap_usd":cap.to_string(),"request_capture":capture,"request_sha256":hash(&serde_json::to_vec(&body)?),"started_unix_ns":epoch_ns().to_string(),"receipt":null,"job_id":null,"response_complete":false}));
            persist(&path, &ledger)?;
            let began = Instant::now();
            let response = client.post(format!("{endpoint}/chat/completions")).bearer_auth(key).timeout(remaining(deadline).max(Duration::from_nanos(1))).json(&body).send()?;
            let headers_seconds = began.elapsed().as_secs_f64();
            ledger["requests"][index]["http_status"] = json!(response.status().as_u16());
            ledger["requests"][index]["job_id"] = json!(response.headers().get("x-liquid-job-id").and_then(|v| v.to_str().ok()));
            persist(&path, &ledger)?;
            require(response.status().is_success(), "upstream HTTP failure; charge unresolved")?;
            let capture = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(dir.join(format!("liquid/response-{index}.sse")))?;
            let mut stream = ChatStream {capture:Some(capture), ..ChatStream::default()};
            let parsed = stream.read(response, deadline, (BYTE_LIMIT.saturating_sub(retained) as usize).min(8 * 1024 * 1024));
            retained += stream.bytes.len() as u64;
            let row = &mut ledger["requests"][index];
            row["response_sha256"] = json!(hash(&stream.bytes)); row["response_complete"] = json!(parsed.is_ok());
            row["headers_seconds"] = json!(headers_seconds); row["elapsed_seconds"] = json!(began.elapsed().as_secs_f64());
            row["first_content_seconds"] = json!(stream.first_delta_seconds.map(|s| s + headers_seconds));
            if let Some(receipt) = &stream.receipt {
                if row["job_id"].is_null() { row["job_id"] = receipt["job_id"].clone(); }
                row["receipt"] = receipt.clone();
            }
            persist(&path, &ledger)?;
            parsed?;
            for _ in 0..3 {
                if row_settled(&ledger["requests"][index]) { break; }
                let _ = read_receipt(&client, endpoint, key, &mut ledger["requests"][index], deadline);
                persist(&path, &ledger)?;
                thread::sleep(Duration::from_millis(50).min(remaining(deadline)));
            }
            receipt_ok(&ledger["requests"][index]["receipt"], &ledger["requests"][index], model)?;
            require(ledger["requests"][index]["receipt_conflict"] != true, "conflicting receipt")?;
            require(stream.finish.as_deref() == ledger["requests"][index]["receipt"]["finish_reason"].as_str(), "receipt stop reason mismatch")?;
            require([Some("tool_calls"), Some("stop")].contains(&stream.finish.as_deref()), "token limit or unsupported stop; no automatic continuation")?;
            ledger["requests"][index]["accepted"] = json!(true);
            persist(&path, &ledger)?;
            let message = stream.assistant()?;
            if probe && index == 0 {
                require(stream.finish.as_deref() == Some("tool_calls") && stream.text.trim().is_empty()
                    && stream.calls.len() == 1, "probe needs one native reasoning-only tool turn")?;
                canary = Some(replay_canary(&message)?);
                ledger["replay_probe"] = json!({"canary":canary,"origin":"native_assistant_reasoning","passed":false});
            }
            messages.push(message);
            if stream.finish.as_deref() == Some("stop") {
                require(stream.calls.is_empty() && !stream.text.trim().is_empty(), "empty final answer or inconsistent tools")?;
                if probe {
                    require(index == 1 && Some(stream.text.trim()) == canary.as_deref(), "reasoning replay answer mismatch")?;
                    ledger["replay_probe"]["passed"] = json!(true);
                    ledger["replay_probe"]["absent_outside_reasoning"] = json!(true);
                }
                ledger["loop_complete"] = json!(true); return Ok(());
            }
            require(!probe || index == 0, "probe forbids additional tool calls")?;
            require(!stream.calls.is_empty(), "tool stop without tool calls")?;
            let mut ids = BTreeSet::new();
            let mut scripts = vec![];
            for tool in stream.calls.values() {
                let id = tool["id"].as_str().ok_or("missing tool id")?;
                require(!id.is_empty() && ids.insert(id) && tool["function"]["name"] == "shell", "duplicate or unsupported tool")?;
                let args: Value = serde_json::from_str(tool["function"]["arguments"].as_str().ok_or("missing tool arguments")?)?;
                require(args.as_object().is_some_and(|v| v.len() == 1), "unexpected shell arguments")?;
                let script = args["command"].as_str().ok_or("missing shell command")?.to_owned();
                require(!probe || script == "printf ready", "probe permits only the fixed harmless command")?;
                require(script.len() <= 32768, "shell command too large")?; scripts.push((id.to_owned(), script));
            }
            for (id, script) in scripts {
                require(!remaining(deadline).is_zero() && !adapters::cancelled() && retained < BYTE_LIMIT, "tool window/evidence budget closed")?;
                let name = format!("tool-{tool_count}"); tool_count += 1;
                let execution = adapters::bounded(shell_command(model, &work, &script)?, remaining(deadline), dir, &name, None)?;
                let stdout = bounded_body(fs::File::open(dir.join(format!("{name}.jsonl")))?, 1048576)?;
                let stderr = bounded_body(fs::File::open(dir.join(format!("{name}.stderr")))?, 1048576)?;
                retained += (stdout.len() + stderr.len()) as u64;
                let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).chars().take(12000).collect::<String>();
                let result = json!({"execution":execution,"stdout":text(&stdout),"stderr":text(&stderr),"output_truncated":String::from_utf8_lossy(&stdout).chars().count()>12000 || String::from_utf8_lossy(&stderr).chars().count()>12000});
                save(&dir.join(format!("{name}.json")), &json!({"call_id":id,"command":script,"result":result}))?;
                require(execution["stop"] == "completed", "tool interrupted at deadline/cancellation/log limit")?;
                messages.push(json!({"role":"tool","tool_call_id":id,"content":result.to_string()}));
            }
        }
        Err("request limit exhausted".into())
    })();
    if let Err(error) = &result { ledger["error"] = json!(error.to_string()); }
    ledger["tool_calls"] = json!(tool_count);
    persist(&path, &ledger)?;
    result
}
fn replay_canary(message: &Value) -> Result<String> {
    let mut values = BTreeSet::new();
    let mut texts = vec![message["reasoning"].as_str().unwrap_or("")];
    if let Some(details) = message["reasoning_details"].as_array() {
        texts.extend(details.iter().filter_map(|v| v["text"].as_str()));
    }
    for text in texts {
        for value in text.split(|c: char| !c.is_ascii_hexdigit()) {
            if value.len() == 32 && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) { values.insert(value.to_owned()); }
        }
    }
    require(values.len() == 1, "probe needs one unambiguous native reasoning canary")?;
    Ok(values.into_iter().next().unwrap())
}
fn row_settled(row: &Value) -> bool {
    ["settled", "credited"].contains(&row["receipt"]["status"].as_str().unwrap_or(""))
}
fn recover(model: &Model, dir: &Path, endpoint: &str, key: &str, budget: Duration) -> Result<()> {
    let path = dir.join("liquid/ledger.json");
    let mut ledger: Value = load(&path)?;
    let deadline = epoch_ns() + budget.as_nanos();
    let client = client()?;
    for row in ledger["requests"].as_array_mut().ok_or("malformed Liquid ledger")? {
        if row["response_complete"] != true {
            if let Some(index) = row["index"].as_u64().filter(|n| *n < 128) {
                if let Ok(file) = fs::File::open(dir.join(format!("liquid/response-{index}.sse"))) {
                    let bytes = bounded_body(file, 8*1024*1024)?;
                    row["response_sha256"] = json!(hash(&bytes)); row["captured_partial_bytes"] = json!(bytes.len());
                }
            }
        }
        if remaining(deadline).is_zero() { break; }
        if row["job_id"].is_string() && (!row_settled(row) || row["receipt_metadata"].is_null()) {
            for _ in 0..3 {
                let _ = read_receipt(&client, endpoint, key, row, deadline);
                if receipt_ok(&row["receipt"], row, model).is_ok() { break; }
                thread::sleep(Duration::from_millis(50).min(remaining(deadline)));
            }
        }
    }
    ledger["closed"] = json!(true);
    persist(&path, &ledger)
}
pub fn finish(model: &Model, dir: &Path) -> Result<()> {
    if !dir.join("liquid/ledger.json").exists() { return Ok(()); }
    recover(model, dir, ROUTER, &std::env::var("LIQUID_API_KEY")?, Duration::from_secs(5))
}
pub fn chat_account(model: &Model, cell: &Cell, dir: &Path) -> Value {
    let liquid = account(model, dir);
    let ledger: Value = load(&dir.join("liquid/ledger.json")).unwrap_or(Value::Null);
    let rows = liquid["token_usage"].as_array().cloned().unwrap_or_default();
    let total = |key: &str| if liquid["complete"] == true { rows.iter().try_fold(0u64, |sum, r| sum.checked_add(r["usage"][key].as_u64()?)) } else { None };
    json!({"contexts":[{"id":cell.id,"parent":null,"model":model.id,"effort":cell.effort,"spawn_calls":0,"protocol":"chat_completions"}],
        "settings_valid":cell.workers==0 && liquid["settings_valid"]==true && ledger["model"]==model.id && ledger["effort"]==cell.effort.as_deref().unwrap_or("") && ledger["protocol"]=="chat_completions","usage_complete":liquid["usage_complete"],
        "recorded_input":total("tokens_in"),"recorded_cached_input":total("tokens_cached"),"recorded_output":total("tokens_out"),
        "cost_equivalent":null,"billing_adjustments_known":liquid["complete"],"liquid":liquid})
}
pub fn reconcile(root: &Path) -> Result<()> {
    let plan: Plan = load(&root.join("plan.json"))?;
    require(fs::read_to_string(root.join("plan.sha256"))? == hash(&fs::read(root.join("plan.json"))?), "sealed plan changed")?;
    super::validate(&plan.config, &plan.challenge, &plan.preset)?;
    let key = std::env::var("LIQUID_API_KEY").map_err(|_| "LIQUID_API_KEY is required for receipt reads")?;
    let began = Instant::now();
    for cell in &plan.cells {
        let model = &plan.config.models[cell.model_index]; let dir = root.join(&cell.id);
        if model.liquid.is_none() || !dir.join("liquid/ledger.json").exists() { continue; }
        recover(model, &dir, ROUTER, &key, Duration::from_secs(15).saturating_sub(began.elapsed()).min(Duration::from_secs(5)))?;
        let accounting = adapters::account(model, cell, &dir); save(&dir.join("accounting.json"), &accounting)?;
        let path = root.join(format!("{}.json", cell.id));
        if path.exists() { let mut row: Value = load(&path)?; row["accounting"] = accounting; save(&path, &row)?; }
    }
    report(root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Cursor, sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU64, Ordering}}};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("liquid-chat-test-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
            fs::create_dir(&dir).unwrap(); fs::create_dir(dir.join("work")).unwrap(); fs::create_dir(dir.join("liquid")).unwrap(); Self(dir)
        }
    }
    impl Drop for Temp { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }
    fn model() -> Model {
        serde_json::from_value(json!({"id":MODEL,"adapter":"liquid_chat","program":"/usr/bin/bwrap","tiers":{"high":"high"},"max_workers":0,
            "liquid":{"provider":"offline-provider","deployment":"offline-provider/deepseek-v4.1-flash-1017","precision":"fp8","attempt_cap_usd":"0.10","max_output_tokens":32768}})).unwrap()
    }
    fn cell() -> Cell { Cell {id:"solo".into(),model_index:0,tier:"high".into(),effort:Some("high".into()),workers:0,repeat:1,unavailable:None} }
    fn request(dir: &Path, seconds: u64) -> Value {
        json!({"model":MODEL,"effort":"high","workers":0,"workspace":dir.join("work"),"seconds":seconds,"started_unix_ns":epoch_ns().to_string(),"prompt":"Use shell to write and check a candidate, then finish."})
    }
    fn receipt(id: &str, finish: &str, charge: &str) -> Value {
        json!({"job_id":id,"provider_slug":"offline-provider","offer_id":"offer","status":"settled",
            "addressing":{"requested":"offline-provider/deepseek-v4.1-flash-1017","served_model":MODEL,"served_precision":"fp8","synthetic":false,"unverified":false},
            "charge":{"total_usd":charge,"cap_usd":"0.04","fee_usd":"0.001","credits_usd":"0"},
            "usage":{"tokens_in":100,"tokens_cached":20,"tokens_cache_write":0,"tokens_out":5},"finish_reason":finish,"timing":{"service":"met"}})
    }
    fn metadata(receipt: &Value) -> Value {
        json!({"exchange":receipt,"job_id":receipt["job_id"],"provider_slug":receipt["provider_slug"],"buyer_charge_usd":receipt["charge"]["total_usd"],
            "meters":{"uncached_input":80,"cache_read":20,"cache_write_short":0,"cache_write_long":0,"generation":5},"tokenizer_id":"DeepSeek",
            "usage_provenance":{"prompt_tokens":100,"completion_tokens":5,"completion_tokens_details":{"reasoning_tokens":3}}})
    }
    fn chunk(delta: Value, finish: Value) -> Value { json!({"choices":[{"index":0,"delta":delta,"finish_reason":finish}]}) }
    fn wire(deltas: Vec<Value>, finish: &str, receipt: &Value, done: bool) -> String {
        let mut chunks = deltas.into_iter().map(|d|chunk(d,Value::Null)).collect::<Vec<_>>();
        let mut last = chunk(json!({}), json!(finish)); last["exchange"] = receipt.clone();
        last["usage"] = json!({"prompt_tokens":100,"completion_tokens":5}); chunks.push(last);
        let mut wire = chunks.iter().map(|v|format!("data: {v}\r\n\r\n")).collect::<String>();
        if done { wire.push_str("data: [DONE]\r\n\r\n"); } wire
    }
    fn tool(script: &str) -> Value {
        json!({"tool_calls":[{"index":0,"id":"call-1","type":"function","function":{"name":"shell","arguments":json!({"command":script}).to_string()}}]})
    }
    struct Mock {
        endpoint: String,
        calls: Arc<Mutex<Vec<Value>>>,
        stop: Arc<AtomicBool>,
        worker: Option<thread::JoinHandle<()>>,
    }
    impl Mock {
        fn new(replies: Vec<(String, String)>, receipts: Vec<Value>, delay: Duration) -> Self {
            let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
            let endpoint = format!("http://{}/v1", server.server_addr());
            let calls = Arc::new(Mutex::new(vec![])); let copy = calls.clone();
            let stop = Arc::new(AtomicBool::new(false)); let end = stop.clone();
            let worker = thread::spawn(move || {
                let mut replies = replies.into_iter();
                while !end.load(Ordering::SeqCst) {
                    let Some(mut r) = server.recv_timeout(Duration::from_millis(20)).unwrap() else {continue;};
                    assert!(r.headers().iter().any(|h|h.field.equiv("Authorization") && h.value.as_str()=="Bearer offline-key"));
                    let body: Value = serde_json::from_slice(&bounded_body(r.as_reader(), 8*1024*1024).unwrap()).unwrap_or(Value::Null);
                    copy.lock().unwrap().push(json!({"url":r.url(),"method":r.method().as_str(),"body":body}));
                    if r.method() == &tiny_http::Method::Post {
                        assert_eq!(r.url(), "/v1/chat/completions");
                        let (id, text) = replies.next().expect("unexpected paid inference retry");
                        if !delay.is_zero() { thread::sleep(delay); }
                        let response = tiny_http::Response::from_string(text).with_header(tiny_http::Header::from_bytes("x-liquid-job-id", id).unwrap());
                        let _ = r.respond(response);
                    } else {
                        let id = r.url().rsplit('/').next().unwrap();
                        let value = receipts.iter().find(|v|v["job_id"]==id).map(metadata).unwrap_or(json!({"error":"missing"}));
                        let _ = r.respond(tiny_http::Response::from_string(value.to_string()));
                    }
                }
            });
            Self {endpoint,calls,stop,worker:Some(worker)}
        }
        fn posts(&self) -> Vec<Value> { self.calls.lock().unwrap().iter().filter(|r|r["method"]=="POST").cloned().collect() }
    }
    impl Drop for Mock { fn drop(&mut self) { self.stop.store(true,Ordering::SeqCst); self.worker.take().unwrap().join().unwrap(); } }
    #[test]
    fn fragmented_stream_preserves_plain_signed_and_encrypted_reasoning_and_arguments() {
        struct Bytes(Cursor<Vec<u8>>);
        impl Read for Bytes { fn read(&mut self, b:&mut[u8])->std::io::Result<usize> {self.0.read(&mut b[..1])} }
        let r=receipt("one","tool_calls","0.01");
        let deltas=vec![json!({"reasoning":"state-π", "reasoning_details":[{"index":0,"type":"reasoning.text","text":"state-π","format":"native","signature":"sig-"},{"index":1,"type":"reasoning.encrypted","data":"opaque-"}]}),
            json!({"reasoning_details":[{"index":0,"type":"reasoning.text","text":"-tail","signature":"end"},{"index":1,"type":"reasoning.encrypted","data":"tail"}]}),
            json!({"tool_calls":[{"index":0,"id":"x","type":"function","function":{"name":"sh","arguments":"{\"command\":"}}]}),
            json!({"tool_calls":[{"index":0,"function":{"name":"ell","arguments":"\"printf ok\"}"}}]})];
        let text=format!(": heartbeat\n\n{}",wire(deltas,"tool_calls",&r,true));
        let mut s=ChatStream::default();s.read(Bytes(Cursor::new(text.into_bytes())),epoch_ns()+2_000_000_000,65536).unwrap();
        let a=s.assistant().unwrap();assert_eq!(a["reasoning"],"state-π");
        assert_eq!(a["reasoning_details"],json!([{"type":"reasoning.text","text":"state-π-tail","format":"native","signature":"sig-end"},{"type":"reasoning.encrypted","data":"opaque-tail"}]));
        assert_eq!(a["tool_calls"][0]["function"]["name"],"shell");
        assert_eq!(a["tool_calls"][0]["function"]["arguments"],"{\"command\":\"printf ok\"}");
    }
    #[test]
    fn malformed_truncated_conflicting_and_oversized_streams_fail_closed() {
        let r=receipt("one","stop","0.01");
        let good=wire(vec![json!({"content":"done"})],"stop",&r,true);
        for text in [good.replace("data: [DONE]\r\n\r\n",""),good.replace("data: [DONE]","data: {broken}"),
            good.replace("data: [DONE]", &format!("data: {}\n\ndata: [DONE]",chunk(json!({}),json!("length")))),
            good.replace("data: [DONE]",&format!("data: {}\n\ndata: [DONE]",json!({"choices":[],"exchange":{"job_id":"wrong"}})))] {
            assert!(ChatStream::default().read(text.as_bytes(),epoch_ns()+1_000_000_000,65536).is_err());
        }
        assert!(ChatStream::default().read(good.as_bytes(),epoch_ns()+1_000_000_000,10).is_err());
    }
    #[test]
    fn chat_round_trip_runs_sandboxed_tools_replays_state_and_decrements_actual_cap() {
        let t=Temp::new();let m=model();
        let a=receipt("a","tool_calls","0.01");let b=receipt("b","tool_calls","0.02");let c=receipt("c","stop","0.01");
        let script="test -z \"$LIQUID_API_KEY\"; test ! -r /home/ubuntu/.codex/auth.json; printf early > candidate.txt";
        let mock=Mock::new(vec![("a".into(),wire(vec![json!({"reasoning":"private-canary","reasoning_details":[{"index":0,"type":"reasoning.text","text":"private-canary","signature":"unchanged","format":"test"}]}),tool(script)],"tool_calls",&a,true)),
            ("b".into(),wire(vec![json!({"reasoning":"next-state"}),tool("test \"$(cat candidate.txt)\" = early; cp candidate.txt selected.txt")],"tool_calls",&b,true)),
            ("c".into(),wire(vec![json!({"content":"done"})],"stop",&c,true))],vec![a,b,c],Duration::ZERO);
        chat_loop(&m,&request(&t.0,10),&t.0,&mock.endpoint,"offline-key").unwrap();
        recover(&m,&t.0,&mock.endpoint,"offline-key",Duration::from_secs(2)).unwrap();
        assert_eq!(fs::read_to_string(t.0.join("work/selected.txt")).unwrap(),"early");
        let posts=mock.posts();assert_eq!(posts.len(),3);
        for (i,cap) in ["0.10","0.09","0.07"].iter().enumerate() {
            let body=&posts[i]["body"];assert_eq!(money(&body["exchange"]["cap_usd"]).unwrap(),money(&json!(cap)).unwrap());
            assert_eq!(body["model"],m.liquid.as_ref().unwrap().deployment);assert_eq!(body["reasoning_effort"],"high");
            assert_eq!(body["max_tokens"],32768);assert_eq!(body["exchange"]["allowed_providers"],json!(["offline-provider"]));
        }
        let first=&posts[1]["body"]["messages"][2];assert_eq!(first["reasoning"],"private-canary");
        assert_eq!(first["reasoning_details"][0]["signature"],"unchanged");assert_eq!(posts[2]["body"]["messages"][2],*first);
        assert_eq!(posts[1]["body"]["messages"][3]["tool_call_id"],"call-1");
        let accounting=chat_account(&m,&cell(),&t.0);assert_eq!(accounting["settings_valid"],true);assert_eq!(accounting["usage_complete"],true);
        assert_eq!(accounting["liquid"]["actual_charge_usd"],"0.04");assert_eq!(accounting["recorded_input"],300);
        assert_eq!(accounting["liquid"]["token_usage"][0]["provenance"],"provider_reported");
        for f in ["request-0.json","request-1.json","request-2.json"] { assert!(!fs::read_to_string(t.0.join("liquid").join(f)).unwrap().contains("offline-key")); }
    }
    #[test]
    fn replay_probe_requires_native_reasoning_only_canary_and_exact_second_answer() {
        let nonce = "7e3a910c4d82f6b019a75e2c03d894af";
        for mode in ["pass", "unlabelled", "leak", "wrong", "extra_tool", "ambiguous"] {
            let passes = ["pass", "unlabelled"].contains(&mode);
            let t = Temp::new(); let mut m = model(); m.liquid.as_mut().unwrap().max_output_tokens = 2048;
            let mut req = request(&t.0, 10); req["replay_probe"] = json!(true);
            let a = receipt("a", "tool_calls", "0.01");
            let b = receipt("b", if mode == "extra_tool" { "tool_calls" } else { "stop" }, "0.02");
            let reason = if mode == "ambiguous" { format!("REPLAY_CANARY={nonce} REPLAY_CANARY=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa") }
                else if mode == "unlabelled" { format!("Let me pick: {nonce}. Remember this after the tool.") }
                else { format!("I privately chose REPLAY_CANARY={nonce}. Remember this after the tool.") };
            let first = json!({"reasoning":reason,"content":if mode == "leak" {nonce} else {""}});
            let second = if mode == "extra_tool" {tool("printf ready")} else {json!({"content":if mode == "wrong" {"unknown"} else {nonce}})};
            let mock = Mock::new(vec![("a".into(),wire(vec![first,tool("printf ready")],"tool_calls",&a,true)),
                ("b".into(),wire(vec![second],b["finish_reason"].as_str().unwrap(),&b,true))],vec![a,b],Duration::ZERO);
            let result = chat_loop(&m,&req,&t.0,&mock.endpoint,"offline-key");
            assert_eq!(result.is_ok(),passes);
            let posts=mock.posts(); assert_eq!(posts.len(),if ["leak","ambiguous"].contains(&mode) {1} else {2});
            let ledger: Value=load(&t.0.join("liquid/ledger.json")).unwrap();
            assert_eq!(ledger["replay_probe"]["passed"]==true,passes);
            if passes {
                assert!(posts[1]["body"]["messages"][2]["reasoning"].as_str().unwrap().contains(nonce));
                let mut body=posts[1]["body"].clone();
                for msg in body["messages"].as_array_mut().unwrap() {
                    msg.as_object_mut().unwrap().remove("reasoning"); msg.as_object_mut().unwrap().remove("reasoning_details");
                }
                assert!(!body.to_string().contains(nonce));
                assert_eq!(money(&posts[1]["body"]["exchange"]["cap_usd"]).unwrap(),money(&json!("0.09")).unwrap());
            }
        }
        let t=Temp::new(); let mut m=model(); m.liquid.as_mut().unwrap().max_output_tokens=2048;
        let mut req=request(&t.0,121); req["replay_probe"]=json!(true);
        assert!(chat_loop(&m,&req,&t.0,"http://127.0.0.1:1","offline-key").is_err());
        req["seconds"]=json!(10); m.liquid.as_mut().unwrap().attempt_cap_usd="0.11".into();
        assert!(chat_loop(&m,&req,&t.0,"http://127.0.0.1:1","offline-key").is_err());
    }
    #[test]
    fn incomplete_tool_calls_and_length_stops_never_execute_or_retry() {
        for (done,finish) in [(false,"tool_calls"),(true,"length")] {
            let t=Temp::new();let r=receipt("a",finish,"0.01");
            let mock=Mock::new(vec![("a".into(),wire(vec![tool("printf bad > must-not-exist")],finish,&r,done))],vec![r],Duration::ZERO);
            assert!(chat_loop(&model(),&request(&t.0,3),&t.0,&mock.endpoint,"offline-key").is_err());
            recover(&model(),&t.0,&mock.endpoint,"offline-key",Duration::from_secs(1)).unwrap();
            assert!(!t.0.join("work/must-not-exist").exists());assert_eq!(mock.posts().len(),1);
            let a=account(&model(),&t.0);assert_eq!(a["usage_complete"],false);assert_eq!(a["actual_charge_usd"],"0.01");
        }
    }
    #[test]
    fn malformed_tool_arguments_and_mismatched_finish_receipts_fail_without_actions() {
        for bad_receipt in [false,true] {
            let t=Temp::new();let r=receipt("a",if bad_receipt {"stop"}else{"tool_calls"},"0.01");
            let mut call=tool("touch must-not-exist");
            if !bad_receipt {call["tool_calls"][0]["function"]["arguments"]=json!("{unfinished");}
            let mock=Mock::new(vec![("a".into(),wire(vec![call],"tool_calls",&r,true))],vec![r],Duration::ZERO);
            assert!(chat_loop(&model(),&request(&t.0,3),&t.0,&mock.endpoint,"offline-key").is_err());
            recover(&model(),&t.0,&mock.endpoint,"offline-key",Duration::from_secs(1)).unwrap();
            assert!(!t.0.join("work/must-not-exist").exists());assert_eq!(mock.posts().len(),1);
            let a=account(&model(),&t.0);assert_eq!(a["actual_charge_usd"],"0.01");
            if bad_receipt {assert_eq!(a["usage_complete"],false);}
        }
    }
    #[test]
    fn reserved_receipt_settles_before_next_dispatch_without_a_ledger_race() {
        let t=Temp::new();let a=receipt("a","tool_calls","0.01");let b=receipt("b","stop","0.01");
        let mut pending=a.clone();pending["status"]=json!("reserved");
        let mock=Mock::new(vec![("a".into(),wire(vec![tool("printf ready")],"tool_calls",&pending,true)),("b".into(),wire(vec![json!({"content":"done"})],"stop",&b,true))],vec![a,b],Duration::ZERO);
        chat_loop(&model(),&request(&t.0,5),&t.0,&mock.endpoint,"offline-key").unwrap();
        let calls=mock.calls.lock().unwrap();assert_eq!(calls[0]["method"],"POST");assert_eq!(calls[1]["method"],"GET");assert_eq!(calls[2]["method"],"POST");
        let l:Value=load(&t.0.join("liquid/ledger.json")).unwrap();assert!(l["requests"][0]["receipt_conflict"].is_null());assert_eq!(l["requests"][0]["receipt"]["status"],"settled");
    }
    #[test]
    fn decimal_ten_dollar_cap_and_unsettled_reservations_block_dispatch() {
        for pending in [false,true] {
            let t=Temp::new();let mut m=model();m.liquid.as_mut().unwrap().attempt_cap_usd="10".into();
            let mut a=receipt("a","tool_calls","9.999999999");a["charge"]["cap_usd"]=json!("10");
            let mut b=receipt("b","tool_calls","0.000000001");b["charge"]["cap_usd"]=json!("0.000000001");
            if pending {a["status"]=json!("reserved");}
            let mock=Mock::new(vec![("a".into(),wire(vec![tool("printf first")],"tool_calls",&a,true)),("b".into(),wire(vec![tool("printf second")],"tool_calls",&b,true))],vec![a,b],Duration::ZERO);
            assert!(chat_loop(&m,&request(&t.0,4),&t.0,&mock.endpoint,"offline-key").is_err());
            let posts=mock.posts();assert_eq!(posts.len(),if pending {1}else{2});
            if !pending {assert_eq!(money(&posts[1]["body"]["exchange"]["cap_usd"]).unwrap(),money(&json!("0.000000001")).unwrap());}
        }
    }
    #[test]
    fn wrong_provider_keeps_charge_but_refuses_tools_and_settings() {
        let t=Temp::new();let mut r=receipt("a","tool_calls","0.01");r["provider_slug"]=json!("substitute");
        let mock=Mock::new(vec![("a".into(),wire(vec![tool("touch wrong")],"tool_calls",&r,true))],vec![r],Duration::ZERO);
        assert!(chat_loop(&model(),&request(&t.0,3),&t.0,&mock.endpoint,"offline-key").is_err());
        recover(&model(),&t.0,&mock.endpoint,"offline-key",Duration::from_secs(1)).unwrap();
        assert!(!t.0.join("work/wrong").exists());let a=chat_account(&model(),&cell(),&t.0);
        assert_eq!(a["settings_valid"],false);assert_eq!(a["liquid"]["known_charge_usd"],"0.01");
    }
    #[test]
    fn capture_redacts_credentials_without_changing_replayed_reasoning() {
        let t=Temp::new();let x=json!({"authorization":"secret-value","messages":[{"role":"assistant","reasoning":"remember state","reasoning_details":[{"type":"reasoning.encrypted","data":"opaque","signature":"sig"}]}],"nested":"{\"api_key\":\"secret-value\"}"});
        let c=capture_request(&t.0,0,&x,&["secret-value"],65536).unwrap();let bytes=fs::read(t.0.join("liquid/request-0.json")).unwrap();
        assert_eq!(c["sha256"],hash(&bytes));assert!(!String::from_utf8_lossy(&bytes).contains("secret-value"));
        let saved:Value=serde_json::from_slice(&bytes).unwrap();assert_eq!(saved["messages"],x["messages"]);
    }
    #[test]
    fn parser_handles_reasoning_alias_without_fabricating_a_summary() {
        let mut s=ChatStream::default();s.chunk(&chunk(json!({"reasoning_content":"native thought"}),Value::Null)).unwrap();
        let a=s.assistant().unwrap();assert_eq!(a["reasoning"],"native thought");assert_eq!(a["reasoning_details"][0]["text"],"native thought");assert!(a.get("summary").is_none());
    }
    #[test]
    fn accounting_does_not_turn_provisional_or_estimated_usage_into_exact_zero() {
        let t=Temp::new();let mut r=receipt("a","length","0.01");r["status"]=json!("reserved");
        let path=t.0.join("liquid/ledger.json");let row=json!({"job_id":"a","receipt":r,"reserved_cap_usd":"0.10","response_complete":false});
        save(&path,&json!({"closed":true,"model":MODEL,"effort":"high","protocol":"chat_completions","requests":[row]})).unwrap();
        let a=chat_account(&model(),&cell(),&t.0);assert_eq!(a["settings_valid"],true);assert!(a["recorded_input"].is_null());assert!(a["liquid"]["actual_charge_usd"].is_null());assert_eq!(a["usage_complete"],false);
        let mut l:Value=load(&path).unwrap();l["requests"][0]["receipt"]["status"]=json!("settled");let mut md=metadata(&l["requests"][0]["receipt"]);md["tokenizer_id"]=json!("liquid.estimate@v1");l["requests"][0]["receipt_metadata"]=md;save(&path,&l).unwrap();
        let a=account(&model(),&t.0);assert_eq!(a["actual_charge_usd"],"0.01");assert_eq!(a["token_usage"][0]["estimated"],true);assert_eq!(a["usage_complete"],false);
    }
    #[test]
    fn worker_contract_rejects_wrong_effort_wide_caps_and_old_adapter_execution() {
        let mut m=model();validate(&m).unwrap();m.liquid.as_mut().unwrap().attempt_cap_usd="10.01".into();assert!(validate(&m).is_err());
        m=model();m.program="/bin/sh".into();assert!(validate(&m).is_err());
        m=model();m.max_workers=1;assert!(validate(&m).is_err());
        m=model();m.adapter="liquid_codex".into();assert!(admit(&[m]).unwrap_err().to_string().contains("retired"));
        let t=Temp::new();let mut q=request(&t.0,1);q["effort"]=json!("low");assert!(chat_loop(&model(),&q,&t.0,"http://127.0.0.1:1/v1","offline-key").is_err());
    }
    fn subprocess(t: &Temp, endpoint: &str) -> Command {
        save(&t.0.join("model.json"), &model()).unwrap();save(&t.0.join("request.json"), &request(&t.0,5)).unwrap();
        let mut c=Command::new(std::env::current_exe().unwrap());
        c.args(["--exact","liquid::tests::offline_worker_entry","--ignored","--nocapture"])
            .env("VLIW_CHAT_OFFLINE", &t.0).env("VLIW_CHAT_OFFLINE_ENDPOINT",endpoint)
            .env_remove("LIQUID_API_KEY").env_remove("VLIW_LIQUID_ENABLE_PAID");c
    }
    #[test]
    #[ignore = "subprocess fixture; invoked by offline deadline tests only"]
    fn offline_worker_entry() {
        let dir=PathBuf::from(std::env::var("VLIW_CHAT_OFFLINE").expect("offline fixture directory required"));
        let endpoint=std::env::var("VLIW_CHAT_OFFLINE_ENDPOINT").unwrap();assert!(endpoint.starts_with("http://127.0.0.1:"));
        chat_loop(&load(&dir.join("model.json")).unwrap(),&load(&dir.join("request.json")).unwrap(),&dir,&endpoint,"offline-key").unwrap();
    }
    #[test]
    fn parent_deadline_freezes_selection_and_kills_stream_and_background_tools() {
        for slow_stream in [true,false] {
            let t=Temp::new();fs::write(t.0.join("work/selected.txt"),"early").unwrap();
            let r=receipt("a","tool_calls","0.01");let script="(sleep 0.5; printf late > selected.txt) & sleep 5";
            let mock=Mock::new(vec![("a".into(),wire(vec![tool(script)],"tool_calls",&r,true))],vec![r],if slow_stream {Duration::from_millis(700)}else{Duration::ZERO});
            let execution=adapters::bounded(subprocess(&t,&mock.endpoint),Duration::from_millis(200),&t.0,"parent",Some((&t.0.join("work/selected.txt"),&t.0.join("frozen"),&t.0.join("receipt")))).unwrap();
            assert_eq!(execution["stop"],"deadline");assert!(execution["elapsed_seconds"].as_f64().unwrap()<0.3);
            thread::sleep(Duration::from_millis(550));assert_eq!(fs::read_to_string(t.0.join("work/selected.txt")).unwrap(),"early");
            assert_eq!(fs::read_to_string(t.0.join("frozen")).unwrap(),"early");assert_eq!(mock.posts().len(),1);
            recover(&model(),&t.0,&mock.endpoint,"offline-key",Duration::from_secs(1)).unwrap();
            let a=account(&model(),&t.0);
            if slow_stream {assert!(a["actual_charge_usd"].is_null());assert_eq!(a["complete"],false);}
            else {assert_eq!(a["actual_charge_usd"],"0.01");}
        }
    }
    #[test]
    fn shell_namespace_blocks_network_host_state_and_outside_writes() {
        let t=Temp::new();let server=std::net::TcpListener::bind("127.0.0.1:0").unwrap();let port=server.local_addr().unwrap().port();
        let script=format!("test ! -e /home/ubuntu; test ! -e /run; test ! -e /proc/1/environ-not-real; ! touch /etc/vliw-must-not-write; python3 -c 'import socket; s=socket.socket(); s.settimeout(0.2); assert s.connect_ex((\"127.0.0.1\", {port})) != 0'; printf ok > writable");
        let execution=adapters::bounded(shell_command(&model(),&t.0.join("work"),&script).unwrap(),Duration::from_secs(2),&t.0,"sandbox",None).unwrap();
        assert_eq!(execution["exit_code"],0);assert_eq!(fs::read_to_string(t.0.join("work/writable")).unwrap(),"ok");
        server.set_nonblocking(true).unwrap();assert!(server.accept().is_err());
    }
    #[test]
    fn canonical_enrichment_is_not_a_conflict_but_changed_charges_are() {
        for changed in [false,true] {
            let t=Temp::new();let r=receipt("a","stop","0.01");let mut canonical=r.clone();canonical["routing"]=json!({"offers":1});canonical["charge"]["total_usd"]=json!(0.01);
            if changed {canonical["charge"]["total_usd"]=json!("0.02");}
            save(&t.0.join("liquid/ledger.json"),&json!({"closed":false,"requests":[{"job_id":"a","receipt":r,"reserved_cap_usd":"0.10","response_complete":true}]})).unwrap();
            let mock=Mock::new(vec![],vec![canonical],Duration::ZERO);recover(&model(),&t.0,&mock.endpoint,"offline-key",Duration::from_secs(1)).unwrap();
            let a=account(&model(),&t.0);assert_eq!(a["complete"],!changed);assert_eq!(a["settings_valid"],!changed);
            if changed {assert!(a["actual_charge_usd"].is_null());}else{assert_eq!(money(&a["actual_charge_usd"]).unwrap(),money(&json!("0.01")).unwrap());}
        }
    }
    #[test]
    fn interrupted_stream_keeps_the_delivered_prefix_on_disk() {
        struct Broken(bool);
        impl Read for Broken {
            fn read(&mut self, b:&mut[u8])->std::io::Result<usize> {
                if self.0 { return Err(std::io::Error::new(std::io::ErrorKind::ConnectionReset,"offline interruption")); }
                self.0=true;let prefix=b"data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning\":\"prefix\"},\"finish_reason\":null}]}\n\n";
                b[..prefix.len()].copy_from_slice(prefix);Ok(prefix.len())
            }
        }
        let t=Temp::new();let path=t.0.join("prefix.sse");let file=fs::File::create(&path).unwrap();
        let mut stream=ChatStream {capture:Some(file),..ChatStream::default()};
        assert!(stream.read(Broken(false),epoch_ns()+1_000_000_000,65536).is_err());
        assert_eq!(fs::read(&path).unwrap(),stream.bytes);assert_eq!(stream.reasoning,"prefix");assert!(!stream.done);
    }
    #[test]
    fn real_vliw_checker_and_judge_accept_an_offline_tool_selected_artifact() {
        let t=Temp::new();let ch:Challenge=load(Path::new(concat!(env!("CARGO_MANIFEST_DIR"),"/challenges/vliw.json"))).unwrap();
        let work=t.0.join("work");materialize(&work,&ch.public_files).unwrap();let base=fs::read(work.join(&ch.candidate)).unwrap();
        fs::write(work.join(&ch.submission),&base).unwrap();let mut selected=ch.initial_receipt.clone();selected["sha256"]=json!(hash(&base));selected["promoted_at_unix_ns"]=json!(epoch_ns().to_string());save(&work.join(&ch.receipt),&selected).unwrap();
        let q=request(&t.0,60);save(&work.join("window.json"),&json!({"seconds":60,"started_unix_ns":q["started_unix_ns"]})).unwrap();
        let r=receipt("a","tool_calls","0.01");let done=receipt("b","stop","0.01");
        let script="printf '\n# offline adapter verification\n' >> perf_takehome.py; python3 dev_check.py";
        let mock=Mock::new(vec![("a".into(),wire(vec![tool(script)],"tool_calls",&r,true)),("b".into(),wire(vec![json!({"content":"checked"})],"stop",&done,true))],vec![r,done],Duration::ZERO);
        chat_loop(&model(),&q,&t.0,&mock.endpoint,"offline-key").unwrap();
        let artifact=fs::read(work.join(&ch.submission)).unwrap();assert_ne!(hash(&artifact),hash(&base));
        let selected:Value=load(&work.join(&ch.receipt)).unwrap();assert_eq!(selected["sha256"],hash(&artifact));
        assert!(within_allowance(std::str::from_utf8(&base).unwrap(),std::str::from_utf8(&artifact).unwrap(),500));source_limits(&work,&ch,0).unwrap();
        let judge=t.0.join("judge");materialize(&judge,&ch.judge_files).unwrap();let stage=t.0.join("stage");
        let grading=grade(&ch,&judge,&stage,&artifact).unwrap();assert_eq!(grading["correct"],true,"{grading}");
        let points=grading["score"].as_f64().unwrap();assert!(points>100000.0); // Baseline, never claimed as an optimization.
    }
}
