//! Read-only receipt audit. Structural and content checks do not establish
//! protocol conformance without independent execution and provider evidence.
use super::*;
use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::Deserializer;
use std::{cmp::Ordering, fmt, io::Read};

const SCHEMA: &[u8] = include_bytes!("../schemas/solo-receipt-v1.schema.json");
const MAX_EVIDENCE: u64 = 64 * 1024 * 1024;

struct Strict(Value);
impl<'de> Deserialize<'de> for Strict {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Strict;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("JSON without duplicate keys")
            }
            fn visit_bool<E: de::Error>(self, v: bool) -> std::result::Result<Strict, E> {
                Ok(Strict(json!(v)))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> std::result::Result<Strict, E> {
                Ok(Strict(json!(v)))
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> std::result::Result<Strict, E> {
                Ok(Strict(json!(v)))
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> std::result::Result<Strict, E> {
                Ok(Strict(json!(v)))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<Strict, E> {
                Ok(Strict(json!(v)))
            }
            fn visit_string<E: de::Error>(self, v: String) -> std::result::Result<Strict, E> {
                Ok(Strict(json!(v)))
            }
            fn visit_none<E: de::Error>(self) -> std::result::Result<Strict, E> {
                Ok(Strict(Value::Null))
            }
            fn visit_unit<E: de::Error>(self) -> std::result::Result<Strict, E> {
                Ok(Strict(Value::Null))
            }
            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut a: A,
            ) -> std::result::Result<Strict, A::Error> {
                let mut v = vec![];
                while let Some(x) = a.next_element::<Strict>()? {
                    v.push(x.0);
                }
                Ok(Strict(Value::Array(v)))
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut a: A,
            ) -> std::result::Result<Strict, A::Error> {
                let mut v = serde_json::Map::new();
                while let Some((k, x)) = a.next_entry::<String, Strict>()? {
                    if v.insert(k.clone(), x.0).is_some() {
                        return Err(de::Error::custom(format!("duplicate key: {k}")));
                    }
                }
                Ok(Strict(Value::Object(v)))
            }
        }
        d.deserialize_any(V)
    }
}

// Exact ordering of arbitrary-length non-negative JSON decimal strings.
fn decimal_parts(s: &str) -> Result<(&str, &str)> {
    require(!s.is_empty() && s.len() <= 256, "invalid decimal length")?;
    let mut pieces = s.split('.');
    let integer = pieces.next().unwrap();
    let fraction = pieces.next().unwrap_or("");
    require(
        !integer.is_empty()
            && integer.bytes().all(|c| c.is_ascii_digit())
            && (integer == "0" || !integer.starts_with('0'))
            && fraction.bytes().all(|c| c.is_ascii_digit())
            && pieces.next().is_none()
            && (!s.contains('.') || !fraction.is_empty()),
        "invalid decimal",
    )?;
    Ok((integer, fraction.trim_end_matches('0')))
}
fn decimal_cmp(a: &str, b: &str) -> Result<Ordering> {
    let (ai, af) = decimal_parts(a)?;
    let (bi, bf) = decimal_parts(b)?;
    let integer = ai.len().cmp(&bi.len()).then_with(|| ai.cmp(bi));
    if integer != Ordering::Equal {
        return Ok(integer);
    }
    let n = af.len().max(bf.len());
    Ok(af
        .bytes()
        .chain(std::iter::repeat(b'0'))
        .take(n)
        .cmp(bf.bytes().chain(std::iter::repeat(b'0')).take(n)))
}

fn decimal_mean(a: &str, b: &str) -> Result<String> {
    let (ai, af) = decimal_parts(a)?;
    let (bi, bf) = decimal_parts(b)?;
    let mut scale = af.len().max(bf.len());
    let digits = |integer: &str, fraction: &str| {
        let mut s = format!("{integer}{fraction}");
        s.extend(std::iter::repeat('0').take(scale - fraction.len()));
        s.bytes().rev().map(|v| v - b'0').collect::<Vec<_>>()
    };
    let a = digits(ai, af);
    let b = digits(bi, bf);
    let mut sum = Vec::new();
    let mut carry = 0u8;
    for index in 0..a.len().max(b.len()) {
        let v = a.get(index).copied().unwrap_or(0) + b.get(index).copied().unwrap_or(0) + carry;
        sum.push(v % 10);
        carry = v / 10;
    }
    if carry > 0 {
        sum.push(carry);
    }
    let mut quotient = Vec::new();
    let mut remainder = 0u8;
    for digit in sum.into_iter().rev() {
        let n = remainder * 10 + digit;
        quotient.push(n / 2);
        remainder = n % 2;
    }
    if remainder != 0 {
        quotient.push(5);
        scale += 1;
    }
    while quotient.len() > scale + 1 && quotient.first() == Some(&0) {
        quotient.remove(0);
    }
    while quotient.len() <= scale {
        quotient.insert(0, 0);
    }
    let mut out = String::new();
    for (i, digit) in quotient.iter().enumerate() {
        if scale > 0 && i == quotient.len() - scale {
            out.push('.');
        }
        out.push((b'0' + digit) as char);
    }
    if out.contains('.') {
        while out.ends_with('0') {
            out.pop();
        }
        if out.ends_with('.') {
            out.pop();
        }
    }
    Ok(out)
}

fn median_cost_bounds(costs: &[Value]) -> Result<(Option<String>, Option<String>)> {
    if costs.is_empty() || costs.iter().any(|c| c["status"] == "unknown") {
        return Ok((None, None));
    }
    let mut lower: Vec<String> = costs
        .iter()
        .map(|c| c["lower_usd"].as_str().unwrap_or("").to_owned())
        .collect();
    let mut upper: Vec<Option<String>> = costs
        .iter()
        .map(|c| c["upper_usd"].as_str().map(str::to_owned))
        .collect();
    for value in &lower {
        decimal_parts(value)?;
    }
    for value in upper.iter().flatten() {
        decimal_parts(value)?;
    }
    lower.sort_by(|a, b| decimal_cmp(a, b).expect("validated decimal"));
    upper.sort_by(|a, b| match (a, b) {
        (Some(a), Some(b)) => decimal_cmp(a, b).expect("validated decimal"),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    });
    let mid = lower.len() / 2;
    if lower.len() % 2 == 1 {
        return Ok((Some(lower[mid].clone()), upper[mid].clone()));
    }
    let lower_median = decimal_mean(&lower[mid - 1], &lower[mid])?;
    let upper_median = upper[mid - 1]
        .as_ref()
        .zip(upper[mid].as_ref())
        .map(|(a, b)| decimal_mean(a, b))
        .transpose()?;
    Ok((Some(lower_median), upper_median))
}

fn time_key(s: &str) -> Result<(u32, u32, u32, u32, u32, u32, u32)> {
    require(
        s.is_ascii() && s.ends_with('Z') && s.len() >= 20 && s.len() <= 30,
        "invalid UTC timestamp",
    )?;
    let b = s.as_bytes();
    require(
        b[4] == b'-' && b[7] == b'-' && b[10] == b'T' && b[13] == b':' && b[16] == b':',
        "invalid timestamp syntax",
    )?;
    let n = |range: std::ops::Range<usize>| -> Result<u32> {
        Ok(s.get(range).ok_or("bad timestamp")?.parse::<u32>()?)
    };
    let (y, m, d, h, min, sec) = (
        n(0..4)?,
        n(5..7)?,
        n(8..10)?,
        n(11..13)?,
        n(14..16)?,
        n(17..19)?,
    );
    let max_day = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) => 29,
        2 => 28,
        _ => 0,
    };
    require(
        y > 0 && d > 0 && d <= max_day && h < 24 && min < 60 && sec < 60,
        "invalid timestamp calendar",
    )?;
    let fraction = &s[19..s.len() - 1];
    let ns = if fraction.is_empty() {
        0
    } else {
        require(
            fraction.starts_with('.')
                && fraction.len() >= 2
                && fraction.len() <= 10
                && fraction[1..].bytes().all(|c| c.is_ascii_digit()),
            "invalid timestamp fraction",
        )?;
        fraction[1..].parse::<u32>()? * 10u32.pow((10 - fraction.len()) as u32)
    };
    Ok((y, m, d, h, min, sec, ns))
}

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Result<Self> {
        let p = std::env::temp_dir().join(format!(
            "vliw-receipt-check-{}-{}",
            std::process::id(),
            epoch_ns()
        ));
        fs::create_dir(&p)?;
        Ok(Self(p))
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(super) fn read_evidence(root: &Path, locator: &str, remaining: u64) -> Result<Vec<u8>> {
    use std::os::unix::{
        ffi::OsStrExt,
        fs::OpenOptionsExt,
        io::{AsRawFd, FromRawFd},
    };
    require(safe(locator), "unsafe evidence locator")?;
    // Pin every parent directory by descriptor; checking path components and
    // reopening the path would allow a concurrent symlink swap between checks.
    let mut parent = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(root)?;
    let components: Vec<_> = Path::new(locator).components().collect();
    for (index, component) in components.iter().enumerate() {
        let name = std::ffi::CString::new(component.as_os_str().as_bytes())?;
        let flags = libc::O_RDONLY
            | libc::O_NOFOLLOW
            | libc::O_CLOEXEC
            | libc::O_NONBLOCK
            | if index + 1 < components.len() {
                libc::O_DIRECTORY
            } else {
                0
            };
        let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        parent = unsafe { fs::File::from_raw_fd(fd) };
    }
    let file = parent;
    let meta = file.metadata()?;
    let limit = MAX_EVIDENCE.min(remaining);
    require(
        meta.is_file() && meta.len() <= limit,
        "invalid or oversized evidence",
    )?;
    let mut data = Vec::new();
    file.take(limit + 1).read_to_end(&mut data)?;
    require(data.len() as u64 <= limit, "evidence exceeds size limit")?;
    Ok(data)
}

pub(super) fn strict_json(bytes: &[u8]) -> Result<Value> {
    let mut decoder = serde_json::Deserializer::from_slice(bytes);
    Strict::deserialize(&mut decoder)?;
    decoder.end()?;
    // The duplicate-key visitor sees arbitrary-precision numbers as maps.
    // Decode the validated bytes into Value to retain their numeric type.
    Ok(serde_json::from_slice(bytes)?)
}

fn audit(receipt: &Value, root: &Path, trusted_plan: &str, total_bytes: &mut u64) -> Result<Value> {
    require(
        trusted_plan.len() == 64
            && trusted_plan
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)),
        "invalid external plan trust anchor",
    )?;
    require(
        receipt["inputs"]["plan_sha256"] == trusted_plan,
        "receipt does not match external plan trust anchor",
    )?;
    let identity = &receipt["identity"];
    let revision = identity["revision"]
        .as_u64()
        .ok_or("missing receipt revision")?;
    require(
        (revision == 1 && identity["supersedes_sha256"].is_null())
            || (revision > 1 && identity["supersedes_sha256"].is_string()),
        "invalid receipt revision link",
    )?;
    require(
        identity["replacement_of"].is_null()
            || identity["replacement_of"] != identity["attempt_id"],
        "attempt cannot replace itself",
    )?;
    let accounting = &receipt["accounting"];
    let status = accounting["status"]
        .as_str()
        .ok_or("missing accounting status")?;
    let lo = accounting["lower_usd"].as_str();
    let hi = accounting["upper_usd"].as_str();
    if let Some(v) = lo {
        decimal_parts(v)?;
    }
    if let Some(v) = hi {
        decimal_parts(v)?;
    }
    if let Some(v) = accounting["billed_usd"].as_str() {
        decimal_parts(v)?;
    }
    match status {
        "exact_equivalent" => require(
            lo.zip(hi)
                .map(|(a, b)| decimal_cmp(a, b).map(|x| x == Ordering::Equal))
                .transpose()?
                .unwrap_or(false),
            "exact cost requires equal bounds",
        )?,
        "bounded_equivalent" => {
            require(lo.is_some(), "bounded cost requires a lower bound")?;
            if let (Some(a), Some(b)) = (lo, hi) {
                require(
                    decimal_cmp(a, b)? != Ordering::Greater,
                    "cost bounds reversed",
                )?;
            }
        }
        "unknown" => require(
            lo.is_none() && hi.is_none(),
            "unknown cost cannot have bounds",
        )?,
        _ => return Err("unknown accounting status".into()),
    }
    let execution = &receipt["execution"];
    let mut dates = Vec::new();
    for key in ["started_at", "checkpoint_at", "cutoff_at"] {
        dates.push(execution[key].as_str().map(time_key).transpose()?);
    }
    if let (Some(start), Some(checkpoint), Some(cutoff)) = (dates[0], dates[1], dates[2]) {
        require(
            start <= checkpoint && checkpoint <= cutoff,
            "checkpoint timestamps out of order",
        )?;
    }
    let grade = &receipt["grading"];
    let verdict = &receipt["verdict"];
    if grade["status"] == "verified" {
        require(
            grade["cases_total"] == 17
                && grade["cases_passed"] == 17
                && grade["worst_cycles"].as_u64().is_some_and(|x| x > 0),
            "verified score requires all 17 cases",
        )?;
    } else {
        require(
            grade["worst_cycles"].is_null(),
            "unverified or incorrect score cannot have a verified cycle count",
        )?;
    }
    if verdict["protocol_status"] == "verified" {
        require(
            execution["root_sessions"] == 1
                && execution["delegations"] == 0
                && execution["cutoff_overshoot_ms"]
                    .as_u64()
                    .is_some_and(|x| x <= 100)
                && dates.iter().all(Option::is_some)
                && execution["selected_source_sha256"].is_string()
                && (execution["state"] == "completed" || execution["state"] == "deadline"),
            "contradictory verified protocol claim",
        )?;
    }
    let comparison = verdict["comparison_status"].as_str().unwrap_or("");
    if comparison == "controlled_eligible" || comparison == "system_eligible" {
        require(
            grade["status"] == "verified" && verdict["protocol_status"] == "verified",
            "ineligible score or protocol",
        )?;
    }
    if comparison == "controlled_eligible" {
        require(
            receipt["inputs"]["environment_sha256"].is_string()
                && receipt["model"]["effective_context_sha256"].is_string()
                && receipt["model"]["provider"].is_string()
                && receipt["model"]["served_model"].is_string()
                && receipt["model"]["served_revision"].is_string(),
            "controlled identity or environment unavailable",
        )?;
    }
    let mut checked = BTreeSet::new();
    let mut missing = 0usize;
    let mut plan_checked = false;
    let evidence = receipt["evidence"]
        .as_array()
        .ok_or("invalid evidence list")?;
    require(evidence.len() <= 256, "too many evidence entries")?;
    for item in evidence {
        let digest = item["sha256"].as_str().ok_or("missing evidence hash")?;
        if item["access"] == "unavailable" || item["locator"].is_null() {
            missing += 1;
            continue;
        }
        let locator = item["locator"].as_str().ok_or("invalid evidence locator")?;
        require(safe(locator), "unsafe evidence locator")?;
        match read_evidence(
            root,
            locator,
            (256 * 1024 * 1024u64).saturating_sub(*total_bytes),
        ) {
            Ok(bytes) => {
                *total_bytes = total_bytes
                    .checked_add(bytes.len() as u64)
                    .ok_or("evidence size overflow")?;
                require(
                    *total_bytes <= 256 * 1024 * 1024,
                    "cumulative evidence limit exceeded",
                )?;
                require(hash(&bytes) == digest, "evidence hash mismatch")?;
                if item["kind"] == "plan" && digest == trusted_plan {
                    plan_checked = true;
                }
                checked.insert(digest.to_owned());
            }
            Err(e)
                if item["access"] == "restricted"
                    && e.downcast_ref::<std::io::Error>().is_some_and(|io| {
                        [
                            std::io::ErrorKind::NotFound,
                            std::io::ErrorKind::PermissionDenied,
                        ]
                        .contains(&io.kind())
                    }) =>
            {
                missing += 1;
            }
            Err(e) => return Err(e),
        }
    }
    let fields = [
        (&receipt["inputs"], "challenge_sha256"),
        (&receipt["inputs"], "judge_sha256"),
        (&receipt["inputs"], "prompt_sha256"),
        (&receipt["inputs"], "environment_sha256"),
        (&receipt["inputs"], "tool_policy_sha256"),
        (&receipt["model"], "adapter_sha256"),
        (&receipt["model"], "harness_sha256"),
        (&receipt["model"], "effective_context_sha256"),
        (&receipt["execution"], "selected_source_sha256"),
        (&receipt["grading"], "program_sha256"),
        (&receipt["grading"], "score_evidence_sha256"),
        (&receipt["accounting"], "rate_snapshot_sha256"),
        (&receipt["accounting"], "usage_evidence_sha256"),
    ];
    let absent = fields
        .iter()
        .filter(|(obj, k)| obj[*k].as_str().is_some_and(|v| !checked.contains(v)))
        .count();
    // A hash check is not evidence that a sandbox, independent judge or provider
    // actually honored the protocol; no receipt can self-certify those claims.
    Ok(
        json!({"audit_status":"inconclusive","protocol_status":"unverified","comparison_status":"ineligible",
        "external_plan_evidence_checked":plan_checked,"evidence_hashes_checked":checked.len(),"unavailable_evidence":missing,"referenced_hashes_unverified":absent,
        "reason":"Receipt semantics and accessible hashes checked; independent grading, execution provenance and provider qualification have not been established."}),
    )
}

