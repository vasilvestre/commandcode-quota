//! Command Code subscription usage API client and local credential lookup.
//!
//! The quota windows come from the CLI billing routes:
//! `GET https://api.commandcode.ai/alpha/billing/credits` and
//! `GET https://api.commandcode.ai/alpha/billing/subscriptions`.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::Value;

pub const API_BASE: &str = "https://api.commandcode.ai";
const USER_AGENT: &str = "commandcode-quota/0.1";

/// The three Command Code quota windows: 5-hour, week and plan month.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Usage {
    pub rolling: Meter,
    pub weekly: Meter,
    pub monthly: Meter,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Meter {
    pub status: String,
    pub percent: u8,
    pub resets_at: String,
}

impl Meter {
    /// Used share is capped to 0..=100 for display.
    pub fn used(&self) -> u8 {
        self.percent.min(100)
    }

    pub fn remaining(&self) -> u8 {
        100u8.saturating_sub(self.used())
    }

    pub fn rate_limited(&self) -> bool {
        self.status == "rate-limited"
    }

    pub fn resets_at(&self) -> Option<DateTime<Utc>> {
        DateTime::parse_from_rfc3339(&self.resets_at)
            .ok()
            .map(|d| d.with_timezone(&Utc))
    }

    /// Seconds until the meter resets. Negative when the reset time has passed.
    pub fn reset_in_secs(&self) -> Option<i64> {
        self.resets_at().map(|at| (at - Utc::now()).num_seconds())
    }
}

/// Why a usage request failed. Callers format the text in their own language.
#[derive(Debug, Clone, PartialEq)]
pub enum FetchError {
    /// The request failed.
    Network(String),
    /// Reading the response body failed.
    Body(String),
    /// HTTP 401.
    Refused,
    /// HTTP 403.
    NoSubscription,
    /// Any other HTTP status.
    UnexpectedStatus(u16),
    BadJson(String),
}

