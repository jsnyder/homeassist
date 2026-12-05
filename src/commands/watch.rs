use crate::client::HaClient;
use crate::error::AppError;
use crate::output::{OutputMode, format_output};
use serde_json::{Value, json};
use std::time::Duration;

pub async fn entity(
    client: &HaClient,
    entity_id: &str,
    timeout_secs: u32,
    interval_secs: u32,
    target_state: Option<&str>,
    mode: OutputMode,
) -> Result<String, AppError> {
    let initial: Value = client.get_state(entity_id).await?;
    let initial_state = initial
        .get("state")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    // If target_state given and already matches, return immediately
    if let Some(target) = target_state
        && initial_state == target
    {
        return format_output(
            &json!({
                "entity_id": entity_id,
                "state": initial_state,
                "matched": true,
                "elapsed_secs": 0,
            }),
            mode,
        );
    }

    let start = std::time::Instant::now();
    let timeout = Duration::from_secs(timeout_secs as u64);
    let interval = Duration::from_secs(interval_secs as u64);

    loop {
        let remaining = timeout.saturating_sub(start.elapsed());
        tokio::time::sleep(interval.min(remaining)).await;

        let current: Value = client.get_state(entity_id).await?;
        let current_state = current
            .get("state")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        if let Some(target) = target_state {
            if current_state == target {
                return format_output(
                    &json!({
                        "entity_id": entity_id,
                        "old_state": initial_state,
                        "state": current_state,
                        "matched": true,
                        "elapsed_secs": start.elapsed().as_secs(),
                    }),
                    mode,
                );
            }
        } else if current_state != initial_state {
            return format_output(
                &json!({
                    "entity_id": entity_id,
                    "old_state": initial_state,
                    "state": current_state,
                    "changed": true,
                    "elapsed_secs": start.elapsed().as_secs(),
                }),
                mode,
            );
        }
        // Checked after the poll, so even interval >= timeout looks once.
        if start.elapsed() >= timeout {
            return format_output(
                &json!({
                    "entity_id": entity_id,
                    "state": current_state,
                    "changed": false,
                    "timeout": true,
                    "elapsed_secs": start.elapsed().as_secs(),
                }),
                mode,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn checks_state_once_before_timing_out_when_interval_exceeds_timeout() {
        let server = httpmock::MockServer::start_async().await;
        let mock = server
            .mock_async(|when, then| {
                when.path_matches(regex::Regex::new("^/api/states/light").unwrap());
                then.status(200).json_body(json!({"state": "off"}));
            })
            .await;
        let client = HaClient::new(&crate::auth::AuthConfig {
            url: server.base_url(),
            token: "t".into(),
        })
        .unwrap();
        let out = entity(&client, "light.x", 1, 5, Some("on"), OutputMode::Json)
            .await
            .unwrap();
        assert_eq!(mock.hits_async().await, 2, "initial + one check: {out}");
        assert!(out.contains("\"timeout\": true"), "{out}");
    }
}