fn validated_receipt(receipt_path: &Path) -> Result<(Value, Vec<u8>)> {
    let bytes = plain_bytes(receipt_path)?;
    let mut decoder = serde_json::Deserializer::from_slice(&bytes);
    let receipt = Strict::deserialize(&mut decoder)?.0;
    decoder.end()?;
    let tmp = Scratch::new()?;
    fs::write(tmp.0.join("schema.json"), SCHEMA)?;
    fs::write(tmp.0.join("receipt.json"), &bytes)?;
    let mut cmd = Command::new("/usr/bin/jsonschema");
    cmd.arg("-V")
        .arg("Draft202012Validator")
        .arg("-i")
        .arg(tmp.0.join("receipt.json"))
        .arg(tmp.0.join("schema.json"));
    let result = adapters::bounded(cmd, Duration::from_secs(30), &tmp.0, "schema", None)?;
    require(
        result["exit_code"] == 0 && result["stop"] == "completed",
        "receipt failed schema validation or schema validator unavailable",
    )?;
    Ok((receipt, bytes))
}

pub fn verify(receipt_path: &Path, root: &Path, trusted_plan: &str) -> Result<()> {
    let (receipt, _) = validated_receipt(receipt_path)?;
    let result = audit(&receipt, root, trusted_plan, &mut 0)?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Err("receipt remains inconclusive; protocol conformance is not verified".into())
}

type AttemptVersions = BTreeMap<String, BTreeMap<u64, (Value, Vec<u8>)>>;

fn coverage(plan: &Plan, attempts: &AttemptVersions) -> Result<Value> {
    require(
        plan.cells.iter().all(|cell| cell.workers == 0),
        "campaign is not solo",
    )?;
    require(
        serde_json::to_value(&plan.cells)?
            == serde_json::to_value(cells(&plan.config, &plan.preset))?,
        "planned cells do not match the frozen configuration",
    )?;
    let planned: BTreeMap<_, _> = plan.cells.iter().map(|c| (c.id.as_str(), c)).collect();
    require(
        planned.len() == plan.cells.len(),
        "duplicate planned attempt",
    )?;
    let mut rows = Vec::new();
    let mut unavailable = 0usize;
    let mut unavailable_with_receipt = 0usize;
    let mut unavailable_without_native = 0usize;
    let mut missing = 0usize;
    let mut present = 0usize;
    for cell in &plan.cells {
        let receipt = attempts
            .get(&cell.id)
            .map(|v| &v.last_key_value().unwrap().1 .0);
        let state = if cell.unavailable.is_some() {
            unavailable += 1;
            if cell.effort.is_none() {
                require(
                    receipt.is_none(),
                    "unsupported attempt has a fabricated native effort",
                )?;
                unavailable_without_native += 1;
                "unavailable_no_native_effort"
            } else if let Some(receipt) = receipt {
                let model = &plan.config.models[cell.model_index];
                let group = format!("m{}-{}-w{}", cell.model_index, cell.tier, cell.workers);
                require(
                    receipt["identity"]["cell_id"] == group
                        && receipt["identity"]["replacement_of"].is_null()
                        && receipt["model"]["requested"] == model.id
                        && receipt["model"]["native_effort"] == cell.effort.as_deref().unwrap()
                        && receipt["execution"]["state"] == "unavailable"
                        && receipt["execution"]["selected_source_sha256"].is_null()
                        && receipt["execution"]["root_sessions"].is_null()
                        && receipt["execution"]["delegations"].is_null()
                        && receipt["grading"]["status"] == "unavailable",
                    "unavailable receipt contradicts its planned state",
                )?;
                unavailable_with_receipt += 1;
                "unavailable_receipt_present"
            } else {
                missing += 1;
                "unavailable_receipt_missing"
            }
        } else if let Some(receipt) = receipt {
            let model = &plan.config.models[cell.model_index];
            let group = format!("m{}-{}-w{}", cell.model_index, cell.tier, cell.workers);
            require(
                receipt["identity"]["cell_id"] == group
                    && receipt["identity"]["replacement_of"].is_null()
                    && receipt["model"]["requested"] == model.id
                    && receipt["model"]["native_effort"] == cell.effort.as_deref().unwrap_or(""),
                "receipt does not match its planned attempt",
            )?;
            present += 1;
            "receipt_present_unverified"
        } else {
            missing += 1;
            "receipt_missing"
        };
        rows.push(json!({"attempt_id":cell.id,"state":state,"reason":cell.unavailable}));
    }
    let mut replacements = 0usize;
    for (id, versions) in attempts {
        if planned.contains_key(id.as_str()) {
            continue;
        }
        let receipt = &versions.last_key_value().unwrap().1 .0;
        require(
            receipt["identity"]["replacement_of"].is_string(),
            "unplanned attempt is not a linked replacement",
        )?;
        replacements += 1;
    }
    Ok(
        json!({"planned":plan.cells.len(),"receipt_present_unverified":present,"receipt_missing":missing,"unavailable":unavailable,
        "unavailable_with_receipt":unavailable_with_receipt,"unavailable_without_native_effort":unavailable_without_native,
        "replacement_attempts":replacements,"attempts":rows,"complete_receipts":missing == 0 && unavailable_without_native == 0}),
    )
}

