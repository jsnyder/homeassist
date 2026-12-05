use crate::client::HaClient;
use crate::error::AppError;
use crate::output::{OutputMode, format_output};
use crate::ui;
use serde_json::{Value, json};

pub async fn check(
    client: &HaClient,
    _url: &str,
    baseline_file: Option<&str>,
    mode: OutputMode,
) -> Result<String, AppError> {
    // Run all checks concurrently
    let human = mode == OutputMode::Human;
    let (config_result, states_result) = ui::with_spinner("Running checks\u{2026}", human, async {
        tokio::join!(client.get_config(), client.get_states(),)
    })
    .await;

    let config: Value = config_result?;
    let states: Vec<Value> = states_result?;

    let version = config
        .get("version")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown");
    let location = config
        .get("location_name")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown");

    // Count entity states
    let total = states.len();
    let unavailable = states
        .iter()
        .filter(|e| e.get("state").and_then(|v| v.as_str()) == Some("unavailable"))
        .count();
    let unknown = states
        .iter()
        .filter(|e| e.get("state").and_then(|v| v.as_str()) == Some("unknown"))
        .count();

    // Domain breakdown
    let mut domain_counts: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    for entity in &states {
        if let Some(eid) = entity.get("entity_id").and_then(|v| v.as_str())
            && let Some(domain) = eid.split('.').next()
        {
            *domain_counts.entry(domain.to_string()).or_insert(0) += 1;
        }
    }

    // Automation states
    let automations: Vec<&Value> = states
        .iter()
        .filter(|e| {
            e.get("entity_id")
                .and_then(|v| v.as_str())
                .is_some_and(|id| id.starts_with("automation."))
        })
        .collect();
    let count_state = |want: &str| {
        automations
            .iter()
            .filter(|a| a.get("state").and_then(|v| v.as_str()) == Some(want))
            .count()
    };
    let automations_on = count_state("on");
    let automations_off = count_state("off");
    // Unavailable automations usually mean broken YAML; don't fold them into "off".
    let automations_unavailable = count_state("unavailable");

    // Check for HA config validity
    let config_valid = match client.check_config().await {
        Ok(result) => result.get("result").and_then(|v| v.as_str()) == Some("valid"),
        Err(_) => false,
    };

    // Load baseline if provided
    // An explicit --baseline that can't be read is an error, not "no baseline".
    let baseline_delta = baseline_file
        .map(|bf| load_and_compare_baseline(bf, unavailable, unknown))
        .transpose()?;

    // Save current snapshot for future baseline use
    let snapshot = json!({
        "unavailable": unavailable,
        "unknown": unknown,
        "total": total,
        "timestamp": crate::time::iso_utc(crate::time::now_secs()),
    });

    // Determine overall pass/fail
    let mut issues: Vec<String> = Vec::new();
    if !config_valid {
        issues.push("Configuration validation failed".to_string());
    }
    if let Some(ref delta) = baseline_delta {
        issues.extend(baseline_issues(delta));
    }

    let passed = issues.is_empty();

    if mode == OutputMode::Compact {
        let mut lines = Vec::new();
        lines.push(format!(
            "status:{}\tversion:{}\tlocation:{}",
            if passed { "PASS" } else { "FAIL" },
            version,
            location
        ));
        lines.push(format!(
            "entities:{}\tunavailable:{}\tunknown:{}",
            total, unavailable, unknown
        ));
        lines.push(format!(
            "automations\ton:{}\toff:{}\tunavail:{}",
            automations_on, automations_off, automations_unavailable
        ));
        lines.push(format!(
            "config:{}",
            if config_valid { "valid" } else { "INVALID" }
        ));
        if let Some(ref delta) = baseline_delta {
            lines.push(format!(
                "baseline_delta:unavailable={},unknown={}",
                delta
                    .get("unavailable_delta")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0),
                delta
                    .get("unknown_delta")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0)
            ));
        }
        if !issues.is_empty() {
            for issue in &issues {
                lines.push(format!("ISSUE: {issue}"));
            }
        }
        // Write snapshot to stderr for capture
        eprintln!("{}", serde_json::to_string(&snapshot).unwrap_or_default());
        Ok(lines.join("\n"))
    } else if mode == OutputMode::Human {
        let s = ui::Style::detect();
        let w = 14;
        let mut out = format!("{}\n\n", s.header("Deployment Verification"));

        // Config & version
        let config_display = if config_valid {
            format!("{}valid{}", s.green, s.reset)
        } else {
            format!("{}INVALID{}", s.red, s.reset)
        };
        out.push_str(&format!("{}\n", s.kv("Config", w, &config_display)));
        out.push_str(&format!("{}\n", s.kv("Version", w, version)));
        out.push_str(&format!("{}\n\n", s.kv("Location", w, location)));

        // Entities
        out.push_str(&format!(
            "{}\n",
            s.kv("Entities", w, &format!("{} total", ui::fmt_num(total)))
        ));
        if unavailable > 0 {
            out.push_str(&format!(
                "  {:<w$}  {}{} unavailable{}\n",
                "",
                ui::fmt_num(unavailable),
                s.reset,
                s.reset,
                w = w,
            ));
        }
        if unknown > 0 {
            out.push_str(&format!(
                "  {:<w$}  {}{} unknown{}\n",
                "",
                ui::fmt_num(unknown),
                s.reset,
                s.reset,
                w = w,
            ));
        }
        out.push('\n');

        // Automations
        out.push_str(&format!(
            "{}\n",
            s.kv(
                "Automations",
                w,
                &format!(
                    "{} on {}·{} {} off {}·{} {} unavailable {}·{} {} total",
                    automations_on,
                    s.dim,
                    s.reset,
                    automations_off,
                    s.dim,
                    s.reset,
                    automations_unavailable,
                    s.dim,
                    s.reset,
                    automations.len()
                )
            )
        ));

        // Baseline delta
        if let Some(ref delta) = baseline_delta {
            let ud = delta
                .get("unavailable_delta")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let uk = delta
                .get("unknown_delta")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let delta_str = format!("unavailable {:+}, unknown {:+}", ud, uk);
            out.push_str(&format!("\n{}\n", s.kv("Baseline", w, &delta_str)));
        }

        // Result
        out.push('\n');
        if passed {
            out.push_str(&format!("  {}\n", s.pass("All checks passed")));
        } else {
            out.push_str(&format!("  {}\n", s.fail("Issues detected")));
            for issue in &issues {
                out.push_str(&format!("    {} {}\n", s.fail(""), issue));
            }
        }

        Ok(out)
    } else {
        let mut result = json!({
            "passed": passed,
            "version": version,
            "location": location,
            "config_valid": config_valid,
            "entities": {
                "total": total,
                "unavailable": unavailable,
                "unknown": unknown,
            },
            "automations": {
                "on": automations_on,
                "off": automations_off,
                "unavailable": automations_unavailable,
                "total": automations.len(),
            },
            "snapshot": snapshot,
        });

        if !issues.is_empty() {
            result["issues"] = json!(issues);
        }
        if let Some(delta) = baseline_delta {
            result["baseline_delta"] = delta;
        }

        format_output(&result, mode)
    }
}

