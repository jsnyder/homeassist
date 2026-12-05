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
    render_entries(&entries, mode, limit)
}

fn render_entries(
    entries: &Value,
    mode: OutputMode,
    limit: Option<usize>,
) -> Result<String, AppError> {
    let mut rows: Vec<Value> = entries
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
    let total = rows.len();
    rows.truncate(limit.unwrap_or(total));
    if mode != OutputMode::Compact {
        return format_output(&Value::Array(rows), mode);
    }
    // Titles are user text; a tab or newline would break the row.
    let s = |v: &Value| v.as_str().unwrap_or("").replace(['\t', '\n', '\r'], " ");
    let mut lines: Vec<String> = rows
        .iter()
        .map(|r| {
            ["entry_id", "domain", "title", "state", "reason"]
                .map(|k| s(&r[k]))
                .join("\t")
        })
        .collect();
    if total > rows.len() {
        lines.push(format!("[+{} more]", total - rows.len()));
    }
    Ok(lines.join("\n"))
}

pub async fn entries_reload(
    client: &HaClient,
    entry_id: &str,
    mode: OutputMode,
) -> Result<String, AppError> {
    // The REST reload fails when the entry can't reload and says if a restart is needed;
    // the homeassistant.reload_config_entry service reports neither.
    let result = client.reload_config_entry(entry_id).await?;
    format_output(
        &json!({ "success": true, "reloaded": entry_id, "require_restart": result["require_restart"] }),
        mode,
    )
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

    fn entries() -> Value {
        json!([
            {"entry_id": "a", "domain": "hue", "title": "Hall\tway\nlights", "state": "loaded", "reason": null},
            {"entry_id": "b", "domain": "zha", "title": "ZHA", "state": "setup_retry", "reason": "timeout"}
        ])
    }

    #[test]
    fn compact_entry_rows_keep_five_fields() {
        let out = render_entries(&entries(), OutputMode::Compact, None).unwrap();
        let first = out.lines().next().unwrap();
        assert_eq!(first.split('\t').count(), 5, "{first:?}");
    }

    #[test]
    fn limit_applies_to_json_output() {
        let out = render_entries(&entries(), OutputMode::Json, Some(1)).unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v.as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn reload_reports_require_restart() {
        let server = httpmock::MockServer::start_async().await;
        let mock = server
            .mock_async(|when, then| {
                when.method("POST")
                    .path("/api/config/config_entries/entry/abc/reload");
                then.status(200).json_body(json!({"require_restart": true}));
            })
            .await;
        let client = HaClient::new(&crate::auth::AuthConfig {
            url: server.base_url(),
            token: "t".into(),
        })
        .unwrap();
        let out = entries_reload(&client, "abc", OutputMode::Json)
            .await
            .unwrap();
        mock.assert_async().await;
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["require_restart"], true, "{out}");
    }
}
