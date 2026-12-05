use crate::client::HaClient;
use crate::error::AppError;
use crate::output::{OutputMode, format_output};
use crate::validation::validate_reload_component;
use crate::ws;
use serde_json::{Value, json};

pub async fn check(client: &HaClient, mode: OutputMode) -> Result<String, AppError> {
    let result = client.check_config().await?;
    format_output(&result, mode)
}

pub async fn reload(
    client: &HaClient,
    component: Option<&str>,
    mode: OutputMode,
) -> Result<String, AppError> {
    let target = validate_reload_component(component)?;
    let mut reloaded: Vec<&str> = Vec::new();

    if target == "automations" || target == "all" {
        client
            .call_service("automation", "reload", json!({}))
            .await?;
        reloaded.push("automations");
    }
    if target == "scripts" || target == "all" {
        client.call_service("script", "reload", json!({})).await?;
        reloaded.push("scripts");
    }
    if target == "scenes" || target == "all" {
        client.call_service("scene", "reload", json!({})).await?;
        reloaded.push("scenes");
    }

    format_output(&json!({ "success": true, "reloaded": reloaded }), mode)
}

/// `config/core/update` payload from the fields the user gave.
fn core_update(
    latitude: Option<f64>,
    longitude: Option<f64>,
    radius: Option<u32>,
) -> Result<Value, AppError> {
    let mut data = serde_json::Map::new();
    if let Some(v) = latitude {
        data.insert("latitude".into(), json!(v));
    }
    if let Some(v) = longitude {
        data.insert("longitude".into(), json!(v));
    }
    if let Some(v) = radius {
        data.insert("radius".into(), json!(v));
    }
    if data.is_empty() {
        return Err(AppError::Other(
            "nothing to set: give --latitude, --longitude and/or --radius".into(),
        ));
    }
    Ok(Value::Object(data))
}

pub async fn core_get(client: &HaClient, mode: OutputMode) -> Result<String, AppError> {
    format_output(&client.get_config().await?, mode)
}

pub async fn core_set(
    base_url: &str,
    token: &str,
    latitude: Option<f64>,
    longitude: Option<f64>,
    radius: Option<u32>,
    mode: OutputMode,
) -> Result<String, AppError> {
    let data = core_update(latitude, longitude, radius)?;
    ws::call(base_url, token, "config/core/update", data.clone()).await?;
    format_output(&json!({ "success": true, "updated": data }), mode)
}

pub async fn entries_list(
    base_url: &str,
    token: &str,
    domain: Option<&str>,
    mode: OutputMode,
    limit: Option<usize>,
) -> Result<String, AppError> {
    let filter = domain.map_or_else(|| json!({}), |d| json!({ "domain": d }));
    let entries = ws::call(base_url, token, "config_entries/get", filter).await?;
    let rows: Vec<Value> = entries
        .as_array()
        .into_iter()
        .flatten()
        .map(|e| {
            json!({
                "entry_id": e["entry_id"],
                "domain": e["domain"],
                "title": e["title"],
                "state": e["state"],
                "reason": e["reason"],
            })
        })
        .collect();
    if mode == OutputMode::Compact {
        let s = |v: &Value| v.as_str().unwrap_or("").to_string();
        let cap = limit.unwrap_or(rows.len());
        let mut lines: Vec<String> = rows
            .iter()
            .take(cap)
            .map(|r| {
                [
                    &r["entry_id"],
                    &r["domain"],
                    &r["title"],
                    &r["state"],
                    &r["reason"],
                ]
                .map(s)
                .join("\t")
            })
            .collect();
        if rows.len() > cap {
            lines.push(format!("[+{} more]", rows.len() - cap));
        }
        return Ok(lines.join("\n"));
    }
    format_output(&Value::Array(rows), mode)
}

pub async fn entries_reload(
    client: &HaClient,
    entry_id: &str,
    mode: OutputMode,
) -> Result<String, AppError> {
    client
        .call_service(
            "homeassistant",
            "reload_config_entry",
            json!({ "entry_id": entry_id }),
        )
        .await?;
    format_output(&json!({ "success": true, "reloaded": entry_id }), mode)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_update_sends_only_given_fields() {
        assert_eq!(
            core_update(Some(44.9), Some(-93.2), None).unwrap(),
            json!({"latitude": 44.9, "longitude": -93.2})
        );
        assert_eq!(
            core_update(None, None, Some(50)).unwrap(),
            json!({"radius": 50})
        );
    }

    #[test]
    fn core_update_with_nothing_to_set_is_an_error() {
        assert!(core_update(None, None, None).is_err());
    }
}
