//! Decimal recomputation from retained rate and usage claims; not provider attestation.
use super::*;

const SCALE: u128 = 1_000_000_000_000_000_000;
fn rate(value: &Value) -> Option<u128> {
    let raw = value.as_number()?.to_string();
    let (whole, frac) = raw.split_once('.').unwrap_or((&raw, ""));
    if whole.is_empty()
        || frac.len() > 18
        || !whole
            .bytes()
            .chain(frac.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let left = whole.parse::<u128>().ok()?.checked_mul(SCALE)?;
    let right = if frac.is_empty() {
        0
    } else {
        frac.parse::<u128>()
            .ok()?
            .checked_mul(10u128.pow((18 - frac.len()) as u32))?
    };
    left.checked_add(right)
}
fn decimal(value: u128) -> String {
    // Rates are per million tokens: value is denominated in 10^-24 USD.
    let digits = format!("{value:025}");
    let cut = digits.len() - 24;
    let fraction = digits[cut..].trim_end_matches('0');
    if fraction.is_empty() {
        digits[..cut].to_owned()
    } else {
        format!("{}.{}", &digits[..cut], fraction)
    }
}

fn scaled_usd(text: &str) -> Result<u128> {
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    require(
        !whole.is_empty()
            && fraction.len() <= 24
            && whole
                .bytes()
                .chain(fraction.bytes())
                .all(|c| c.is_ascii_digit()),
        "invalid calculated amount",
    )?;
    let integer = whole
        .parse::<u128>()?
        .checked_mul(10u128.pow(24))
        .ok_or("campaign cost overflow")?;
    let fractional = if fraction.is_empty() {
        0
    } else {
        fraction
            .parse::<u128>()?
            .checked_mul(10u128.pow((24 - fraction.len()) as u32))
            .ok_or("campaign cost overflow")?
    };
    Ok(integer
        .checked_add(fractional)
        .ok_or("campaign cost overflow")?)
}

pub(super) fn campaign_total(costs: &[Value], incomplete_plan: bool) -> Result<Value> {
    if incomplete_plan || costs.is_empty() || costs.iter().any(|c| c["status"] == "unknown") {
        return Ok(json!({"status":"unknown","lower_usd":null,"upper_usd":null}));
    }
    let mut low = 0u128;
    let mut high = Some(0u128);
    for cost in costs {
        low = low
            .checked_add(scaled_usd(
                cost["lower_usd"].as_str().ok_or("missing lower cost")?,
            )?)
            .ok_or("campaign cost overflow")?;
        high = high
            .zip(cost["upper_usd"].as_str())
            .map(|(acc, value)| -> Result<u128> {
                Ok(acc
                    .checked_add(scaled_usd(value)?)
                    .ok_or("campaign cost overflow")?)
            })
            .transpose()?;
    }
    Ok(
        json!({"status":if high == Some(low) {"complete_recorded_usage"} else {"partial_recorded_usage"}, "lower_usd":decimal(low), "upper_usd":high.map(decimal), "underlying_usage_verified":false}),
    )
}

/// Conservatively recompute recognized usage. Missing dimensions never become zero;
/// incomplete observations only produce a lower bound if something was measured.
pub(super) fn calculate(
    usage: &Value,
    prices: &Value,
    requested: &str,
    effort: &str,
) -> Result<Value> {
    let Some(input_rate) = rate(&prices["input_per_million"]) else {
        return Ok(json!({"status":"unknown","reason":"unusable_rate"}));
    };
    let Some(cached_rate) = rate(&prices["cached_per_million"]) else {
        return Ok(json!({"status":"unknown","reason":"unusable_rate"}));
    };
    let Some(output_rate) = rate(&prices["output_per_million"]) else {
        return Ok(json!({"status":"unknown","reason":"unusable_rate"}));
    };
    let Some(contexts) = usage["contexts"].as_array() else {
        return Ok(json!({"status":"unknown","reason":"missing_contexts"}));
    };
    require(contexts.len() <= 64, "too many usage contexts")?;
    let mut ids = BTreeSet::new();
    let mut total = 0u128;
    let mut observed = false;
    let mut complete =
        contexts.len() == 1 && usage["settings_valid"] == true && usage["usage_complete"] == true;
    for c in contexts {
        let Some(id) = c["id"].as_str().filter(|id| !id.is_empty()) else {
            return Ok(json!({"status":"unknown","reason":"unidentified_context"}));
        };
        require(ids.insert(id), "duplicate usage context")?;
        if c["model"] != requested || c["effort"] != effort {
            return Ok(json!({"status":"unknown","reason":"usage_identity_mismatch"}));
        }
        complete &= c["parent"].is_null()
            && c["model"] == requested
            && c["effort"] == effort
            && c["settings_consistent"] != false
            && c["complete"] == true
            && c["spawn_calls"] == 0;
        let u = &c["usage"];
        let (input, cached, output) = (
            u["input_tokens"].as_u64(),
            u["cached_input_tokens"].as_u64(),
            u["output_tokens"].as_u64(),
        );
        complete &= input.is_some()
            && cached.is_some()
            && output.is_some()
            && u["cache_write_input_tokens"].as_u64() == Some(0);
        if let (Some(i), Some(cached)) = (input, cached) {
            require(cached <= i, "cached tokens exceed input tokens")?;
            total = total
                .checked_add(
                    ((i - cached) as u128)
                        .checked_mul(input_rate)
                        .ok_or("cost arithmetic overflow")?,
                )
                .and_then(|n| n.checked_add((cached as u128).checked_mul(cached_rate)?))
                .ok_or("cost arithmetic overflow")?;
            observed = true;
        } else if let Some(i) = input {
            total = total
                .checked_add(
                    (i as u128)
                        .checked_mul(input_rate.min(cached_rate))
                        .ok_or("cost arithmetic overflow")?,
                )
                .ok_or("cost arithmetic overflow")?;
            observed = true;
        }
        if let Some(o) = output {
            total = total
                .checked_add(
                    (o as u128)
                        .checked_mul(output_rate)
                        .ok_or("cost arithmetic overflow")?,
                )
                .ok_or("cost arithmetic overflow")?;
            observed = true;
        }
    }
    if !observed {
        return Ok(json!({"status":"unknown","reason":"no_usable_usage"}));
    }
    let lower = decimal(total);
    Ok(
        json!({"status":if complete {"complete_recorded_usage"} else {"partial_recorded_usage"}, "lower_usd":lower,
        "upper_usd":if complete {Some(lower.clone())} else {None}, "underlying_usage_verified":false,
        "reason":"Arithmetic uses retained session claims; provider coverage and rate provenance are not independently established."}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn prices() -> Value {
        json!({"input_per_million":2,"cached_per_million":0.1,"output_per_million":10})
    }
    fn usage() -> Value {
        json!({"settings_valid":true,"usage_complete":true,"contexts":[{"id":"root","parent":null,"model":"m","effort":"low","complete":true,"spawn_calls":0,"usage":{"input_tokens":100,"cached_input_tokens":50,"output_tokens":10,"cache_write_input_tokens":0}}]})
    }
    #[test]
    fn exact_and_partial_costs_preserve_unknowns() {
        let exact = calculate(&usage(), &prices(), "m", "low").unwrap();
        assert_eq!(exact["status"], "complete_recorded_usage");
        assert_eq!(exact["lower_usd"], "0.000205");
        let mut partial = usage();
        partial["contexts"][0]["complete"] = json!(false);
        partial["contexts"][0]["usage"]["cached_input_tokens"] = Value::Null;
        let bounded = calculate(&partial, &prices(), "m", "low").unwrap();
        assert_eq!(bounded["lower_usd"], "0.00011");
        assert_eq!(bounded["upper_usd"], Value::Null);
        let mut missing_cache_write = usage();
        missing_cache_write["contexts"][0]["usage"]
            .as_object_mut()
            .unwrap()
            .remove("cache_write_input_tokens");
        assert_eq!(
            calculate(&missing_cache_write, &prices(), "m", "low").unwrap()["status"],
            "partial_recorded_usage"
        );
        assert_eq!(
            calculate(&usage(), &Value::Null, "m", "low").unwrap()["status"],
            "unknown"
        );
        assert_eq!(
            calculate(&json!({}), &prices(), "m", "low").unwrap()["status"],
            "unknown"
        );
    }
    #[test]
    fn duplicate_sessions_and_impossible_cache_are_rejected() {
        let mut u = usage();
        let c = u["contexts"][0].clone();
        u["contexts"].as_array_mut().unwrap().push(c);
        assert!(calculate(&u, &prices(), "m", "low").is_err());
        let mut u = usage();
        u["contexts"][0]["usage"]["cached_input_tokens"] = json!(101);
        assert!(calculate(&u, &prices(), "m", "low").is_err());
    }

    #[test]
    fn campaign_cost_includes_replacements_and_preserves_incomplete_cost() {
        let a = json!({"status":"complete_recorded_usage","lower_usd":"0.1","upper_usd":"0.1"});
        let replacement =
            json!({"status":"partial_recorded_usage","lower_usd":"0.2","upper_usd":null});
        let total = campaign_total(&[a.clone(), replacement], false).unwrap();
        assert_eq!(total["lower_usd"], "0.3");
        assert_eq!(total["upper_usd"], Value::Null);
        assert_eq!(
            campaign_total(&[a.clone()], true).unwrap()["status"],
            "unknown"
        );
        assert_eq!(
            campaign_total(&[a, json!({"status":"unknown"})], false).unwrap()["status"],
            "unknown"
        );
    }
}
