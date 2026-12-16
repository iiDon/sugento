//! How much of each subscription is used up.
//!
//! Claude Code and Codex keep their sign-in in a file in the home folder.
//! With the user's OK (a switch in the settings), Sugento reads that file
//! and asks the tool's own service how full the plan's limits are. The
//! sign-in is sent only to the service that issued it, never stored and
//! never shown.

use std::path::PathBuf;
use std::process::Stdio;

use serde_json::Value;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

/// One limit of a plan, such as "5 hours" or "Week".
#[derive(Debug, Clone)]
pub struct Meter {
    pub label: String,
    /// How full it is, 0 to 100.
    pub percent: f32,
    /// When it empties again, in seconds since 1970.
    pub resets: Option<u64>,
}

/// What one tool's subscription looks like right now.
#[derive(Debug, Clone)]
pub struct ToolUsage {
    pub tool: &'static str,
    pub plan: String,
    pub meters: Vec<Meter>,
    /// Shown instead of the meters when they could not be read.
    pub note: Option<String>,
}

/// Reads every subscription that is signed in on this computer.
pub async fn fetch() -> Vec<ToolUsage> {
    let mut all = Vec::new();
    if let Some(usage) = claude().await {
        all.push(usage);
    }
    if let Some(usage) = codex().await {
        all.push(usage);
    }
    all
}

fn home(path: &str) -> Option<PathBuf> {
    Some(dirs::home_dir()?.join(path))
}

async fn read_json(path: &str) -> Option<Value> {
    // A tiny file, so reading it straight away is fine.
    let text = std::fs::read_to_string(home(path)?).ok()?;
    serde_json::from_str(&text).ok()
}