/// More than this many newly unavailable/unknown entities fails verification.
const BASELINE_TOLERANCE: i64 = 5;

fn baseline_issues(delta: &Value) -> Vec<String> {
    ["unavailable", "unknown"]
        .iter()
        .filter_map(|k| {
            let d = delta[format!("{k}_delta")].as_i64()?;
            (d > BASELINE_TOLERANCE)
                .then(|| format!("{k} entities increased by {d} since baseline"))
        })
        .collect()
}

fn load_and_compare_baseline(
    path: &str,
    current_unavailable: usize,
    current_unknown: usize,
) -> Result<Value, AppError> {
    let bad = |why: String| AppError::Other(format!("baseline {path}: {why}"));
    let content = std::fs::read_to_string(path).map_err(|e| bad(e.to_string()))?;
    let baseline: Value = serde_json::from_str(&content).map_err(|e| bad(e.to_string()))?;
    // Accept `verify` JSON output as-is (counts under "snapshot") or bare counts.
    let baseline = baseline.get("snapshot").unwrap_or(&baseline);

    let count = |k: &str| {
        baseline[k]
            .as_i64()
            .filter(|n| *n >= 0)
            .ok_or_else(|| bad(format!("missing or out-of-range \"{k}\" count")))
    };
    let prev_unavailable = count("unavailable")?;
    let prev_unknown = count("unknown")?;

    // usize -> i64 cannot fail for entity counts.
    let current_unavailable = current_unavailable as i64;
    let current_unknown = current_unknown as i64;

    Ok(json!({
        "unavailable_delta": current_unavailable - prev_unavailable,
        "unknown_delta": current_unknown - prev_unknown,
        "baseline_file": path,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_baseline_file_is_an_error() {
        assert!(load_and_compare_baseline("/nonexistent/baseline.json", 1, 1).is_err());
    }

    #[test]
    fn unknown_spike_is_an_issue() {
        let delta = json!({"unavailable_delta": 0, "unknown_delta": 9});
        assert_eq!(baseline_issues(&delta).len(), 1);
    }

    #[test]
    fn baseline_comparison_works() {
        let tmp =
            std::env::temp_dir().join(format!("ha_test_baseline_{}.json", std::process::id()));
        std::fs::write(&tmp, r#"{"unavailable":10,"unknown":5,"total":100}"#).unwrap();

        let delta = load_and_compare_baseline(tmp.to_str().unwrap(), 12, 3).unwrap();
        assert_eq!(delta["unavailable_delta"], 2);
        assert_eq!(delta["unknown_delta"], -2);

        std::fs::remove_file(tmp).ok();
    }

    #[test]
    fn verify_json_output_is_a_valid_baseline() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("snap.json");
        let out = r#"{"passed":true,"entities":{"total":100,"unavailable":10,"unknown":5},
            "snapshot":{"timestamp":"2026-12-04T00:00:00Z","total":100,"unavailable":10,"unknown":5}}"#;
        std::fs::write(&f, out).unwrap();
        let delta = load_and_compare_baseline(f.to_str().unwrap(), 12, 3).unwrap();
        assert_eq!(delta["unavailable_delta"], 2);
    }

    #[test]
    fn baseline_large_values_no_overflow() {
        let tmp = std::env::temp_dir().join(format!(
            "ha_test_baseline_large_{}.json",
            std::process::id()
        ));
        let large = u64::MAX;
        std::fs::write(
            &tmp,
            format!(r#"{{"unavailable":{large},"unknown":0,"total":100}}"#),
        )
        .unwrap();

        // Should error rather than wrap or panic
        let result = load_and_compare_baseline(tmp.to_str().unwrap(), 10, 0);
        assert!(
            result.is_err(),
            "should gracefully handle values exceeding i64 range"
        );

        std::fs::remove_file(tmp).ok();
    }

    #[test]
    fn timestamp_format() {
        let ts = crate::time::iso_utc(crate::time::now_secs());
        assert!(ts.contains('T'));
        assert!(ts.ends_with('Z'));
    }

    #[test]
    fn negative_baseline_count_is_rejected() {
        let tmp = std::env::temp_dir().join(format!("ha_neg_baseline_{}.json", std::process::id()));
        std::fs::write(
            &tmp,
            r#"{"unavailable": -9223372036854775808, "unknown": 0}"#,
        )
        .unwrap();
        let r = load_and_compare_baseline(tmp.to_str().unwrap(), 1, 1);
        let _ = std::fs::remove_file(&tmp);
        assert!(r.is_err(), "{r:?}");
    }
}
