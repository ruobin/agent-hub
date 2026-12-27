//! How much of each plan's limits is used. The agents' own programs tell, without a prompt, so we never
//! touch a login.

use crate::hub::Hub;
use crate::model::{Limit, Provider, Usage, now, seconds};
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::time::Duration;
use tokio::time::{Instant, timeout};

const TIMEOUT: Duration = Duration::from_secs(25);
/// Each look starts a program for some seconds, so an answer serves everyone for a while.
const KEEP: Duration = Duration::from_secs(150);
const KEEP_FAILURE: Duration = Duration::from_secs(600);
/// Even if the user asks.
const KEEP_FRESH: Duration = Duration::from_secs(20);

const DAY: i64 = 24 * 60;
const ALL: [Provider; 3] = [Provider::Claude, Provider::Codex, Provider::Antigravity];

/// What was found last. `None` for a program that is not installed.
pub(crate) struct Known {
    usage: Option<Usage>,
    failed: bool,
    at: Instant,
}

pub(crate) type Cache = tokio::sync::Mutex<[Option<Known>; 3]>;

impl Hub {
    /// One entry for each installed agent, the biggest plan first. `fresh` is for a user who asks to look again.
    pub async fn usage(&self, fresh: bool) -> Vec<Usage> {
        let mut known = self.usage.lock().await;
        let [a, b, c] = &mut *known;
        let one = |provider, known| self.look(provider, known, fresh);
        tokio::join!(one(ALL[0], a), one(ALL[1], b), one(ALL[2], c));
        let mut all: Vec<_> = known.iter().flatten().filter_map(|k| k.usage.clone()).collect();
        all.sort_by_key(|u| std::cmp::Reverse(size(u)));
        all
    }

    async fn look(&self, provider: Provider, known: &mut Option<Known>, fresh: bool) {
        if let Some(known) = known {
            let keep = match (fresh, known.failed) {
                (true, _) => KEEP_FRESH,
                (_, true) => KEEP_FAILURE,
                _ => KEEP,
            };
            if known.at.elapsed() < keep {
                return;
            }
        }
        let found = match timeout(TIMEOUT, self.providers.usage(provider)).await {
            Ok(found) => found,
            Err(_) => Err(anyhow::anyhow!("no answer within {} seconds", TIMEOUT.as_secs())),
        };
        let failed = found.is_err();
        let usage = match found {
            Ok(usage) => Some(usage),
            Err(e) if not_installed(&e) => None,
            Err(e) => {
                tracing::info!("cannot read the usage of {}: {e:#}", provider.as_str());
                // The last numbers still help.
                let old = known.take().and_then(|k| k.usage);
                let old =
                    old.unwrap_or(Usage { provider, plan: None, limits: vec![], checked_at: 0, error: None });
                Some(Usage { error: Some(format!("{e:#}")), ..old })
            }
        };
        *known = Some(Known { usage, failed, at: Instant::now() });
    }
}

/// How big a plan is, roughly by its price. The same name can mean different things: Codex's Pro is like
/// Claude's Max, and its Plus like Claude's Pro.
fn size(u: &Usage) -> u8 {
    // Antigravity does not name its plan, and a plan we do not know is probably paid.
    const USUAL: u8 = 2;
    let Some(plan) = u.plan.as_ref().map(|p| p.to_lowercase()) else { return USUAL };
    let has = |names: &[&str]| names.iter().any(|n| plan.contains(n));
    match u.provider {
        _ if has(&["free"]) => 0,
        Provider::Codex if plan == "go" => 1,
        Provider::Codex if plan.starts_with("pro") => 4,
        _ if has(&["max", "ultra"]) => 4,
        _ if has(&["team", "business", "enterprise"]) => 3,
        _ => USUAL,
    }
}

fn not_installed(e: &anyhow::Error) -> bool {
    let missing = |io: &std::io::Error| io.kind() == std::io::ErrorKind::NotFound;
    e.chain().any(|c| c.downcast_ref().is_some_and(missing))
}

fn usage(provider: Provider, plan: Option<&str>, limits: Vec<Limit>) -> Usage {
    let plan = plan.filter(|p| !p.is_empty()).map(|p| p[..1].to_uppercase() + &p[1..]);
    Usage { provider, plan, limits, checked_at: now(), error: None }
}

/// The answer to `get_usage`.
pub fn claude(v: &Value) -> Result<Usage> {
    let limits = &v["rate_limits"];
    let main = [("five_hour", 5 * 60), ("seven_day", 7 * DAY)].into_iter().filter_map(|(key, minutes)| {
        let l = &limits[key];
        let used = l["utilization_precise"].as_f64().or(l["utilization"].as_f64())?;
        Some(Limit {
            main: true,
            name: None,
            minutes,
            used,
            resets_at: l["resets_at"].as_str().and_then(seconds),
        })
    });
    let scoped = limits["limits"].as_array().into_iter().flatten().filter_map(|l| {
        Some(Limit {
            main: false,
            name: Some(l["scope"]["model"]["display_name"].as_str()?.to_owned()),
            minutes: if l["group"] == "session" { 5 * 60 } else { 7 * DAY },
            used: l["percent_precise"].as_f64().or(l["percent"].as_f64())?,
            resets_at: l["resets_at"].as_str().and_then(seconds),
        })
    });
    let all: Vec<_> = main.chain(scoped).collect();
    // Also after a failed look by Claude itself.
    if all.is_empty() && v["rate_limits_available"] == true {
        bail!("Claude could not get its limits");
    }
    Ok(usage(Provider::Claude, v["subscription_type"].as_str(), all))
}