/// Asks a service for JSON. The headers go to `curl` through its input,
/// not its command line, so no other program can see the sign-in.
async fn get(url: &str, headers: &[String]) -> Result<Value, String> {
    let mut config = format!("url = \"{url}\"\nsilent\nfail\nmax-time = 20\n");
    for header in headers {
        config.push_str(&format!("header = \"{}\"\n", header.replace('"', "")));
    }
    let mut command = Command::new("curl");
    command
        .args(["-K", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    let mut child = command.spawn().map_err(|error| error.to_string())?;
    if let Some(mut input) = child.stdin.take() {
        input
            .write_all(config.as_bytes())
            .await
            .map_err(|error| error.to_string())?;
    }
    let output = child
        .wait_with_output()
        .await
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err("no answer".to_owned());
    }
    serde_json::from_slice(&output.stdout).map_err(|error| error.to_string())
}

fn expired(tool: &str) -> Option<String> {
    Some(format!(
        "Could not read it. Open {tool} once to renew the sign-in."
    ))
}

async fn claude() -> Option<ToolUsage> {
    let login = read_json(".claude/.credentials.json").await?;
    let login = &login["claudeAiOauth"];
    let token = login["accessToken"].as_str()?;
    let plan = login["subscriptionType"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let answer = get(
        "https://api.anthropic.com/api/oauth/usage",
        &[
            format!("Authorization: Bearer {token}"),
            "anthropic-beta: oauth-2025-04-20".to_owned(),
            "User-Agent: sugento".to_owned(),
        ],
    )
    .await;
    let Ok(answer) = answer else {
        return Some(ToolUsage {
            tool: "Claude",
            plan,
            meters: Vec::new(),
            note: expired("Claude Code"),
        });
    };
    let mut meters = Vec::new();
    for (key, label) in [
        ("five_hour", "5 hours"),
        ("seven_day", "Week"),
        ("seven_day_opus", "Week, Opus"),
        ("seven_day_sonnet", "Week, Sonnet"),
    ] {
        let Some(percent) = answer[key]["utilization"].as_f64() else {
            continue;
        };
        meters.push(Meter {
            label: label.to_owned(),
            percent: percent as f32,
            resets: answer[key]["resets_at"].as_str().and_then(iso_seconds),
        });
    }
    Some(ToolUsage {
        tool: "Claude",
        plan,
        meters,
        note: None,
    })
}

async fn codex() -> Option<ToolUsage> {
    let login = read_json(".codex/auth.json").await?;
    let token = login["tokens"]["access_token"].as_str()?;
    let account = login["tokens"]["account_id"].as_str().unwrap_or_default();
    let answer = get(
        "https://chatgpt.com/backend-api/wham/usage",
        &[
            format!("Authorization: Bearer {token}"),
            format!("chatgpt-account-id: {account}"),
            "User-Agent: sugento".to_owned(),
        ],
    )
    .await;
    let Ok(answer) = answer else {
        return Some(ToolUsage {
            tool: "Codex",
            plan: String::new(),
            meters: Vec::new(),
            note: expired("Codex"),
        });
    };
    let mut meters = Vec::new();
    for key in ["primary_window", "secondary_window"] {
        let window = &answer["rate_limit"][key];
        let Some(percent) = window["used_percent"].as_f64() else {
            continue;
        };
        let hours = window["limit_window_seconds"].as_u64().unwrap_or(0) / 3600;
        let label = match hours {
            0 => "Limit".to_owned(),
            1..=23 => format!("{hours} hours"),
            24..=239 => "Week".to_owned(),
            _ => "Month".to_owned(),
        };
        meters.push(Meter {
            label,
            percent: percent as f32,
            resets: window["reset_at"].as_u64(),
        });
    }
    Some(ToolUsage {
        tool: "Codex",
        plan: answer["plan_type"].as_str().unwrap_or_default().to_owned(),
        meters,
        note: None,
    })
}

/// Turns a time like `2026-12-11T01:40:00.6+00:00` (always UTC here) into
/// seconds since 1970.
fn iso_seconds(text: &str) -> Option<u64> {
    let number = |from: usize, to: usize| text.get(from..to)?.parse::<i64>().ok();
    let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
    let (hour, minute, second) = (number(11, 13)?, number(14, 16)?, number(17, 19)?);
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=59).contains(&second)
    {
        return None;
    }
    // Days since 1970 for a date (the usual "days from civil" sum).
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let of_era = year.rem_euclid(400);
    let of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let day_of_era = of_era * 365 + of_era / 4 - of_era / 100 + of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    u64::try_from(days * 86_400 + hour * 3600 + minute * 60 + second).ok()
}

#[cfg(test)]
mod tests {
    use super::iso_seconds;

    #[test]
    fn reads_iso_times() {
        assert_eq!(iso_seconds("1970-01-01T00:00:00+00:00"), Some(0));
        assert_eq!(
            iso_seconds("2026-12-11T01:40:00.669858+00:00"),
            Some(1796953200)
        );
        assert_eq!(iso_seconds("soon"), None);
    }

    #[test]
    fn iso_seconds_rejects_out_of_range_parts() {
        // Month outside 1..=12.
        assert_eq!(iso_seconds("2026-00-11T01:40:00+00:00"), None);
        assert_eq!(iso_seconds("2026-13-11T01:40:00+00:00"), None);
        // Day outside 1..=31.
        assert_eq!(iso_seconds("2026-12-00T01:40:00+00:00"), None);
        assert_eq!(iso_seconds("2026-12-32T01:40:00+00:00"), None);
        // Hour outside 0..=23.
        assert_eq!(iso_seconds("2026-12-11T24:40:00+00:00"), None);
        assert_eq!(iso_seconds("2026-12-11T-1:40:00+00:00"), None);
        // Minute outside 0..=59.
        assert_eq!(iso_seconds("2026-12-11T01:60:00+00:00"), None);
        // Second outside 0..=59.
        assert_eq!(iso_seconds("2026-12-11T01:40:60+00:00"), None);
        // Parts inside the ranges still work.
        assert!(iso_seconds("2026-12-11T01:40:00+00:00").is_some());
    }
}