fn chain(receipts: Vec<(Value, Vec<u8>)>, plan: Option<&Plan>) -> Result<Value> {
    let mut attempts: AttemptVersions = BTreeMap::new();
    let mut campaign: Option<String> = None;
    for (receipt, bytes) in receipts {
        let id = &receipt["identity"];
        let campaign_id = id["campaign_id"].as_str().ok_or("missing campaign id")?;
        if let Some(existing) = &campaign {
            require(existing == campaign_id, "mixed campaigns")?;
        } else {
            campaign = Some(campaign_id.to_owned());
        }
        let attempt = id["attempt_id"]
            .as_str()
            .ok_or("missing attempt id")?
            .to_owned();
        let revision = id["revision"].as_u64().ok_or("invalid receipt revision")?;
        let versions = attempts.entry(attempt).or_default();
        if let Some((_, previous)) = versions.get(&revision) {
            require(
                previous == &bytes,
                "duplicate receipt key has conflicting bytes",
            )?;
        } else {
            versions.insert(revision, (receipt, bytes));
        }
    }
    require(
        !attempts.is_empty() || plan.is_some(),
        "empty receipt chain",
    )?;
    for (attempt_id, versions) in &attempts {
        let mut previous: Option<(&Value, &Vec<u8>)> = None;
        for (index, (revision, (receipt, bytes))) in versions.iter().enumerate() {
            require(
                *revision == index as u64 + 1,
                "missing or out-of-order receipt revision",
            )?;
            if let Some((old, old_bytes)) = previous {
                require(
                    receipt["identity"]["supersedes_sha256"] == hash(old_bytes),
                    "broken or forked receipt revision",
                )?;
                require(
                    receipt["identity"]["cell_id"] == old["identity"]["cell_id"]
                        && receipt["identity"]["replacement_of"]
                            == old["identity"]["replacement_of"],
                    "receipt identity changed across revisions",
                )?;
                for (section, fields) in [
                    (
                        "inputs",
                        &[
                            "plan_sha256",
                            "challenge_id",
                            "challenge_version",
                            "challenge_sha256",
                            "judge_version",
                            "judge_sha256",
                            "prompt_sha256",
                            "environment_sha256",
                            "tool_policy_sha256",
                        ][..],
                    ),
                    (
                        "model",
                        &[
                            "requested",
                            "provider",
                            "served_model",
                            "served_revision",
                            "service_tier",
                            "precision",
                            "native_effort",
                            "adapter",
                            "adapter_sha256",
                            "harness_sha256",
                            "effective_context_sha256",
                        ][..],
                    ),
                    (
                        "execution",
                        &[
                            "started_at",
                            "cutoff_at",
                            "budget_seconds",
                            "checkpoint_at",
                            "selected_source_sha256",
                        ][..],
                    ),
                ] {
                    for field in fields {
                        if !old[section][*field].is_null() {
                            require(
                                receipt[section][*field] == old[section][*field],
                                "frozen receipt fact changed across revisions",
                            )?;
                        }
                    }
                }
                if !old["execution"]["selected_source_sha256"].is_null() {
                    require(
                        receipt["execution"]["selected_source_sha256"]
                            == old["execution"]["selected_source_sha256"],
                        "frozen source changed across revisions",
                    )?;
                }
                if old["grading"]["status"] != "unavailable" {
                    require(
                        receipt["grading"] == old["grading"],
                        "final grade changed across revisions",
                    )?;
                }
            } else {
                require(
                    receipt["identity"]["supersedes_sha256"].is_null(),
                    "first revision has a predecessor",
                )?;
            }
            previous = Some((receipt, bytes));
        }
        let current = &versions.last_key_value().unwrap().1 .0;
        let mut target = current["identity"]["replacement_of"].as_str();
        let mut child_start = current["execution"]["started_at"]
            .as_str()
            .map(time_key)
            .transpose()?;
        let mut seen = BTreeSet::from([attempt_id.as_str()]);
        while let Some(id) = target {
            require(seen.insert(id), "replacement cycle")?;
            let parent = &attempts
                .get(id)
                .ok_or("replacement target is missing")?
                .last_key_value()
                .unwrap()
                .1
                 .0;
            require(
                parent["identity"]["cell_id"] == current["identity"]["cell_id"],
                "replacement target is in a different cell",
            )?;
            require(
                parent["model"]["requested"] == current["model"]["requested"]
                    && parent["model"]["native_effort"] == current["model"]["native_effort"],
                "replacement model or effort differs",
            )?;
            let parent_start = parent["execution"]["started_at"]
                .as_str()
                .map(time_key)
                .transpose()?;
            if let (Some(parent_time), Some(child_time)) = (parent_start, child_start) {
                require(
                    parent_time < child_time,
                    "replacement target did not start earlier",
                )?;
            }
            child_start = parent_start;
            target = parent["identity"]["replacement_of"].as_str();
        }
    }
    let mut groups: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for versions in attempts.values() {
        let current = &versions.last_key_value().unwrap().1 .0;
        if current["grading"]["status"] == "verified" {
            let cell = current["identity"]["cell_id"]
                .as_str()
                .ok_or("missing cell id")?;
            groups
                .entry(cell.into())
                .or_default()
                .push(current["accounting"].clone());
        }
    }
    let mut cost_groups = Vec::new();
    for (cell, costs) in groups {
        let (lower, upper) = median_cost_bounds(&costs)?;
        cost_groups.push(json!({"cell_id":cell,"claimed_score_attempts":costs.len(),"median_cost_lower_usd":lower,
            "median_cost_upper_usd":upper,"unknown_costs":costs.iter().filter(|c| c["status"]=="unknown").count(),"independently_verified":false}));
    }
    let coverage = plan.map(|p| coverage(p, &attempts)).transpose()?;
    Ok(
        json!({"audit_status":"inconclusive","protocol_status":"unverified","attempts":attempts.len(),"plan_coverage":coverage,"provisional_cost_groups":cost_groups,
        "reason":"Receipt links and plan coverage checked; grading, execution, replacement policy and provider qualification remain unverified."}),
    )
}

pub(super) fn anchored_plan(root: &Path, trusted_plan: &str) -> Result<(Plan, u64)> {
    require(
        trusted_plan.len() == 64
            && trusted_plan
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)),
        "invalid external plan trust anchor",
    )?;
    let plan_bytes = read_evidence(root, "plan.json", 256 * 1024 * 1024)?;
    require(
        hash(&plan_bytes) == trusted_plan,
        "campaign plan does not match external trust anchor",
    )?;
    let mut decoder = serde_json::Deserializer::from_slice(&plan_bytes);
    let plan: Plan = serde_json::from_value(Strict::deserialize(&mut decoder)?.0)?;
    decoder.end()?;
    require(
        plan.schema_version == 1,
        "unsupported campaign plan version",
    )?;
    validate(&plan.config, &plan.challenge, &plan.preset)?;
    Ok((plan, plan_bytes.len() as u64))
}

fn load_receipts(
    dir: &Path,
    root: &Path,
    trusted_plan: &str,
    total_bytes: &mut u64,
) -> Result<Vec<(Value, Vec<u8>)>> {
    let mut paths = Vec::new();
    let mut visited = 0usize;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        visited += 1;
        require(visited <= 128, "receipt directory exceeds 128 entries")?;
        require(
            entry.file_type()?.is_file(),
            "receipt directory contains a non-file",
        )?;
        if entry.path().extension().is_some_and(|s| s == "json") {
            paths.push(entry.path());
        }
        require(paths.len() <= 64, "receipt chain exceeds 64 records")?;
    }
    paths.sort();
    let mut receipts = Vec::new();
    for path in paths {
        let (receipt, bytes) = validated_receipt(&path)?;
        audit(&receipt, root, trusted_plan, total_bytes)?;
        receipts.push((receipt, bytes));
    }
    Ok(receipts)
}

pub(super) fn chain_report(dir: &Path, root: &Path, trusted_plan: &str) -> Result<Value> {
    let (plan, mut total_bytes) = anchored_plan(root, trusted_plan)?;
    let receipts = load_receipts(dir, root, trusted_plan, &mut total_bytes)?;
    assemble_chain_report(&plan, &receipts, root, &mut total_bytes)
}

fn assemble_chain_report(
    plan: &Plan,
    receipts: &[(Value, Vec<u8>)],
    root: &Path,
    total_bytes: &mut u64,
) -> Result<Value> {
    let mut report = chain(receipts.to_vec(), Some(plan))?;
    let mut latest: BTreeMap<String, &Value> = BTreeMap::new();
    for (receipt, _) in receipts {
        let id = receipt["identity"]["attempt_id"]
            .as_str()
            .ok_or("missing attempt id")?;
        if latest.get(id).map_or(true, |old| {
            old["identity"]["revision"].as_u64() < receipt["identity"]["revision"].as_u64()
        }) {
            latest.insert(id.to_owned(), receipt);
        }
    }
    let mut costs = Vec::new();
    let mut calculated_costs = Vec::new();
    for (id, receipt) in latest {
        let computed = reconcile_accounting(receipt, root, plan, total_bytes)?;
        calculated_costs.push(computed.clone());
        costs.push(json!({"attempt_id":id,"cell_id":receipt["identity"]["cell_id"],"replacement_of":receipt["identity"]["replacement_of"],
            "execution_state":receipt["execution"]["state"],"claimed_cycles":receipt["grading"]["worst_cycles"],"score_independently_verified":false,"recomputed":computed}));
    }
    report["recomputed_accounting"] = json!(costs);
    report["recomputed_campaign_cost"] = cost_reconcile::campaign_total(
        &calculated_costs,
        report["plan_coverage"]["complete_receipts"] != true,
    )?;
    report["chart"] = json!([]);
    report["publication_eligible"] = json!(false);
    Ok(report)
}

pub fn verify_chain(dir: &Path, root: &Path, trusted_plan: &str) -> Result<()> {
    let report = chain_report(dir, root, trusted_plan)?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Err("receipt chain remains inconclusive; protocol conformance is not verified".into())
}

pub fn verify_report(
    dir: &Path,
    root: &Path,
    trusted_plan: &str,
    report_path: &Path,
) -> Result<()> {
    let expected = chain_report(dir, root, trusted_plan)?;
    let supplied = strict_json(&plain_bytes(report_path)?)?;
    require(
        supplied == expected,
        "report or chart differs from recomputed receipt data",
    )?;
    println!(
        "{}",
        json!({"report_matches_receipts":true,"publication_eligible":false,"reason":"Receipt evidence and provider qualification remain incomplete."})
    );
    Err("report data matches; publication and protocol remain unverified".into())
}

fn descriptive_data(
    plan: &Plan,
    audit_report: &Value,
    scores: &BTreeMap<String, u64>,
) -> Result<Value> {
    let rows = audit_report["recomputed_accounting"]
        .as_array()
        .ok_or("missing attempt data")?;
    let mut cells: BTreeMap<String, Vec<&Cell>> = BTreeMap::new();
    for cell in &plan.cells {
        cells
            .entry(format!(
                "m{}-{}-w{}",
                cell.model_index, cell.tier, cell.workers
            ))
            .or_default()
            .push(cell);
    }
    let mut groups = Vec::new();
    let mut chart = Vec::new();
    for (group, planned) in cells {
        let mut actual_scores = Vec::new();
        let mut costs = Vec::new();
        let mut attempts = Vec::new();
        let replaced = rows
            .iter()
            .any(|row| row["cell_id"] == group && row["replacement_of"].is_string());
        for cell in &planned {
            let row = rows.iter().find(|row| row["attempt_id"] == cell.id);
            let score = scores.get(&cell.id).copied();
            if let Some(value) = score {
                actual_scores.push(value);
                let c = &row.ok_or("regraded score lacks attempt row")?["recomputed"];
                let status = match c["status"].as_str() {
                    Some("complete_recorded_usage") => "exact_equivalent",
                    Some("partial_recorded_usage") => "bounded_equivalent",
                    _ => "unknown",
                };
                costs.push(
                    json!({"status":status,"lower_usd":c["lower_usd"],"upper_usd":c["upper_usd"]}),
                );
            }
            attempts.push(json!({"attempt_id":cell.id,"state":row.map(|r| &r["execution_state"]),"artifact_cycles":score,
                "artifact_verified":score.is_some(),"protocol_status":"unverified"}));
        }
        actual_scores.sort_unstable();
        let score_median = if actual_scores.is_empty() || replaced {
            None
        } else {
            let n = actual_scores.len();
            if n % 2 == 1 {
                Some(actual_scores[n / 2].to_string())
            } else {
                Some(decimal_mean(
                    &actual_scores[n / 2 - 1].to_string(),
                    &actual_scores[n / 2].to_string(),
                )?)
            }
        };
        let (cost_lower, cost_upper) = if replaced {
            (None, None)
        } else {
            median_cost_bounds(&costs)?
        };
        let complete = actual_scores.len() == planned.len() && !replaced;
        let model = &plan.config.models[planned[0].model_index];
        if complete
            && costs.iter().all(|c| c["status"] == "exact_equivalent")
            && cost_lower.is_some()
        {
            chart.push(json!({"cell_id":group,"model":model.id,"tier":planned[0].tier,"median_artifact_cycles":score_median,
                "median_recorded_usage_cost_estimate_usd":cost_lower,"cost_evidence":"unverified_recorded_usage","selection_provenance":"unverified","protocol_status":"unverified"}));
        }
        groups.push(json!({"cell_id":group,"model":model.id,"tier":planned[0].tier,"planned":planned.len(),
            "regraded_artifacts":actual_scores.len(),"verified_protocol_attempts":0,"replacement_selection_unresolved":replaced,
            "median_artifact_cycles":score_median,"median_recorded_cost_lower_usd":cost_lower,"median_recorded_cost_upper_usd":cost_upper,
            "cost_evidence":"unverified_recorded_usage","attempts":attempts}));
    }
    Ok(
        json!({"format":"solo-vliw-descriptive-report/1","protocol_status":"unverified","publication_eligible":false,
        "chart_note":"Scores are independently regraded artifacts, but their attribution to the requested model and run is unverified. Cost points are estimates from unverified recorded usage, not bills.",
        "groups":groups,"chart":chart,"campaign":audit_report}),
    )
}

