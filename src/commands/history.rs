use crate::client::HaClient;
use crate::error::AppError;
use crate::output::{OutputMode, format_output};
use serde_json::{Value, json};

fn format_numeric_summary(values: &[f64]) -> String {
    if values.is_empty() {
        return "samples=0".to_string();
    }
    let min = values.iter().cloned().fold(f64::INFINITY, f64::min);
    let max = values.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    let avg = values.iter().sum::<f64>() / values.len() as f64;
    format!(
        "min={min:.1}\tmax={max:.1}\tavg={avg:.1}\tsamples={}",
        values.len()
    )
}

/// Flatten HA's per-entity series into one list; with `changes_only`, drop
/// rows whose state equals the previous row's in the same series. The first
/// row of a series is the state at the window start.
fn rows(history: Vec<Vec<Value>>, changes_only: bool) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for series in history {
        let mut prev: Option<Value> = None;
        for row in series {
            if changes_only && prev.as_ref() == Some(&row["state"]) {
                continue;
            }
            prev = Some(row["state"].clone());
            out.push(row);
        }
    }
    out
}

pub async fn get(
    client: &HaClient,
    entity_id: &str,
    hours: u32,
    changes: bool,
    mode: OutputMode,
    limit: Option<usize>,
) -> Result<String, AppError> {
    let mut history = rows(client.get_history(entity_id, hours).await?, changes);

    if mode != OutputMode::Compact {
        if let Some(cap) = limit {
            history.truncate(cap);
        }
        return format_output(
            &json!({ "entity_id": entity_id, "hours": hours, "history": history }),
            mode,
        );
    }

    let states: Vec<&str> = history.iter().filter_map(|r| r["state"].as_str()).collect();
    let numeric: Vec<f64> = states
        .iter()
        .filter_map(|s| s.parse::<f64>().ok())
        .filter(|v| v.is_finite())
        .collect();

    // Numeric series summarize to min/max/avg unless the caller asked for changes.
    if !changes && !numeric.is_empty() {
        let mut summary = format_numeric_summary(&numeric);
        let non_numeric = states.len() - numeric.len();
        if non_numeric > 0 {
            summary.push_str(&format!("\tnon_numeric:{non_numeric}"));
        }
        return Ok(summary);
    }

    let total = history.len();
    let cap = limit.unwrap_or(total);
    let mut lines: Vec<String> = history
        .iter()
        .take(cap)
        .map(|r| {
            let changed = r["last_changed"].as_str().unwrap_or("");
            // A tab or newline in a text state would break the TSV row.
            let state = r["state"]
                .as_str()
                .unwrap_or("")
                .replace(['\t', '\n', '\r'], " ");
            format!("{changed}\t{state}")
        })
        .collect();
    if total > cap {
        lines.push(format!("[+{} more]", total - cap));
    }
    Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_flattens_the_series_level() {
        let h = vec![vec![json!({"state": "1"}), json!({"state": "1"})]];
        assert_eq!(rows(h, false).len(), 2);
    }

    #[test]
    fn changes_only_keeps_one_row_per_real_change() {
        let h = vec![vec![
            json!({"state": "1", "last_changed": "t0"}),
            json!({"state": "1", "last_changed": "t1"}),
            json!({"state": "2", "last_changed": "t2"}),
            json!({"state": "2", "last_changed": "t3"}),
            json!({"state": "1", "last_changed": "t4"}),
        ]];
        let changed: Vec<String> = rows(h, true)
            .iter()
            .map(|r| r["last_changed"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(changed, ["t0", "t2", "t4"]);
    }

    #[test]
    fn changes_are_per_entity_series() {
        let h = vec![vec![json!({"state": "on"})], vec![json!({"state": "on"})]];
        assert_eq!(rows(h, true).len(), 2);
    }

    #[test]
    fn format_numeric_summary_basic() {
        let result = format_numeric_summary(&[20.0, 25.0, 30.0, 22.5]);
        assert!(result.contains("min=20.0"));
        assert!(result.contains("max=30.0"));
        assert!(result.contains("avg=24.4"));
        assert!(result.contains("samples=4"));
    }

    #[test]
    fn format_numeric_summary_empty() {
        let result = format_numeric_summary(&[]);
        assert_eq!(result, "samples=0");
    }

    #[test]
    fn format_numeric_summary_single_value() {
        let result = format_numeric_summary(&[42.0]);
        assert!(result.contains("min=42.0"));
        assert!(result.contains("max=42.0"));
        assert!(result.contains("avg=42.0"));
        assert!(result.contains("samples=1"));
    }

    #[tokio::test]
    async fn limit_applies_to_json_output() {
        let server = httpmock::MockServer::start_async().await;
        server
            .mock_async(|when, then| {
                when.path_matches(regex::Regex::new("^/api/history/period/").unwrap());
                then.status(200).json_body(json!([[
                    {"state": "a", "last_changed": "1"},
                    {"state": "b", "last_changed": "2"},
                    {"state": "c", "last_changed": "3"}
                ]]));
            })
            .await;
        let client = HaClient::new(&crate::auth::AuthConfig {
            url: server.base_url(),
            token: "t".into(),
        })
        .unwrap();
        let out = get(&client, "x.y", 1, false, OutputMode::Json, Some(1))
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["history"].as_array().unwrap().len(), 1, "{out}");
    }
}