/// The answer to `account/rateLimits/read`.
pub fn codex(v: &Value) -> Result<Usage> {
    let own = &v["rateLimits"];
    let of = |l: &Value, main: bool| -> Vec<Limit> {
        let one = |key: &str| {
            Some(Limit {
                main,
                name: if main {
                    None
                } else {
                    l["limitName"].as_str().or(l["limitId"].as_str()).map(str::to_owned)
                },
                minutes: l[key]["windowDurationMins"].as_i64()?,
                used: l[key]["usedPercent"].as_f64()?,
                resets_at: l[key]["resetsAt"].as_i64(),
            })
        };
        let mut both: Vec<_> = ["primary", "secondary"].into_iter().filter_map(one).collect();
        both.sort_by_key(|l| l.minutes);
        both
    };
    let mut limits = of(own, true);
    for (id, other) in v["rateLimitsByLimitId"].as_object().into_iter().flatten() {
        if own["limitId"] != id.as_str() {
            limits.extend(of(other, false));
        }
    }
    Ok(usage(Provider::Codex, own["planType"].as_str(), limits))
}

/// What `agy usage --json` prints.
pub fn antigravity(printed: &str) -> Result<Usage> {
    let line = printed
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with('{'))
        .context("Antigravity printed no answer")?;
    let v: Value = serde_json::from_str(line).context("Antigravity's answer is not JSON")?;
    if v["status"] != "SUCCESS" {
        bail!("Antigravity answered {}", v["status"]);
    }
    let groups = v["command"]["data"]["groups"].as_array().context("Antigravity named no limits")?;
    // Its own models. Those of others have a limit apart.
    let own =
        groups.iter().position(|g| g["name"].as_str().is_some_and(|n| n.contains("Gemini"))).unwrap_or(0);
    let mut limits = Vec::new();
    for (n, group) in groups.iter().enumerate() {
        for l in group["buckets"].as_array().into_iter().flatten() {
            let minutes = match l["window"].as_str() {
                Some("5h") => 5 * 60,
                Some("weekly") => 7 * DAY,
                _ => continue,
            };
            let Some(left) = l["remaining_fraction"].as_f64() else { continue };
            limits.push(Limit {
                main: n == own,
                name: group["name"].as_str().map(str::to_owned),
                minutes,
                used: ((1. - left) * 100.).clamp(0., 100.),
                resets_at: l["reset_time"].as_str().and_then(seconds),
            });
        }
    }
    limits.sort_by_key(|l| (!l.main, l.minutes));
    Ok(usage(Provider::Antigravity, None, limits))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn short(u: Usage) -> Vec<(bool, i64, i64, Option<i64>)> {
        u.limits.iter().map(|l| (l.main, l.minutes, l.used.round() as i64, l.resets_at)).collect()
    }

    #[test]
    fn bigger_plans_come_first_and_free_ones_last() {
        use Provider::*;
        let size = |provider, plan| size(&usage(provider, plan, vec![]));
        let order = [
            size(Codex, Some("free")),
            size(Codex, Some("go")),
            size(Antigravity, None),
            size(Claude, Some("team")),
            size(Claude, Some("max")),
        ];
        assert!(order.is_sorted_by(|a, b| a < b), "{order:?}");
        assert_eq!(size(Claude, Some("pro")), size(Codex, Some("plus")));
        assert_eq!(size(Claude, Some("max")), size(Codex, Some("pro")));
    }

    // The answers are cut down from real ones of 2026-12-27.
    #[test]
    fn reads_what_each_agent_answers() {
        let at = "2026-12-27T10:50:00+00:00";
        let scope = json!({ "model": { "id": null, "display_name": "Fable" } });
        let u = claude(&json!({ "subscription_type": "max", "rate_limits_available": true, "rate_limits": {
            "five_hour": { "utilization": 39, "utilization_precise": 38.1, "resets_at": at },
            "seven_day": { "utilization": 38, "resets_at": null }, "seven_day_opus": null,
            "limits": [{ "group": "session", "percent": 39, "scope": null },
                       { "group": "weekly", "percent": 3, "resets_at": at, "scope": scope }] } }))
        .unwrap();
        assert_eq!(u.plan.as_deref(), Some("Max"));
        let reset = Some(1798368600);
        assert_eq!(short(u), [(true, 300, 38, reset), (true, 10080, 38, None), (false, 10080, 3, reset)]);
        assert!(claude(&json!({ "rate_limits_available": true, "rate_limits": null })).is_err());
        assert!(claude(&json!({ "rate_limits_available": false })).unwrap().limits.is_empty());

        let window = |used: i64, minutes: i64| json!({ "usedPercent": used, "windowDurationMins": minutes, "resetsAt": 9 });
        let own = json!({ "limitId": "codex", "primary": window(57, 43200), "secondary": null, "planType": "free" });
        let other = json!({ "limitId": "x", "limitName": "X", "primary": window(1, 10080), "secondary": window(2, 300) });
        let u = codex(&json!({ "rateLimits": own, "rateLimitsByLimitId": { "codex": own, "x": other } }))
            .unwrap();
        assert_eq!(
            short(u),
            [(true, 43200, 57, Some(9)), (false, 300, 2, Some(9)), (false, 10080, 1, Some(9))]
        );

        let bucket = |window: &str, left: f64| json!({ "window": window, "remaining_fraction": left });
        let answer = json!({ "status": "SUCCESS", "command": { "data": { "groups": [
            { "name": "Claude and GPT models", "buckets": [bucket("weekly", 1.)] },
            { "name": "Gemini Models", "buckets": [bucket("weekly", 0.79), bucket("5h", 0.63)] }] } } });
        let u = antigravity(&format!("a log line\n{answer}\n")).unwrap();
        assert_eq!(short(u), [(true, 300, 37, None), (true, 10080, 21, None), (false, 10080, 0, None)]);
        assert!(antigravity("not signed in").is_err());
    }
}