pub fn regrade_report(
    dir: &Path,
    root: &Path,
    trusted_plan: &str,
    output: &Path,
    expected: Option<&Path>,
) -> Result<()> {
    let (plan, mut used) = anchored_plan(root, trusted_plan)?;
    require(
        plan.cells.len() <= 24,
        "descriptive regrade limited to 24 planned attempts",
    )?;
    let receipts = load_receipts(dir, root, trusted_plan, &mut used)?;
    require(
        receipts.len() <= 48,
        "descriptive regrade limited to 48 receipt records",
    )?;
    let audit_report = assemble_chain_report(&plan, &receipts, root, &mut used)?;
    let source = fs::canonicalize(root)?;
    let receipt_dir = fs::canonicalize(dir)?;
    let parent = fs::canonicalize(output.parent().unwrap_or(Path::new(".")))?;
    let destination = parent.join(output.file_name().ok_or("invalid output directory")?);
    require(
        !destination.starts_with(&source)
            && !source.starts_with(&destination)
            && !destination.starts_with(&receipt_dir)
            && !receipt_dir.starts_with(&destination),
        "regrade output must be outside evidence and receipt directories",
    )?;
    fs::create_dir(output)?;
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(output, fs::Permissions::from_mode(0o700))?;
    }
    let mut latest: BTreeMap<String, &Value> = BTreeMap::new();
    for (receipt, _) in &receipts {
        let id = receipt["identity"]["attempt_id"]
            .as_str()
            .ok_or("missing attempt id")?;
        if latest.get(id).map_or(true, |old| {
            old["identity"]["revision"].as_u64() < receipt["identity"]["revision"].as_u64()
        }) {
            latest.insert(id.to_owned(), receipt);
        }
    }
    require(
        latest.len() <= 32,
        "descriptive regrade limited to 32 attempts including replacements",
    )?;
    let mut scores = BTreeMap::new();
    for (index, (id, receipt)) in latest.iter().enumerate() {
        if receipt["grading"]["status"] != "verified" {
            continue;
        }
        let grade = regrade_record(
            receipt,
            root,
            &plan,
            &mut used,
            &output.join(format!("attempt-{index}")),
        )?;
        scores.insert(
            id.clone(),
            grade["worst_cycles"]
                .as_u64()
                .ok_or("invalid independent grade")?,
        );
    }
    let report = descriptive_data(&plan, &audit_report, &scores)?;
    if let Some(expected) = expected {
        let supplied = strict_json(&plain_bytes(expected)?)?;
        require(
            supplied == report,
            "report or chart differs from independently regraded data",
        )?;
    }
    save(&output.join("report.json"), &report)?;
    println!(
        "{}",
        serde_json::to_string_pretty(
            &json!({"artifact_report_verified":true,"report_path":output.join("report.json"),"publication_eligible":false,"protocol_status":"unverified"})
        )?
    );
    Ok(())
}

pub fn verify_accounting(receipt_path: &Path, root: &Path, trusted_plan: &str) -> Result<()> {
    let (receipt, _) = validated_receipt(receipt_path)?;
    let (plan, mut used) = anchored_plan(root, trusted_plan)?;
    audit(&receipt, root, trusted_plan, &mut used)?;
    let result = reconcile_accounting(&receipt, root, &plan, &mut used)?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Err("cost arithmetic checked; usage, provider and rate provenance remain unverified".into())
}

fn evidence_by_kind(
    receipt: &Value,
    root: &Path,
    kind: &str,
    expected: &str,
    used: &mut u64,
) -> Result<Vec<u8>> {
    let matches: Vec<_> = receipt["evidence"]
        .as_array()
        .ok_or("invalid evidence list")?
        .iter()
        .filter(|item| {
            item["kind"] == kind && item["sha256"] == expected && item["access"] != "unavailable"
        })
        .collect();
    require(
        matches.len() == 1,
        "required evidence is missing or ambiguous",
    )?;
    let locator = matches[0]["locator"]
        .as_str()
        .ok_or("required evidence locator missing")?;
    let bytes = read_evidence(root, locator, (256 * 1024 * 1024u64).saturating_sub(*used))?;
    *used = used
        .checked_add(bytes.len() as u64)
        .ok_or("evidence size overflow")?;
    require(hash(&bytes) == expected, "required evidence hash mismatch")?;
    Ok(bytes)
}

fn optional_accounting_evidence(
    receipt: &Value,
    root: &Path,
    kind: &str,
    expected: &Value,
    used: &mut u64,
) -> Result<Option<Value>> {
    let Some(digest) = expected.as_str() else {
        return Ok(None);
    };
    let matches: Vec<_> = receipt["evidence"]
        .as_array()
        .ok_or("invalid evidence")?
        .iter()
        .filter(|item| {
            item["kind"] == kind && item["sha256"] == digest && item["access"] != "unavailable"
        })
        .collect();
    if matches.is_empty() {
        return Ok(None);
    }
    require(matches.len() == 1, "ambiguous accounting evidence")?;
    let Some(locator) = matches[0]["locator"].as_str() else {
        return Ok(None);
    };
    let bytes = match read_evidence(root, locator, (256 * 1024 * 1024u64).saturating_sub(*used)) {
        Ok(bytes) => bytes,
        Err(e)
            if e.downcast_ref::<std::io::Error>().is_some_and(|io| {
                matches!(
                    io.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
                )
            }) =>
        {
            return Ok(None)
        }
        Err(e) => return Err(e),
    };
    *used = used
        .checked_add(bytes.len() as u64)
        .ok_or("evidence size overflow")?;
    require(hash(&bytes) == digest, "accounting evidence hash mismatch")?;
    Ok(Some(strict_json(&bytes)?))
}

fn reconcile_accounting(
    receipt: &Value,
    root: &Path,
    plan: &Plan,
    used: &mut u64,
) -> Result<Value> {
    let account = &receipt["accounting"];
    let Some(usage) = optional_accounting_evidence(
        receipt,
        root,
        "usage",
        &account["usage_evidence_sha256"],
        used,
    )?
    else {
        return Ok(json!({"status":"unknown","reason":"usage_evidence_unavailable"}));
    };
    let Some(prices) = optional_accounting_evidence(
        receipt,
        root,
        "rate_snapshot",
        &account["rate_snapshot_sha256"],
        used,
    )?
    else {
        return Ok(json!({"status":"unknown","reason":"rate_evidence_unavailable"}));
    };
    let requested = receipt["model"]["requested"]
        .as_str()
        .ok_or("missing model")?;
    let effort = receipt["model"]["native_effort"]
        .as_str()
        .ok_or("missing native effort")?;
    let model = plan
        .config
        .models
        .iter()
        .find(|model| model.id == requested)
        .ok_or("model absent from plan")?;
    require(
        model
            .pricing
            .as_ref()
            .is_some_and(|p| serde_json::to_value(p).ok().as_ref() == Some(&prices)),
        "rate evidence differs from frozen plan",
    )?;
    let mut calculated = cost_reconcile::calculate(&usage, &prices, requested, effort)?;
    if calculated["status"] != "unknown" && account["status"] != "unknown" {
        let lower = account["lower_usd"]
            .as_str()
            .ok_or("missing claimed lower cost")?;
        let observed = calculated["lower_usd"]
            .as_str()
            .ok_or("missing computed lower cost")?;
        if calculated["status"] == "complete_recorded_usage" {
            require(
                decimal_cmp(lower, observed)? != Ordering::Greater,
                "claimed lower cost exceeds retained usage",
            )?;
            if let Some(upper) = account["upper_usd"].as_str() {
                require(
                    decimal_cmp(upper, observed)? != Ordering::Less,
                    "claimed upper cost below retained usage",
                )?;
            }
            if account["status"] == "exact_equivalent" {
                require(
                    decimal_cmp(lower, observed)? == Ordering::Equal,
                    "claimed exact cost differs from retained usage",
                )?;
            }
        }
    }
    let evidence = receipt["evidence"].as_array().ok_or("missing evidence")?;
    let attempt_entries: Vec<_> = evidence
        .iter()
        .filter(|e| e["kind"] == "attempt" && e["access"] != "unavailable")
        .collect();
    require(attempt_entries.len() <= 1, "ambiguous attempt evidence")?;
    let mut crosscheck = "unavailable";
    if let (Some(entry), Some(cell)) = (
        attempt_entries.first(),
        plan.cells
            .iter()
            .find(|c| receipt["identity"]["attempt_id"] == c.id),
    ) {
        require(
            model.id == plan.config.models[cell.model_index].id
                && cell.effort.as_deref() == Some(effort),
            "usage identity differs from planned attempt",
        )?;
        if let Some(row) =
            optional_accounting_evidence(receipt, root, "attempt", &entry["sha256"], used)?
        {
            require(
                row["cell"] == serde_json::to_value(cell)? && row["accounting"] == usage,
                "usage differs from retained attempt",
            )?;
            let (session, observed, _, recorded_policy) =
                recorded_session(receipt, root, &row, &usage, model, cell, used)?;
            require(
                session != "recorded_inconsistent",
                "session metadata contradicts retained usage",
            )?;
            require(
                recorded_policy != "inconsistent",
                "recorded tool policy contradicts the plan",
            )?;
            require(
                observed != "mismatch" && observed != "inconsistent_turns",
                "CLI usage contradicts retained session",
            )?;
            crosscheck = observed;
        }
    }
    if calculated["status"] == "complete_recorded_usage" && crosscheck != "matched" {
        calculated["status"] = json!("partial_recorded_usage");
        calculated["upper_usd"] = Value::Null;
    }
    calculated["cli_usage_crosscheck"] = json!(crosscheck);
    Ok(calculated)
}

pub fn verify_score(
    receipt_path: &Path,
    root: &Path,
    trusted_plan: &str,
    output: &Path,
    receipt_dir: Option<&Path>,
) -> Result<()> {
    let (receipt, receipt_bytes) = validated_receipt(receipt_path)?;
    let (plan, mut used) = anchored_plan(root, trusted_plan)?;
    audit(&receipt, root, trusted_plan, &mut used)?;
    let receipts = if let Some(dir) = receipt_dir {
        let all = load_receipts(dir, root, trusted_plan, &mut used)?;
        require(
            all.iter().any(|(_, bytes)| bytes == &receipt_bytes),
            "target receipt is absent from supplied chain",
        )?;
        let attempt = &receipt["identity"]["attempt_id"];
        let latest = all
            .iter()
            .filter(|(r, _)| &r["identity"]["attempt_id"] == attempt)
            .filter_map(|(r, _)| r["identity"]["revision"].as_u64())
            .max()
            .ok_or("target attempt missing")?;
        require(
            receipt["identity"]["revision"].as_u64() == Some(latest),
            "target receipt is superseded",
        )?;
        all
    } else {
        require(
            receipt["identity"]["replacement_of"].is_null(),
            "replacement score requires its full receipt chain",
        )?;
        vec![(receipt.clone(), receipt_bytes)]
    };
    chain(receipts, Some(&plan))?;
    let result = regrade_record(&receipt, root, &plan, &mut used, output)?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Err("artifact grade verified; receipt and protocol remain unverified".into())
}

fn regrade_record(
    receipt: &Value,
    root: &Path,
    plan: &Plan,
    used: &mut u64,
    output: &Path,
) -> Result<Value> {
    require(
        receipt["grading"]["status"] == "verified",
        "receipt does not claim a verified score",
    )?;
    require(
        receipt["inputs"]["challenge_id"] == plan.challenge.id
            && receipt["inputs"]["challenge_version"] == plan.challenge.version,
        "receipt challenge identity differs from plan",
    )?;
    let challenge_hash = receipt["inputs"]["challenge_sha256"]
        .as_str()
        .ok_or("missing challenge hash")?;
    let source_hash = receipt["execution"]["selected_source_sha256"]
        .as_str()
        .ok_or("missing selected source hash")?;
    let manifest = evidence_by_kind(receipt, root, "challenge", challenge_hash, used)?;
    let source = evidence_by_kind(receipt, root, "source", source_hash, used)?;
    let challenge: Challenge = serde_json::from_slice(&manifest)?;
    require(
        serde_json::to_value(&challenge)? == serde_json::to_value(&plan.challenge)?,
        "challenge evidence differs from trusted plan",
    )?;
    fs::create_dir(output)?;
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(output, fs::Permissions::from_mode(0o700))?;
    }
    let output = fs::canonicalize(output)?;
    let manifest_path = output.join("challenge.json");
    let source_path = output.join("selected.py");
    fs::write(&manifest_path, manifest)?;
    fs::write(&source_path, source)?;
    let grade = independent::regrade(
        &manifest_path,
        challenge_hash,
        &source_path,
        &output.join("regrade"),
    )?;
    require(
        grade["candidate_sha256"] == source_hash
            && grade["program_sha256"] == receipt["grading"]["program_sha256"]
            && grade["worst_cycles"] == receipt["grading"]["worst_cycles"],
        "independently regraded program or score differs from receipt",
    )?;
    let result = json!({"public_artifact_grade":"verified","receipt_score_status":"unverified","protocol_status":"unverified",
        "comparison_status":"descriptive_only","source_sha256":source_hash,"program_sha256":grade["program_sha256"],
        "worst_cycles":grade["worst_cycles"],"judge_cases":9,"replay_cases":8,
        "reason":"The supplied source was regraded, but its selection provenance, run conditions and provider identity are not independently established."});
    save(&output.join("score-verification.json"), &result)?;
    Ok(result)
}