/// The Command Code key found on this machine and the place it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundKey {
    pub key: String,
    pub source: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct CreditsData {
    #[serde(default)]
    monthly_credits: f64,
    #[serde(default)]
    purchased_credits: f64,
    #[serde(default)]
    free_credits: f64,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Window {
    #[serde(default)]
    used: f64,
    #[serde(default)]
    cap: f64,
    #[serde(default)]
    exceeded: bool,
    #[serde(default)]
    reset_at: Option<Value>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct WindowLimits {
    #[serde(default)]
    five_hour: Window,
    #[serde(default)]
    weekly: Window,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Moat {
    #[serde(default)]
    current_period_end: Option<Value>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct CreditsEnvelope {
    #[serde(default)]
    credits: CreditsData,
    #[serde(default)]
    window_limits: WindowLimits,
    #[serde(default)]
    moat: Option<Moat>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Subscription {
    #[serde(default)]
    status: String,
    #[serde(default)]
    plan_id: Option<String>,
    #[serde(default)]
    current_period_end: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SubscriptionEnvelope {
    #[serde(default)]
    data: Option<Subscription>,
}

#[derive(Debug, Deserialize, Default)]
struct Summary {
    #[serde(default, rename = "totalCost")]
    total_cost: f64,
}

/// Plan monthly credit pools, matching the Command Code CLI table.
fn plan_monthly_credits(plan_id: &str) -> Option<f64> {
    const PLANS: &[(&str, f64)] = &[
        ("individual-go", 10.0),
        ("individual-go-v1", 10.0),
        ("individual-goat", 70.0),
        ("individual-pro", 30.0),
        ("individual-pro-v1", 80.0),
        ("individual-provider", 15.0),
        ("individual-max", 150.0),
        ("individual-ultra", 300.0),
        ("teams-pro", 40.0),
    ];
    let normalized = plan_id.to_ascii_lowercase().replace('_', "-");
    PLANS
        .iter()
        .filter(|(prefix, _)| normalized.starts_with(prefix))
        .max_by_key(|(prefix, _)| prefix.len())
        .map(|(_, credits)| *credits)
}

fn value_to_timestamp(value: &Value) -> String {
    match value {
        Value::Number(number) => {
            let raw = number.as_f64().unwrap_or(0.0);
            let ms = if raw > 0.0 && raw < 1e12 {
                raw * 1000.0
            } else {
                raw
            };
            DateTime::<Utc>::from_timestamp_millis(ms as i64)
                .map(|at| at.to_rfc3339_opts(SecondsFormat::Secs, true))
                .unwrap_or_default()
        }
        Value::String(text) => {
            let trimmed = text.trim();
            DateTime::parse_from_rfc3339(trimmed)
                .map(|at| {
                    at.with_timezone(&Utc)
                        .to_rfc3339_opts(SecondsFormat::Secs, true)
                })
                .unwrap_or_else(|_| trimmed.to_string())
        }
        _ => String::new(),
    }
}

fn meter(percent: f64, exceeded: bool, resets_at: String) -> Meter {
    let finite = if percent.is_finite() { percent } else { 0.0 };
    Meter {
        status: if exceeded || finite >= 100.0 {
            "rate-limited".into()
        } else {
            "ok".into()
        },
        // Floor so a nearly full window does not read 100 % before it is limited.
        percent: finite.clamp(0.0, 100.0).floor() as u8,
        resets_at,
    }
}

fn window_meter(window: &Window) -> Meter {
    let percent = if window.cap > 0.0 {
        window.used.max(0.0) / window.cap * 100.0
    } else {
        0.0
    };
    let resets_at = window
        .reset_at
        .as_ref()
        .map(value_to_timestamp)
        .unwrap_or_default();
    meter(percent, window.exceeded, resets_at)
}

pub fn parse_usage(
    credits_body: &str,
    subscription_body: Option<&str>,
    summary_body: Option<&str>,
) -> Result<Usage, FetchError> {
    let credits: CreditsEnvelope =
        serde_json::from_str(credits_body).map_err(|err| FetchError::BadJson(err.to_string()))?;
    let subscription: Option<Subscription> = subscription_body
        .and_then(|body| serde_json::from_str::<SubscriptionEnvelope>(body).ok())
        .and_then(|envelope| envelope.data);
    let summary: Option<Summary> =
        summary_body.and_then(|body| serde_json::from_str::<Summary>(body).ok());

    let monthly_remaining = credits.credits.monthly_credits.max(0.0);
    let purchased = credits.credits.purchased_credits.max(0.0);
    let free = credits.credits.free_credits.max(0.0);
    let total_remaining = monthly_remaining + purchased + free;

    let active_plan_credits = subscription
        .as_ref()
        .filter(|sub| sub.status == "active")
        .and_then(|sub| sub.plan_id.as_deref())
        .and_then(plan_monthly_credits);

    let monthly_percent = if let Some(plan_credits) = active_plan_credits {
        let pool = plan_credits.max(monthly_remaining) + purchased + free;
        let used = (pool - total_remaining).max(0.0);
        if pool > 0.0 { used / pool * 100.0 } else { 0.0 }
    } else {
        let total_cost = summary.map(|data| data.total_cost.max(0.0)).unwrap_or(0.0);
        let pool = total_cost + total_remaining;
        if pool > 0.0 {
            total_cost / pool * 100.0
        } else {
            0.0
        }
    };
    let monthly_resets_at = subscription
        .and_then(|sub| sub.current_period_end)
        .or_else(|| {
            credits
                .moat
                .as_ref()
                .and_then(|moat| moat.current_period_end.as_ref())
                .map(value_to_timestamp)
        })
        .unwrap_or_default();

    Ok(Usage {
        rolling: window_meter(&credits.window_limits.five_hour),
        weekly: window_meter(&credits.window_limits.weekly),
        monthly: meter(monthly_percent, false, monthly_resets_at),
    })
}

/// Fetch the current Command Code quota meters with the account API key.
pub fn fetch(key: &str) -> Result<Usage, FetchError> {
    fetch_from(API_BASE, key)
}

fn fetch_from(base_url: &str, key: &str) -> Result<Usage, FetchError> {
    let base = base_url.trim_end_matches('/');
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(20)))
        // Without this, ureq 3 turns 4xx and 5xx into a transport error.
        .http_status_as_error(false)
        .build()
        .new_agent();
    let credits_body = get_body(&agent, &format!("{base}/alpha/billing/credits"), key)?;
    // Subscription and summary are secondary routes. If one fails, fall back
    // to the usage summary or the moat reset time from the credits response.
    let subscription_body =
        get_body(&agent, &format!("{base}/alpha/billing/subscriptions"), key).ok();
    let has_plan = subscription_body
        .as_deref()
        .and_then(|body| serde_json::from_str::<SubscriptionEnvelope>(body).ok())
        .and_then(|envelope| envelope.data)
        .filter(|sub| sub.status == "active")
        .and_then(|sub| sub.plan_id)
        .and_then(|plan_id| plan_monthly_credits(&plan_id))
        .is_some();
    let summary_body = if has_plan {
        None
    } else {
        get_body(&agent, &format!("{base}/alpha/usage/summary"), key).ok()
    };
    parse_usage(
        &credits_body,
        subscription_body.as_deref(),
        summary_body.as_deref(),
    )
}

fn get_body(agent: &ureq::Agent, url: &str, key: &str) -> Result<String, FetchError> {
    let mut response = agent
        .get(url)
        .header("Authorization", format!("Bearer {key}"))
        .header("Accept", "application/json")
        .header("User-Agent", USER_AGENT)
        .call()
        .map_err(|err| FetchError::Network(err.to_string()))?;
    let status = response.status().as_u16();
    let body = response
        .body_mut()
        .read_to_string()
        .map_err(|err| FetchError::Body(err.to_string()))?;
    if status != 200 {
        return Err(match status {
            401 => FetchError::Refused,
            403 => FetchError::NoSubscription,
            code => FetchError::UnexpectedStatus(code),
        });
    }
    Ok(body)
}

/// Returns the Command Code key from `COMMAND_CODE_API_KEY`, then from the
/// CLI auth file `~/.commandcode/auth.json`.
pub fn find_key() -> Option<FoundKey> {
    if let Ok(raw) = std::env::var("COMMAND_CODE_API_KEY") {
        let key = raw.trim();
        if !key.is_empty() {
            return Some(FoundKey {
                key: key.to_string(),
                source: "COMMAND_CODE_API_KEY".into(),
            });
        }
    }
    for path in auth_paths() {
        if let Some(key) = key_from_auth_json(&path) {
            return Some(FoundKey {
                key,
                source: path.display().to_string(),
            });
        }
    }
    None
}

fn auth_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for var in ["HOME", "USERPROFILE"] {
        if let Some(home) = std::env::var_os(var) {
            let path = PathBuf::from(home).join(".commandcode").join("auth.json");
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
    }
    paths
}

fn key_from_auth_json(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let json: Value = serde_json::from_str(&text).ok()?;
    let key = json.get("apiKey").and_then(Value::as_str)?.trim();
    (!key.is_empty()).then(|| key.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    const CREDITS_BODY: &str = r#"{
        "credits": {
            "belowThreshold": false,
            "creditThreshold": 0,
            "monthlyCredits": 63.8162537613,
            "purchasedCredits": 0,
            "freeCredits": 0
        },
        "windowLimits": {
            "limited": true,
            "exceeded": null,
            "fiveHour": {"used": 2.899738632, "cap": 14, "exceeded": false, "resetAt": 1798076043000},
            "weekly": {"used": 6.1837462387, "cap": 35, "exceeded": false, "resetAt": 1798624425137}
        },
        "moat": {"currentPeriodEnd": 1800697780000}
    }"#;
    const SUBSCRIPTION_BODY: &str = r#"{
        "success": true,
        "data": {
            "status": "active",
            "planId": "individual-goat",
            "currentPeriodEnd": "2027-01-23T09:52:55.000Z"
        }
    }"#;

    fn serve(responses: Vec<(u16, &'static str)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for (status, body) in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                }
                let response = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).unwrap();
                stream.flush().unwrap();
            }
        });
        format!("http://{addr}")
    }

    #[test]
    fn parses_the_documented_usage_response() {
        let base = serve(vec![(200, CREDITS_BODY), (200, SUBSCRIPTION_BODY)]);
        let usage = fetch_from(&base, "test_key").unwrap();
        assert_eq!(usage.rolling.used(), 20);
        assert_eq!(usage.weekly.used(), 17);
        assert_eq!(usage.monthly.used(), 8);
        assert!(usage.rolling.resets_at().is_some());
        assert!(usage.weekly.resets_at().is_some());
        assert_eq!(
            usage.monthly.resets_at().unwrap().to_rfc3339(),
            "2027-01-23T09:52:55+00:00"
        );
        assert!(!usage.rolling.rate_limited());
    }

    #[test]
    fn falls_back_to_the_summary_without_an_active_plan() {
        let credits = r#"{
            "credits": {"monthlyCredits": 90, "purchasedCredits": 0, "freeCredits": 0},
            "windowLimits": {}
        }"#;
        let summary = r#"{"totalCost": 10}"#;
        let usage = parse_usage(credits, None, Some(summary)).unwrap();
        assert_eq!(usage.monthly.used(), 10);
    }

    #[test]
    fn full_or_exceeded_windows_are_rate_limited() {
        let credits = r#"{
            "credits": {"monthlyCredits": 0},
            "windowLimits": {
                "fiveHour": {"used": 14, "cap": 14, "exceeded": false},
                "weekly": {"used": 1, "cap": 35, "exceeded": true}
            }
        }"#;
        let usage = parse_usage(credits, Some(SUBSCRIPTION_BODY), None).unwrap();
        assert_eq!(usage.rolling.used(), 100);
        assert!(usage.rolling.rate_limited());
        assert!(usage.weekly.rate_limited());
        assert_eq!(usage.monthly.used(), 100);
        assert!(usage.monthly.rate_limited());
    }

    #[test]
    fn plan_lookup_uses_the_longest_prefix() {
        assert_eq!(plan_monthly_credits("individual-go"), Some(10.0));
        assert_eq!(plan_monthly_credits("individual-goat"), Some(70.0));
        assert_eq!(plan_monthly_credits("individual-pro"), Some(30.0));
        assert_eq!(plan_monthly_credits("individual-pro-v1"), Some(80.0));
        assert_eq!(plan_monthly_credits("individual-provider"), Some(15.0));
        assert_eq!(plan_monthly_credits("individual-max"), Some(150.0));
        assert_eq!(plan_monthly_credits("teams-pro"), Some(40.0));
        assert_eq!(plan_monthly_credits("unknown-plan"), None);
    }

    #[test]
    fn maps_http_statuses_to_error_variants() {
        assert_eq!(
            fetch_from(&serve(vec![(401, "{}")]), "key"),
            Err(FetchError::Refused)
        );
        assert_eq!(
            fetch_from(&serve(vec![(403, "{}")]), "key"),
            Err(FetchError::NoSubscription)
        );
        assert_eq!(
            fetch_from(&serve(vec![(501, "{}")]), "key"),
            Err(FetchError::UnexpectedStatus(501))
        );
        assert!(matches!(
            fetch_from(&serve(vec![(200, "not json")]), "key"),
            Err(FetchError::BadJson(_))
        ));
    }

    #[test]
    fn reads_key_from_cli_auth_file() {
        let path = std::env::temp_dir().join(format!(
            "commandcode-quota-auth-{}.json",
            std::process::id()
        ));
        fs::write(
            &path,
            r#"{"apiKey":"cc_test_key","userName":"vasilvestre"}"#,
        )
        .unwrap();
        assert_eq!(key_from_auth_json(&path).as_deref(), Some("cc_test_key"));
        fs::write(&path, r#"{"apiKey":"  "}"#).unwrap();
        assert_eq!(key_from_auth_json(&path), None);
        let _ = fs::remove_file(&path);
    }
}