pub(super) fn provenance(
    receipt: &Value,
    root: &Path,
    plan: &Plan,
    trusted_attempt: &str,
    used: &mut u64,
) -> Result<Value> {
    require(
        plan.config.checkpoint_mode.as_deref() == Some("host_v1"),
        "host checkpoint plan required",
    )?;
    let row = strict_json(&evidence_by_kind(
        receipt,
        root,
        "attempt",
        trusted_attempt,
        used,
    )?)?;
    let id = receipt["identity"]["attempt_id"]
        .as_str()
        .ok_or("missing attempt id")?;
    let cell = plan
        .cells
        .iter()
        .find(|cell| cell.id == id)
        .ok_or("attempt absent from plan")?;
    require(
        serde_json::to_value(cell)? == row["cell"]
            && cell.workers == 0
            && cell.unavailable.is_none(),
        "anchored attempt differs from planned cell",
    )?;
    require(
        receipt["model"]["requested"] == plan.config.models[cell.model_index].id
            && receipt["model"]["native_effort"] == cell.effort.as_deref().unwrap_or(""),
        "receipt model differs from planned cell",
    )?;
    let selected = receipt["execution"]["selected_source_sha256"]
        .as_str()
        .ok_or("selected source unavailable")?;
    let source = evidence_by_kind(receipt, root, "source", selected, used)?;
    require(
        row["artifact_sha256"] == selected && row["receipt"]["sha256"] == selected,
        "selected artifact differs from anchored observation",
    )?;
    let last = &row["receipt"];
    if let Some(claimed_start) = receipt["execution"]["started_at"].as_str() {
        let recorded = row["host_window"]["started_unix_ns"]
            .as_str()
            .and_then(|s| s.parse::<u128>().ok())
            .and_then(receipt_export::utc);
        require(
            recorded.as_deref() == Some(claimed_start)
                && row["host_window"]["seconds"] == plan.config.seconds,
            "start time differs from anchored host window",
        )?;
    }
    if let Some(claimed_cutoff) = receipt["execution"]["cutoff_at"].as_str() {
        let recorded = row["execution"]["cutoff_epoch_ns"]
            .as_str()
            .and_then(|s| s.parse::<u128>().ok())
            .and_then(receipt_export::utc);
        require(
            recorded.as_deref() == Some(claimed_cutoff),
            "cutoff UTC differs from anchored host observation",
        )?;
    }
    if let Some(claimed_time) = receipt["execution"]["checkpoint_at"].as_str() {
        let observed_wall = last["observed_unix_ns"]
            .as_str()
            .and_then(|s| s.parse::<u128>().ok())
            .and_then(receipt_export::utc);
        require(
            observed_wall.as_deref() == Some(claimed_time),
            "checkpoint UTC differs from anchored host observation",
        )?;
    }
    let elapsed = last["observed_elapsed_ns"]
        .as_str()
        .and_then(|s| s.parse::<u128>().ok())
        .ok_or("missing host checkpoint observation")?;
    let budget = (plan.config.seconds as u128) * 1_000_000_000;
    require(
        elapsed < budget,
        "checkpoint observed outside attempt window",
    )?;
    let source = std::str::from_utf8(&source)?;
    let baseline = &plan
        .challenge
        .public_files
        .iter()
        .find(|f| f.path == plan.challenge.candidate)
        .ok_or("missing baseline")?
        .text;
    require(
        within_allowance(baseline, source, plan.challenge.added_lines_per_candidate.ok_or("receipt allowance missing")?),
        "selected source exceeds allowance",
    )?;
    if last["sequence"] == 0 {
        require(
            source == baseline,
            "baseline selection differs from pristine source",
        )?;
    } else {
        require(
            last["sequence"].as_u64().is_some_and(|n| n > 0),
            "invalid host selection sequence",
        )?;
    }
    let execution = &row["execution"];
    require(
        execution["host_selection_error"].is_null(),
        "host selection failed",
    )?;
    let cutoff = execution["host_cutoff_elapsed_ns"]
        .as_str()
        .and_then(|s| s.parse::<u128>().ok())
        .ok_or("missing host cutoff observation")?;
    require(elapsed <= cutoff, "checkpoint follows host cutoff")?;
    let elapsed_ms =
        u64::try_from(cutoff.checked_add(999_999).ok_or("elapsed overflow")? / 1_000_000)?;
    require(
        receipt["execution"]["budget_seconds"] == plan.config.seconds
            && receipt["execution"]["elapsed_ms"] == elapsed_ms,
        "receipt timing differs from anchored host observation",
    )?;
    require(
        receipt["execution"]["state"] == receipt_export::execution_state(false, true, execution),
        "receipt state differs from anchored host observation",
    )?;
    let overshoot = u64::try_from(
        cutoff
            .saturating_sub(budget)
            .checked_add(999_999)
            .ok_or("elapsed overflow")?
            / 1_000_000,
    )?;
    require(
        receipt["execution"]["cutoff_overshoot_ms"] == overshoot,
        "receipt cutoff differs from anchored observation",
    )?;
    require(overshoot <= 100, "host cutoff exceeded tolerance")?;
    Ok(
        json!({"selected_artifact_consistency":"verified_against_external_attempt_anchor", "selected_source_sha256":selected,
        "checkpoint_elapsed_ns":elapsed.to_string(),"cutoff_elapsed_ns":cutoff.to_string(),"cutoff_overshoot_ms":overshoot,
        "protocol_status":"unverified","reason":"The external anchor binds retained host observations; it does not prove the host process, solver isolation or provider behavior."}),
    )
}

pub fn verify_provenance(
    receipt_path: &Path,
    root: &Path,
    trusted_plan: &str,
    trusted_attempt: &str,
) -> Result<()> {
    let (receipt, _) = validated_receipt(receipt_path)?;
    let (plan, mut used) = anchored_plan(root, trusted_plan)?;
    audit(&receipt, root, trusted_plan, &mut used)?;
    let result = provenance(&receipt, root, &plan, trusted_attempt, &mut used)?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Err("artifact consistency checked; protocol provenance remains unverified".into())
}

fn jsonl_events(bytes: &[u8]) -> Result<Vec<Value>> {
    let mut events = Vec::new();
    for line in bytes.split(|b| *b == b'\n').filter(|line| !line.is_empty()) {
        require(events.len() < 100_000, "session event limit exceeded")?;
        events.push(strict_json(line)?);
    }
    Ok(events)
}

fn compare_cli_usage(events: &[Value], session_usage: &Value) -> &'static str {
    let starts = events
        .iter()
        .filter(|e| e["type"] == "turn.started")
        .count();
    let completed: Vec<_> = events
        .iter()
        .filter(|e| e["type"] == "turn.completed")
        .collect();
    let failures = events.iter().filter(|e| e["type"] == "turn.failed").count();
    if completed.is_empty() {
        return "unavailable";
    }
    if starts != 1 || completed.len() != 1 || failures != 0 {
        return "inconsistent_turns";
    }
    for key in [
        "input_tokens",
        "cached_input_tokens",
        "output_tokens",
        "cache_write_input_tokens",
    ] {
        match (
            completed[0]["usage"][key].as_u64(),
            session_usage[key].as_u64(),
        ) {
            (Some(a), Some(b)) if a == b => (),
            (Some(_), Some(_)) => return "mismatch",
            _ => return "unavailable",
        }
    }
    "matched"
}

fn recorded_policy(settings: &[&Value]) -> &'static str {
    if settings.is_empty() {
        return "unavailable";
    }
    let mut missing = false;
    for event in settings {
        let payload = &event["payload"];
        match payload["approval_policy"].as_str() {
            Some("never") => (),
            Some(_) => return "inconsistent",
            None => missing = true,
        }
        match payload["sandbox_policy"]["network_access"].as_bool() {
            Some(false) => (),
            Some(true) => return "inconsistent",
            None => missing = true,
        }
        if let Some(network_profile) = payload["permission_profile"]["network"].as_str() {
            if network_profile != "restricted" {
                return "inconsistent";
            }
        } else if !payload["permission_profile"]["network"].is_null() {
            missing = true;
        }
    }
    if missing {
        "unavailable"
    } else {
        "matched"
    }
}

fn recorded_session(
    receipt: &Value,
    root: &Path,
    row: &Value,
    account: &Value,
    model: &Model,
    cell: &Cell,
    used: &mut u64,
) -> Result<(&'static str, &'static str, Option<String>, &'static str)> {
    let Some(contexts) = account["contexts"].as_array() else {
        return Ok(("unavailable", "unavailable", None, "unavailable"));
    };
    if contexts.len() != 1 {
        return Ok(("recorded_inconsistent", "unavailable", None, "unavailable"));
    }
    let c = &contexts[0];
    let (Some(session_hash), Some(stdout_hash)) = (
        c["native_sha256"].as_str(),
        row["execution"]["stdout_sha256"].as_str(),
    ) else {
        return Ok(("unavailable", "unavailable", None, "unavailable"));
    };
    let evidence = receipt["evidence"].as_array().ok_or("missing evidence")?;
    if !evidence.iter().any(|e| {
        e["kind"] == "native_session" && e["sha256"] == session_hash && e["access"] != "unavailable"
    }) || !evidence.iter().any(|e| {
        e["kind"] == "adapter_events" && e["sha256"] == stdout_hash && e["access"] != "unavailable"
    }) {
        return Ok(("unavailable", "unavailable", None, "unavailable"));
    }
    let adapter_events = jsonl_events(&evidence_by_kind(
        receipt,
        root,
        "adapter_events",
        stdout_hash,
        used,
    )?)?;
    let sessions = jsonl_events(&evidence_by_kind(
        receipt,
        root,
        "native_session",
        session_hash,
        used,
    )?)?;
    let roots: Vec<_> = adapter_events
        .iter()
        .filter(|e| e["type"] == "thread.started")
        .collect();
    let metadata: Vec<_> = sessions
        .iter()
        .filter(|e| e["type"] == "session_meta")
        .collect();
    let settings: Vec<_> = sessions
        .iter()
        .filter(|e| e["type"] == "turn_context")
        .collect();
    let usage = sessions
        .iter()
        .filter(|e| {
            e["type"] == "event_msg"
                && e["payload"]["type"] == "token_count"
                && e["payload"]["info"]["total_token_usage"].is_object()
        })
        .last();
    let spawns = sessions
        .iter()
        .filter(|e| {
            e["type"] == "response_item"
                && e["payload"]["type"] == "function_call"
                && e["payload"]["name"]
                    .as_str()
                    .is_some_and(|n| n.ends_with("spawn_agent"))
        })
        .count();
    let version = model
        .expected_version
        .as_deref()
        .and_then(|v| v.strip_prefix("codex-cli "));
    let matches = roots.len() == 1
        && metadata.len() == 1
        && !settings.is_empty()
        && roots[0]["thread_id"] == c["id"]
        && metadata[0]["payload"]["id"] == c["id"]
        && metadata[0]["payload"]["parent_thread_id"].is_null()
        && c["parent"].is_null()
        && metadata[0]["payload"]["cli_version"].as_str() == version
        && settings.iter().all(|e| {
            e["payload"]["model"] == model.id
                && e["payload"]["effort"] == cell.effort.as_deref().unwrap_or("")
        })
        && c["model"] == model.id
        && c["effort"] == cell.effort.as_deref().unwrap_or("")
        && c["spawn_calls"] == spawns
        && spawns == 0
        && usage.map(|e| &e["payload"]["info"]["total_token_usage"]) == Some(&c["usage"]);
    let usage_crosscheck = compare_cli_usage(&adapter_events, &c["usage"]);
    let provider = if matches && metadata.len() == 1 {
        metadata[0]["payload"]["model_provider"]
            .as_str()
            .filter(|s| {
                !s.is_empty()
                    && s.len() <= 128
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            })
            .map(str::to_owned)
    } else {
        None
    };
    let policy = recorded_policy(&settings);
    Ok((
        if matches {
            "retained_consistent"
        } else {
            "recorded_inconsistent"
        },
        usage_crosscheck,
        provider,
        policy,
    ))
}

pub(super) fn settings(
    receipt: &Value,
    root: &Path,
    plan: &Plan,
    trusted_attempt: &str,
    used: &mut u64,
) -> Result<Value> {
    let row = strict_json(&evidence_by_kind(
        receipt,
        root,
        "attempt",
        trusted_attempt,
        used,
    )?)?;
    let id = receipt["identity"]["attempt_id"]
        .as_str()
        .ok_or("missing attempt id")?;
    let cell = plan
        .cells
        .iter()
        .find(|c| c.id == id)
        .ok_or("attempt absent from plan")?;
    let model = &plan.config.models[cell.model_index];
    require(
        row["cell"] == serde_json::to_value(cell)?
            && cell.workers == 0
            && cell.unavailable.is_none(),
        "attempt settings differ from plan",
    )?;
    require(
        receipt["model"]["requested"] == model.id
            && receipt["model"]["native_effort"] == cell.effort.as_deref().unwrap_or("")
            && receipt["model"]["adapter"] == model.adapter
            && receipt["model"]["harness_sha256"] == plan.runner_sha256
            && plan
                .programs
                .get(&model.program)
                .is_some_and(|h| receipt["model"]["adapter_sha256"] == *h),
        "receipt identity differs from plan",
    )?;
    let prompt = effective_prompt(&plan.challenge, cell, plan.config.seconds, true);
    let prompt_hash = receipt["inputs"]["prompt_sha256"]
        .as_str()
        .ok_or("missing prompt hash")?;
    require(
        evidence_by_kind(receipt, root, "prompt", prompt_hash, used)? == prompt.as_bytes(),
        "prompt differs from plan",
    )?;
    let policy = serde_json::to_vec(&codex_boundary::options(Path::new(&model.program))?)?;
    let policy_hash = receipt["inputs"]["tool_policy_sha256"]
        .as_str()
        .ok_or("missing tool policy hash")?;
    require(
        evidence_by_kind(receipt, root, "tool_policy", policy_hash, used)? == policy,
        "tool policy differs from plan",
    )?;
    let account = optional_accounting_evidence(
        receipt,
        root,
        "usage",
        &receipt["accounting"]["usage_evidence_sha256"],
        used,
    )?;
    if let Some(ref recorded) = account {
        require(
            row["accounting"] == *recorded,
            "session metadata differs from anchored attempt",
        )?;
    }
    let (session, usage_crosscheck, configured_provider, observed_policy) = match &account {
        Some(account) => recorded_session(receipt, root, &row, account, model, cell, used)?,
        None => ("unavailable", "unavailable", None, "unavailable"),
    };
    Ok(
        json!({"declared_plan_consistency":"verified_against_external_anchors","session_metadata":session,"cli_usage_crosscheck":usage_crosscheck,
        "recorded_provider_configuration":configured_provider,"recorded_policy":observed_policy,
        "provider_identity":"unverified","effective_context":"unverified","actual_tool_coverage":"unverified","protocol_status":"unverified",
        "reason":"The plan and recorded settings match, but session telemetry, served revision and tool behavior have not been independently attested."}),
    )
}

pub fn verify_settings(
    receipt_path: &Path,
    root: &Path,
    trusted_plan: &str,
    trusted_attempt: &str,
) -> Result<()> {
    let (receipt, _) = validated_receipt(receipt_path)?;
    let (plan, mut used) = anchored_plan(root, trusted_plan)?;
    audit(&receipt, root, trusted_plan, &mut used)?;
    let result = settings(&receipt, root, &plan, trusted_attempt, &mut used)?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Err("declared settings checked; provider and effective settings remain unverified".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_plan() -> Plan {
        let mut config: Config =
            serde_json::from_str(include_str!("../examples-host-checkpoint.json")).unwrap();
        config.repeats = 1;
        config.tiers = vec!["light".into()];
        let challenge: Challenge =
            serde_json::from_str(include_str!("../challenges/vliw.json")).unwrap();
        Plan {
            schema_version: 1,
            preset: "solo".into(),
            cells: cells(&config, "solo"),
            config,
            challenge,
            runner_sha256: "a".repeat(64),
            programs: BTreeMap::new(),
        }
    }

    fn add_evidence(
        root: &Path,
        receipt: &mut Value,
        name: &str,
        kind: &str,
        data: &[u8],
    ) -> String {
        fs::write(root.join(name), data).unwrap();
        let digest = hash(data);
        receipt["evidence"]
            .as_array_mut()
            .unwrap()
            .push(json!({"kind":kind,"locator":name,"sha256":digest,"access":"restricted"}));
        digest
    }

    #[test]
    fn descriptive_chart_requires_regraded_scores_and_labels_recorded_costs() {
        let mut plan = test_plan();
        plan.config.repeats = 3;
        plan.cells = cells(&plan.config, "solo");
        let mut scores = BTreeMap::new();
        let mut rows = Vec::new();
        for (cell, (score, cost)) in plan
            .cells
            .iter()
            .zip([(1200, "1"), (1100, "2"), (1300, "3")])
        {
            scores.insert(cell.id.clone(), score);
            rows.push(json!({"attempt_id":cell.id,"cell_id":"m0-light-w0","replacement_of":null,"execution_state":"completed",
                "recomputed":{"status":"complete_recorded_usage","lower_usd":cost,"upper_usd":cost}}));
        }
        let mut audit = json!({"recomputed_accounting":rows});
        let report = descriptive_data(&plan, &audit, &scores).unwrap();
        assert_eq!(report["groups"][0]["median_artifact_cycles"], "1200");
        assert_eq!(
            report["chart"][0]["median_recorded_usage_cost_estimate_usd"],
            "2"
        );
        assert_eq!(
            report["chart"][0]["cost_evidence"],
            "unverified_recorded_usage"
        );
        assert_eq!(report["publication_eligible"], false);
        let mut partial_scores = scores.clone();
        partial_scores.remove(&plan.cells[0].id);
        let incomplete = descriptive_data(&plan, &audit, &partial_scores).unwrap();
        assert_eq!(incomplete["groups"][0]["regraded_artifacts"], 2);
        assert_eq!(incomplete["groups"][0]["planned"], 3);
        assert!(incomplete["chart"].as_array().unwrap().is_empty());
        audit["recomputed_accounting"][0]["recomputed"] = json!({"status":"unknown"});
        assert!(descriptive_data(&plan, &audit, &scores).unwrap()["chart"]
            .as_array()
            .unwrap()
            .is_empty());
        audit["recomputed_accounting"].as_array_mut().unwrap().push(json!({"attempt_id":"replacement","cell_id":"m0-light-w0","replacement_of":plan.cells[0].id}));
        let replaced = descriptive_data(&plan, &audit, &scores).unwrap();
        assert_eq!(
            replaced["groups"][0]["replacement_selection_unresolved"],
            true
        );
        assert!(replaced["groups"][0]["median_artifact_cycles"].is_null());
        assert!(replaced["chart"].as_array().unwrap().is_empty());
    }

    #[test]
    fn anchored_host_observation_binds_artifact_and_cutoff() {
        let temp = Scratch::new().unwrap();
        let plan = test_plan();
        let cell = &plan.cells[0];
        let base = &plan
            .challenge
            .public_files
            .iter()
            .find(|f| f.path == plan.challenge.candidate)
            .unwrap()
            .text;
        let source_hash = hash(base.as_bytes());
        let observation =
            json!({"sequence":0,"sha256":source_hash,"observed_elapsed_ns":"50000000"});
        let row = json!({"cell":cell,"artifact_sha256":source_hash,"receipt":observation,"execution":{"stop":"completed","exit_code":0,"host_selection_error":null,"host_cutoff_elapsed_ns":"600100000000"}});
        let mut receipt = fixture(&"a".repeat(64));
        receipt["identity"]["attempt_id"] = json!(cell.id);
        receipt["model"]["requested"] = json!(plan.config.models[0].id);
        receipt["model"]["native_effort"] = json!(cell.effort);
        receipt["execution"]["selected_source_sha256"] = json!(source_hash);
        receipt["execution"]["cutoff_overshoot_ms"] = json!(100);
        receipt["execution"]["budget_seconds"] = json!(600);
        receipt["execution"]["elapsed_ms"] = json!(600100);
        receipt["execution"]["checkpoint_at"] = Value::Null;
        receipt["execution"]["started_at"] = Value::Null;
        receipt["execution"]["cutoff_at"] = Value::Null;
        let row_hash = add_evidence(
            &temp.0,
            &mut receipt,
            "attempt",
            "attempt",
            &serde_json::to_vec(&row).unwrap(),
        );
        add_evidence(&temp.0, &mut receipt, "source", "source", base.as_bytes());
        let result = provenance(&receipt, &temp.0, &plan, &row_hash, &mut 0).unwrap();
        assert_eq!(
            result["selected_artifact_consistency"],
            "verified_against_external_attempt_anchor"
        );
        assert_eq!(result["protocol_status"], "unverified");
        let mut bad = receipt.clone();
        bad["execution"]["cutoff_overshoot_ms"] = json!(101);
        assert!(provenance(&bad, &temp.0, &plan, &row_hash, &mut 0).is_err());
        let mut late_row = row.clone();
        late_row["execution"]["host_cutoff_elapsed_ns"] = json!("600100000001");
        bad["execution"]["elapsed_ms"] = json!(600101);
        let late_hash = add_evidence(
            &temp.0,
            &mut bad,
            "late-attempt",
            "attempt",
            &serde_json::to_vec(&late_row).unwrap(),
        );
        assert!(provenance(&bad, &temp.0, &plan, &late_hash, &mut 0)
            .unwrap_err()
            .to_string()
            .contains("exceeded tolerance"));
        assert!(provenance(&receipt, &temp.0, &plan, &"f".repeat(64), &mut 0).is_err());
        fs::write(temp.0.join("source"), b"altered").unwrap();
        assert!(provenance(&receipt, &temp.0, &plan, &row_hash, &mut 0).is_err());
    }

    #[test]
    fn accounting_recomputes_rate_and_usage_and_rejects_tampering() {
        let temp = Scratch::new().unwrap();
        let plan = test_plan();
        let model = &plan.config.models[0];
        let mut receipt = fixture(&"a".repeat(64));
        receipt["model"]["requested"] = json!(model.id);
        receipt["model"]["native_effort"] = json!("low");
        let rates = serde_json::to_vec(&model.pricing).unwrap();
        let usage = json!({"settings_valid":true,"usage_complete":true,"contexts":[{"id":"root","parent":null,"model":model.id,"effort":"low","complete":true,"spawn_calls":0,"usage":{"input_tokens":100,"cached_input_tokens":50,"output_tokens":10,"cache_write_input_tokens":0}}]});
        let rate_hash = add_evidence(&temp.0, &mut receipt, "rates", "rate_snapshot", &rates);
        let usage_hash = add_evidence(
            &temp.0,
            &mut receipt,
            "usage",
            "usage",
            &serde_json::to_vec(&usage).unwrap(),
        );
        receipt["accounting"] = json!({"status":"exact_equivalent","lower_usd":"0.000205","upper_usd":"0.000205","rate_snapshot_sha256":rate_hash,"usage_evidence_sha256":usage_hash,"billed_usd":null});
        let recomputed = reconcile_accounting(&receipt, &temp.0, &plan, &mut 0).unwrap();
        assert_eq!(recomputed["lower_usd"], "0.000205");
        assert_eq!(recomputed["status"], "partial_recorded_usage");
        assert!(recomputed["upper_usd"].is_null());
        assert_eq!(recomputed["cli_usage_crosscheck"], "unavailable");
        let mut bad = receipt.clone();
        bad["accounting"]["lower_usd"] = json!("0.000204");
        bad["accounting"]["upper_usd"] = json!("0.000204");
        assert!(reconcile_accounting(&bad, &temp.0, &plan, &mut 0).is_err());
        fs::write(temp.0.join("usage"), b"{}").unwrap();
        assert!(reconcile_accounting(&receipt, &temp.0, &plan, &mut 0).is_err());
    }

    #[test]
    fn contradictory_cli_usage_rejects_accounting_even_when_hashes_match() {
        let temp = Scratch::new().unwrap();
        let plan = test_plan();
        let model = &plan.config.models[0];
        let cell = &plan.cells[0];
        let usage = json!({"input_tokens":100,"cached_input_tokens":50,"output_tokens":10,"cache_write_input_tokens":0});
        let native_events = [
            json!({"type":"session_meta","payload":{"id":"root","parent_thread_id":null,"cli_version":"0.163.0"}}),
            json!({"type":"turn_context","payload":{"model":model.id,"effort":"low"}}),
            json!({"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":usage}}}),
        ];
        let stdout_events = [
            json!({"type":"thread.started","thread_id":"root"}),
            json!({"type":"turn.started"}),
            json!({"type":"turn.completed","usage":{"input_tokens":100,"cached_input_tokens":50,"output_tokens":11}}),
        ];
        let encode = |events: &[Value]| {
            events
                .iter()
                .map(|event| format!("{event}\n"))
                .collect::<String>()
                .into_bytes()
        };
        let native = encode(&native_events);
        let stdout = encode(&stdout_events);
        let account = json!({"settings_valid":true,"usage_complete":true,"contexts":[{"id":"root","parent":null,"model":model.id,"effort":"low","complete":true,"spawn_calls":0,"usage":usage,"native_sha256":hash(&native)}]});
        let row =
            json!({"cell":cell,"accounting":account,"execution":{"stdout_sha256":hash(&stdout)}});
        let mut receipt = fixture(&"a".repeat(64));
        receipt["identity"]["attempt_id"] = json!(cell.id);
        receipt["model"]["requested"] = json!(model.id);
        receipt["model"]["native_effort"] = json!("low");
        let rate = add_evidence(
            &temp.0,
            &mut receipt,
            "rate",
            "rate_snapshot",
            &serde_json::to_vec(&model.pricing).unwrap(),
        );
        let usage_hash = add_evidence(
            &temp.0,
            &mut receipt,
            "usage",
            "usage",
            &serde_json::to_vec(&account).unwrap(),
        );
        add_evidence(
            &temp.0,
            &mut receipt,
            "row",
            "attempt",
            &serde_json::to_vec(&row).unwrap(),
        );
        add_evidence(&temp.0, &mut receipt, "native", "native_session", &native);
        add_evidence(&temp.0, &mut receipt, "stdout", "adapter_events", &stdout);
        receipt["accounting"] = json!({"status":"unknown","lower_usd":null,"upper_usd":null,"rate_snapshot_sha256":rate,"usage_evidence_sha256":usage_hash,"billed_usd":null});
        assert!(reconcile_accounting(&receipt, &temp.0, &plan, &mut 0)
            .unwrap_err()
            .to_string()
            .contains("CLI usage contradicts"));
    }

    fn fixture(plan_hash: &str) -> Value {
        json!({"identity":{"campaign_id":"campaign","cell_id":"cell","attempt_id":"attempt","revision":1,"supersedes_sha256":null,"replacement_of":null},
            "inputs":{"plan_sha256":plan_hash,"challenge_sha256":plan_hash,"judge_sha256":plan_hash,
                "prompt_sha256":plan_hash,"environment_sha256":plan_hash,"tool_policy_sha256":plan_hash},
            "model":{"adapter_sha256":plan_hash,"harness_sha256":plan_hash,"effective_context_sha256":plan_hash,
                "provider":"provider","served_model":"model","served_revision":"revision"},
            "execution":{"state":"completed","root_sessions":1,"delegations":0,"cutoff_overshoot_ms":0,
                "started_at":"2026-01-01T00:00:00Z","checkpoint_at":"2026-01-01T00:09:00Z",
                "cutoff_at":"2026-01-01T00:10:00Z","selected_source_sha256":plan_hash},
            "grading":{"status":"verified","cases_total":17,"cases_passed":17,"worst_cycles":1200,
                "program_sha256":plan_hash,"score_evidence_sha256":plan_hash},
            "accounting":{"status":"exact_equivalent","lower_usd":"0.12","upper_usd":"0.120",
                "billed_usd":null,"rate_snapshot_sha256":plan_hash,"usage_evidence_sha256":plan_hash},
            "verdict":{"protocol_status":"verified","comparison_status":"controlled_eligible"},
            "evidence":[{"kind":"plan","sha256":plan_hash,"locator":"plan.json","access":"restricted"}]})
    }

    #[test]
    fn decimals_are_exact_and_timestamps_are_calendar_checked() {
        assert_eq!(
            decimal_cmp("0.120000000000000001", "0.120000000000000000").unwrap(),
            Ordering::Greater
        );
        assert_eq!(decimal_cmp("1.0", "1.000").unwrap(), Ordering::Equal);
        assert!(decimal_cmp("01", "1").is_err());
        assert!(time_key("2026-02-30T00:00:00Z").is_err());
        assert!(time_key("2024-02-29T00:00:00Z").is_ok());
        assert!(time_key("2026-01-01T00:00:00+00:00").is_err());
        assert_eq!(decimal_mean("0.1", "0.2").unwrap(), "0.15");
        assert_eq!(decimal_mean("999", "1").unwrap(), "500");
        assert_eq!(
            decimal_mean("0.000000000000000001", "0").unwrap(),
            "0.0000000000000000005"
        );
    }

    #[test]
    fn median_cost_bounds_keep_unknown_and_unbounded_costs_explicit() {
        let exact = |v: &str| json!({"status":"exact_equivalent","lower_usd":v,"upper_usd":v});
        let bound = |v: &str| json!({"status":"bounded_equivalent","lower_usd":v,"upper_usd":null});
        let result = median_cost_bounds(&[exact("0.2"), exact("0.4"), bound("0.3")]).unwrap();
        assert_eq!(result, (Some("0.3".into()), Some("0.4".into())));
        let result = median_cost_bounds(&[exact("0.2"), bound("0.3"), bound("0.4")]).unwrap();
        assert_eq!(result, (Some("0.3".into()), None));
        assert_eq!(
            median_cost_bounds(&[exact("0.1"), exact("0.2")]).unwrap(),
            (Some("0.15".into()), Some("0.15".into()))
        );
        assert_eq!(
            median_cost_bounds(&[
                exact("0.1"),
                json!({"status":"unknown","lower_usd":null,"upper_usd":null})
            ])
            .unwrap(),
            (None, None)
        );
    }

    #[test]
    fn median_bounds_match_exhaustive_endpoint_oracle() {
        let cases = [(0u64, 1u64), (1, 2), (2, 4)];
        let as_decimal = |twice: u64| {
            if twice % 2 == 0 {
                (twice / 2).to_string()
            } else {
                format!("{}.5", twice / 2)
            }
        };
        for n in 1..=4usize {
            for mut combination in 0..3usize.pow(n as u32) {
                let mut selected = Vec::new();
                for _ in 0..n {
                    selected.push(cases[combination % 3]);
                    combination /= 3;
                }
                let costs: Vec<_> = selected.iter().map(|(l,h)| json!({"status":"bounded_equivalent","lower_usd":l.to_string(),"upper_usd":h.to_string()})).collect();
                let mut observed = Vec::new();
                for mask in 0..(1usize << n) {
                    let mut values: Vec<_> = selected
                        .iter()
                        .enumerate()
                        .map(|(i, (l, h))| if mask & (1 << i) == 0 { *l } else { *h })
                        .collect();
                    values.sort();
                    let mid = n / 2;
                    observed.push(if n % 2 == 1 {
                        2 * values[mid]
                    } else {
                        values[mid - 1] + values[mid]
                    });
                }
                let expected = (
                    Some(as_decimal(*observed.iter().min().unwrap())),
                    Some(as_decimal(*observed.iter().max().unwrap())),
                );
                assert_eq!(
                    median_cost_bounds(&costs).unwrap(),
                    expected,
                    "{selected:?}"
                );
            }
        }
    }

    #[test]
    fn duplicate_keys_are_rejected_recursively() {
        let value = strict_json(br#"{"value":0.00000000000000000001}"#).unwrap();
        assert_eq!(value["value"].as_f64(), Some(1e-20));
        assert!(serde_json::from_str::<Strict>(r#"{"outer":{"x":1,"x":2}}"#).is_err());
        assert!(serde_json::from_str::<Strict>(r#"{"outer":[{"x":1}]}"#).is_ok());
    }

    #[test]
    fn evidence_reader_rejects_symlinks_traversal_and_exhausted_budget() {
        let tmp = Scratch::new().unwrap();
        fs::write(tmp.0.join("data"), b"1234").unwrap();
        std::os::unix::fs::symlink(tmp.0.join("data"), tmp.0.join("link")).unwrap();
        fs::create_dir(tmp.0.join("nested")).unwrap();
        fs::write(tmp.0.join("nested/data"), b"1234").unwrap();
        std::os::unix::fs::symlink(tmp.0.join("nested"), tmp.0.join("directory-link")).unwrap();
        assert!(read_evidence(&tmp.0, "link", 100).is_err());
        assert!(read_evidence(&tmp.0, "directory-link/data", 100).is_err());
        assert!(read_evidence(&tmp.0, "../data", 100).is_err());
        assert!(read_evidence(&tmp.0, "data", 3).is_err());
        assert_eq!(read_evidence(&tmp.0, "data", 4).unwrap(), b"1234");
    }

    #[test]
    fn hashes_are_checked_but_never_self_certify_conformance() {
        let tmp = Scratch::new().unwrap();
        let plan = b"frozen plan";
        fs::write(tmp.0.join("plan.json"), plan).unwrap();
        let h = hash(plan);
        let base = fixture(&h);
        let result = audit(&base, &tmp.0, &h, &mut 0).unwrap();
        assert_eq!(result["external_plan_evidence_checked"], true);
        assert_eq!(result["protocol_status"], "unverified");
        assert_eq!(result["comparison_status"], "ineligible");
        let mut bad = base.clone();
        bad["accounting"]["upper_usd"] = json!("0.121");
        assert!(audit(&bad, &tmp.0, &h, &mut 0).is_err());
        bad = base.clone();
        bad["grading"]["cases_passed"] = json!(16);
        assert!(audit(&bad, &tmp.0, &h, &mut 0).is_err());
        bad = base.clone();
        bad["execution"]["delegations"] = json!(1);
        assert!(audit(&bad, &tmp.0, &h, &mut 0).is_err());
        bad = base.clone();
        bad["model"]["served_revision"] = Value::Null;
        assert!(audit(&bad, &tmp.0, &h, &mut 0).is_err());
        fs::write(tmp.0.join("plan.json"), b"tampered").unwrap();
        assert!(audit(&base, &tmp.0, &h, &mut 0).is_err());
    }

    #[test]
    fn revision_links_are_idempotent_and_conflicts_or_forks_are_rejected() {
        let first = fixture(&"a".repeat(64));
        let bytes = serde_json::to_vec(&first).unwrap();
        let mut second = first.clone();
        second["identity"]["revision"] = json!(2);
        second["identity"]["supersedes_sha256"] = json!(hash(&bytes));
        let later = serde_json::to_vec(&second).unwrap();
        assert_eq!(
            chain(
                vec![
                    (first.clone(), bytes.clone()),
                    (second.clone(), later.clone()),
                    (second.clone(), later.clone())
                ],
                None
            )
            .unwrap()["attempts"],
            1
        );
        let mut altered = second.clone();
        altered["accounting"]["lower_usd"] = json!("0.99");
        assert!(chain(
            vec![
                (first.clone(), bytes.clone()),
                (second.clone(), later.clone()),
                (altered.clone(), serde_json::to_vec(&altered).unwrap())
            ],
            None
        )
        .is_err());
        let mut broken = second.clone();
        broken["identity"]["supersedes_sha256"] = json!("f".repeat(64));
        assert!(chain(
            vec![
                (first.clone(), bytes.clone()),
                (broken.clone(), serde_json::to_vec(&broken).unwrap())
            ],
            None
        )
        .is_err());
        let mut changed = second.clone();
        changed["execution"]["selected_source_sha256"] = json!("f".repeat(64));
        assert!(chain(
            vec![
                (first.clone(), bytes.clone()),
                (changed.clone(), serde_json::to_vec(&changed).unwrap())
            ],
            None
        )
        .is_err());
        assert!(chain(vec![(second, later)], None).is_err());
    }

    #[test]
    fn replacement_cycles_and_cross_cell_links_are_rejected() {
        let mut a = fixture(&"a".repeat(64));
        let mut b = a.clone();
        b["identity"]["attempt_id"] = json!("second");
        b["identity"]["replacement_of"] = json!("attempt");
        b["execution"]["started_at"] = json!("2026-01-01T00:11:00Z");
        let raw = |v: &Value| serde_json::to_vec(v).unwrap();
        assert!(chain(vec![(a.clone(), raw(&a)), (b.clone(), raw(&b))], None).is_ok());
        a["identity"]["replacement_of"] = json!("second");
        assert!(chain(vec![(a.clone(), raw(&a)), (b.clone(), raw(&b))], None).is_err());
        a["identity"]["replacement_of"] = Value::Null;
        b["identity"]["cell_id"] = json!("other");
        assert!(chain(vec![(a.clone(), raw(&a)), (b.clone(), raw(&b))], None).is_err());
    }

    #[test]
    fn plan_coverage_keeps_unavailable_attempts_separate_from_missing_receipts() {
        let mut config: Config = serde_json::from_str(include_str!("../examples.json")).unwrap();
        config.repeats = 1;
        config.tiers = vec!["light".into(), "medium".into()];
        config.models[0].tiers.remove("medium");
        let challenge: Challenge =
            serde_json::from_str(include_str!("../challenges/vliw.json")).unwrap();
        let plan = Plan {
            schema_version: 1,
            preset: "solo".into(),
            cells: cells(&config, "solo"),
            config,
            challenge,
            runner_sha256: "a".repeat(64),
            programs: BTreeMap::new(),
        };
        let empty = chain(vec![], Some(&plan)).unwrap();
        assert_eq!(empty["plan_coverage"]["planned"], 2);
        assert_eq!(empty["plan_coverage"]["receipt_missing"], 1);
        assert_eq!(empty["plan_coverage"]["unavailable"], 1);
        assert_eq!(empty["plan_coverage"]["complete_receipts"], false);
        let cell = plan.cells.iter().find(|c| c.tier == "light").unwrap();
        let mut receipt = fixture(&"a".repeat(64));
        receipt["identity"]["attempt_id"] = json!(cell.id);
        receipt["identity"]["cell_id"] = json!("m0-light-w0");
        receipt["model"]["requested"] = json!(plan.config.models[0].id);
        receipt["model"]["native_effort"] = json!("low");
        let raw = serde_json::to_vec(&receipt).unwrap();
        let report = chain(vec![(receipt.clone(), raw.clone())], Some(&plan)).unwrap();
        assert_eq!(report["plan_coverage"]["receipt_present_unverified"], 1);
        assert_eq!(report["plan_coverage"]["unavailable"], 1);
        assert_eq!(report["plan_coverage"]["complete_receipts"], false);
        let unavailable = plan.cells.iter().find(|c| c.tier == "medium").unwrap();
        receipt["identity"]["attempt_id"] = json!(unavailable.id);
        assert!(chain(
            vec![(receipt.clone(), serde_json::to_vec(&receipt).unwrap())],
            Some(&plan)
        )
        .is_err());
        receipt["identity"]["attempt_id"] = json!("unplanned");
        assert!(chain(
            vec![(receipt.clone(), serde_json::to_vec(&receipt).unwrap())],
            Some(&plan)
        )
        .is_err());
    }

    #[test]
    fn known_unavailable_effort_has_a_receipt_but_cannot_claim_execution() {
        let mut plan = test_plan();
        plan.config.models[0]
            .unavailable_tiers
            .insert("light".into(), "not offered".into());
        plan.cells = cells(&plan.config, "solo");
        let cell = &plan.cells[0];
        let mut receipt = fixture(&"a".repeat(64));
        receipt["identity"]["attempt_id"] = json!(cell.id);
        receipt["identity"]["cell_id"] = json!("m0-light-w0");
        receipt["model"]["requested"] = json!(plan.config.models[0].id);
        receipt["model"]["native_effort"] = json!(cell.effort);
        receipt["execution"]["state"] = json!("unavailable");
        receipt["execution"]["selected_source_sha256"] = Value::Null;
        receipt["execution"]["root_sessions"] = Value::Null;
        receipt["execution"]["delegations"] = Value::Null;
        receipt["grading"]["status"] = json!("unavailable");
        receipt["grading"]["worst_cycles"] = Value::Null;
        let raw = serde_json::to_vec(&receipt).unwrap();
        let report = chain(vec![(receipt.clone(), raw)], Some(&plan)).unwrap();
        assert_eq!(report["plan_coverage"]["complete_receipts"], true);
        assert_eq!(report["plan_coverage"]["unavailable_with_receipt"], 1);
        receipt["execution"]["state"] = json!("completed");
        assert!(chain(
            vec![(receipt.clone(), serde_json::to_vec(&receipt).unwrap())],
            Some(&plan)
        )
        .is_err());
        assert_eq!(
            chain(vec![], Some(&plan)).unwrap()["plan_coverage"]["receipt_missing"],
            1
        );
    }

    #[test]
    fn cli_usage_crosscheck_preserves_missing_and_contradictory_events() {
        let session = json!({"input_tokens":100,"cached_input_tokens":20,"output_tokens":7,"cache_write_input_tokens":0});
        let start = json!({"type":"turn.started"});
        let end = json!({"type":"turn.completed","usage":session});
        assert_eq!(
            compare_cli_usage(&[start.clone(), end.clone()], &session),
            "matched"
        );
        assert_eq!(compare_cli_usage(&[start.clone()], &session), "unavailable");
        let mut bad = end.clone();
        bad["usage"]["output_tokens"] = json!(8);
        assert_eq!(
            compare_cli_usage(&[start.clone(), bad], &session),
            "mismatch"
        );
        let mut missing = end.clone();
        missing["usage"]
            .as_object_mut()
            .unwrap()
            .remove("cache_write_input_tokens");
        assert_eq!(
            compare_cli_usage(&[start.clone(), missing], &session),
            "unavailable"
        );
        assert_eq!(
            compare_cli_usage(&[start.clone(), end.clone(), start, end], &session),
            "inconsistent_turns"
        );
    }

    #[test]
    fn session_policy_checks_approval_and_network_without_inventing_missing_values() {
        let good = json!({"payload":{"approval_policy":"never","sandbox_policy":{"network_access":false},"permission_profile":{"network":"restricted"}}});
        assert_eq!(recorded_policy(&[&good]), "matched");
        let mut exposed = good.clone();
        exposed["payload"]["sandbox_policy"]["network_access"] = json!(true);
        assert_eq!(recorded_policy(&[&exposed]), "inconsistent");
        let mut missing = good.clone();
        missing["payload"]["sandbox_policy"] = Value::Null;
        assert_eq!(recorded_policy(&[&missing]), "unavailable");
        let mut conflict = good.clone();
        conflict["payload"]["permission_profile"]["network"] = json!("enabled");
        assert_eq!(recorded_policy(&[&conflict]), "inconsistent");
    }

    #[test]
    #[ignore = "requires real Bubblewrap, jsonschema and a delegated systemd user scope"]
    fn score_regrade_verifies_artifact_but_not_receipt_provenance() {
        let temp = Scratch::new().unwrap();
        let mut config: Config = serde_json::from_str(include_str!("../examples.json")).unwrap();
        config.repeats = 1;
        config.tiers = vec!["light".into()];
        let challenge_bytes = include_bytes!("../challenges/vliw.json");
        let challenge: Challenge = serde_json::from_slice(challenge_bytes).unwrap();
        let root = temp.0.join("campaign");
        prepare(config, challenge, "solo", &root).unwrap();
        let plan: Plan = load(&root.join("plan.json")).unwrap();
        let cell = &plan.cells[0];
        let plan_hash = hash(&fs::read(root.join("plan.json")).unwrap());
        let challenge_hash = hash(challenge_bytes);
        let source = &plan
            .challenge
            .public_files
            .iter()
            .find(|f| f.path == plan.challenge.candidate)
            .unwrap()
            .text;
        let source_hash = hash(source.as_bytes());
        fs::write(root.join("challenge.json"), challenge_bytes).unwrap();
        fs::write(root.join("source.py"), source).unwrap();
        let receipt = json!({"schema_version":"1.0.0","protocol":"solo-vliw/1.0.0",
            "identity":{"campaign_id":"fixture","cell_id":"m0-light-w0","attempt_id":cell.id,"revision":1,"supersedes_sha256":null,"replacement_of":null},
            "inputs":{"plan_sha256":plan_hash,"challenge_id":"anthropic-vliw","challenge_version":"2.0.0","challenge_sha256":challenge_hash,
                "judge_version":"v2","judge_sha256":plan_hash,"prompt_sha256":plan_hash,"environment_sha256":null,"tool_policy_sha256":plan_hash},
            "model":{"requested":plan.config.models[0].id,"provider":null,"served_model":null,"served_revision":null,"service_tier":null,"precision":null,
                "native_effort":"low","adapter":"codex_exec","adapter_sha256":plan_hash,"harness_sha256":plan_hash,"effective_context_sha256":null},
            "execution":{"state":"completed","started_at":"2026-01-01T00:00:00Z","cutoff_at":"2026-01-01T00:10:00Z","budget_seconds":600,
                "elapsed_ms":600000,"cutoff_overshoot_ms":0,"selected_source_sha256":source_hash,"checkpoint_at":"2026-01-01T00:09:00Z","root_sessions":1,"delegations":0},
            "grading":{"status":"verified","program_sha256":"f4f7aa71cbe2ac149de8476af271f1495f6c9158ace33043c41a9015e2b04b58",
                "cases_passed":17,"cases_total":17,"worst_cycles":147734,"score_evidence_sha256":plan_hash},
            "accounting":{"status":"unknown","lower_usd":null,"upper_usd":null,"rate_snapshot_sha256":null,"usage_evidence_sha256":null,"billed_usd":null},
            "verdict":{"protocol_status":"unverified","comparison_status":"descriptive_only","reasons":["synthetic"]},
            "evidence":[{"kind":"plan","sha256":plan_hash,"locator":"plan.json","access":"restricted"},
                {"kind":"challenge","sha256":challenge_hash,"locator":"challenge.json","access":"restricted"},
                {"kind":"source","sha256":source_hash,"locator":"source.py","access":"restricted"}]});
        let receipt_path = temp.0.join("receipt.json");
        save(&receipt_path, &receipt).unwrap();
        let receipt_dir = temp.0.join("receipts");
        fs::create_dir(&receipt_dir).unwrap();
        save(&receipt_dir.join("original.json"), &receipt).unwrap();
        let mut replacement = receipt.clone();
        replacement["identity"]["attempt_id"] = json!("replacement-1");
        replacement["identity"]["replacement_of"] = json!(cell.id);
        replacement["execution"]["started_at"] = json!("2026-01-01T00:11:00Z");
        replacement["execution"]["checkpoint_at"] = json!("2026-01-01T00:20:00Z");
        replacement["execution"]["cutoff_at"] = json!("2026-01-01T00:21:00Z");
        let target = receipt_dir.join("replacement.json");
        save(&target, &replacement).unwrap();
        let missing = verify_score(
            &target,
            &root,
            &plan_hash,
            &temp.0.join("missing-chain"),
            None,
        )
        .unwrap_err()
        .to_string();
        assert!(missing.contains("full receipt chain"), "{missing}");
        let mut later = replacement.clone();
        later["identity"]["revision"] = json!(2);
        later["identity"]["supersedes_sha256"] = json!(hash(&fs::read(&target).unwrap()));
        let later_path = receipt_dir.join("later.json");
        save(&later_path, &later).unwrap();
        let stale = verify_score(
            &target,
            &root,
            &plan_hash,
            &temp.0.join("stale"),
            Some(&receipt_dir),
        )
        .unwrap_err()
        .to_string();
        assert!(stale.contains("superseded"), "{stale}");
        fs::remove_file(later_path).unwrap();
        let output = temp.0.join("verified");
        let error = verify_score(&target, &root, &plan_hash, &output, Some(&receipt_dir))
            .unwrap_err()
            .to_string();
        assert!(error.contains("artifact grade verified"), "{error}");
        let result: Value = load(&output.join("score-verification.json")).unwrap();
        assert_eq!(result["public_artifact_grade"], "verified");
        assert_eq!(result["receipt_score_status"], "unverified");
        assert_eq!(result["protocol_status"], "unverified");
        fs::write(root.join("source.py"), b"tampered").unwrap();
        assert!(verify_score(
            &target,
            &root,
            &plan_hash,
            &temp.0.join("tampered"),
            Some(&receipt_dir)
        )
        .is_err());
        assert!(!temp.0.join("tampered").exists());
    }
}
