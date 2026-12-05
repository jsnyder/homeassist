use crate::auth::AuthConfig;
use crate::error::AppError;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::Client;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::HashMap;
use std::time::Duration;

pub struct HaClient {
    client: Client,
    base_url: String,
    verbose: bool,
}

impl HaClient {
    pub fn new(auth: &AuthConfig) -> Result<Self, AppError> {
        let client = Client::builder()
            .default_headers({
                let mut headers = reqwest::header::HeaderMap::new();
                headers.insert(
                    reqwest::header::AUTHORIZATION,
                    format!("Bearer {}", auth.token)
                        .parse()
                        .map_err(|e| AppError::Other(format!("Invalid token: {e}")))?,
                );
                headers
            })
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| AppError::Other(format!("Failed to create HTTP client: {e}")))?;

        Ok(Self {
            client,
            base_url: auth.url.clone(),
            verbose: false,
        })
    }

    /// Echo each traced request URL to stderr. History and logbook build a time
    /// window that is invisible in their output, so a wrong window looks exactly
    /// like an entity with no data.
    pub fn verbose(mut self, on: bool) -> Self {
        self.verbose = on;
        self
    }

    fn trace(&self, req: &reqwest::Request) {
        if self.verbose {
            eprintln!("GET {}", req.url());
        }
    }

    /// Check response status and return an appropriate error for non-success responses.
    async fn check_response(&self, resp: reqwest::Response) -> Result<reqwest::Response, AppError> {
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(AppError::Http {
                status: status.as_u16(),
                message: if text.is_empty() {
                    status
                        .canonical_reason()
                        .unwrap_or("Request failed")
                        .to_string()
                } else {
                    text
                },
            });
        }
        Ok(resp)
    }

    async fn get<T: DeserializeOwned>(&self, endpoint: &str) -> Result<T, AppError> {
        let url = format!("{}/api{}", self.base_url, endpoint);
        let resp = self.client.get(&url).send().await?;
        let resp = self.check_response(resp).await?;
        resp.json().await.map_err(Into::into)
    }

    async fn post<T: DeserializeOwned>(&self, endpoint: &str, body: &Value) -> Result<T, AppError> {
        let url = format!("{}/api{}", self.base_url, endpoint);
        let resp = self.client.post(&url).json(body).send().await?;
        let resp = self.check_response(resp).await?;
        resp.json().await.map_err(Into::into)
    }

    async fn get_text(&self, endpoint: &str) -> Result<reqwest::Response, AppError> {
        let url = format!("{}/api{}", self.base_url, endpoint);
        self.client.get(&url).send().await.map_err(Into::into)
    }

    async fn post_text(&self, endpoint: &str, body: &Value) -> Result<String, AppError> {
        let url = format!("{}/api{}", self.base_url, endpoint);
        let resp = self.client.post(&url).json(body).send().await?;
        let resp = self.check_response(resp).await?;
        resp.text().await.map_err(Into::into)
    }

    // --- Public API methods ---

    pub async fn get_config(&self) -> Result<Value, AppError> {
        self.get("/config").await
    }

    pub async fn get_states(&self) -> Result<Vec<Value>, AppError> {
        self.get("/states").await
    }

    pub async fn get_state(&self, entity_id: &str) -> Result<Value, AppError> {
        let encoded = encode_path_segment(entity_id);
        self.get(&format!("/states/{encoded}")).await
    }

    pub async fn get_services(&self) -> Result<Vec<Value>, AppError> {
        self.get("/services").await
    }

    pub async fn call_service(
        &self,
        domain: &str,
        service: &str,
        data: Value,
    ) -> Result<Value, AppError> {
        let domain = encode_path_segment(domain);
        let service = encode_path_segment(service);
        self.post(&format!("/services/{domain}/{service}"), &data)
            .await
    }

    pub async fn reload_config_entry(&self, entry_id: &str) -> Result<Value, AppError> {
        let path = format!(
            "/config/config_entries/entry/{}/reload",
            encode_path_segment(entry_id)
        );
        self.post(&path, &serde_json::json!({})).await
    }

    pub async fn render_template(&self, template: &str) -> Result<String, AppError> {
        let body = serde_json::json!({ "template": template });
        self.post_text("/template", &body).await
    }

    pub async fn check_config(&self) -> Result<Value, AppError> {
        self.post("/config/core/check_config", &serde_json::json!({}))
            .await
    }

    pub async fn get_error_log(&self) -> Result<String, AppError> {
        let resp = self.get_text("/error_log").await?;
        if resp.status().is_success() {
            return resp.text().await.map_err(Into::into);
        }

        // /api/error_log may be unavailable (removed in some HA versions or admin-only)
        Err(AppError::Http {
            status: resp.status().as_u16(),
            message: "Error log endpoint unavailable. This endpoint may require admin privileges \
                      or may not be available in your HA version. \
                      Use HA UI: Settings > System > Logs instead."
                .to_string(),
        })
    }

    pub async fn get_history(
        &self,
        entity_id: &str,
        hours: u32,
    ) -> Result<Vec<Vec<Value>>, AppError> {
        // Timestamps need an explicit UTC suffix (HA reads naive ones as server-local
        // time, which can put the window in the future), and end_time must be sent or
        // HA silently caps the window at one day after start.
        let start = format!("{}Z", chrono_offset(hours)?);
        let end = format!("{}Z", chrono_offset(0)?);
        let url = format!("{}/api/history/period/{start}", self.base_url);
        let req = self
            .client
            .get(&url)
            .query(&[
                ("filter_entity_id", entity_id),
                ("end_time", end.as_str()),
                ("minimal_response", ""),
            ])
            .build()?;
        self.trace(&req);
        let resp = self.client.execute(req).await?;
        let resp = self.check_response(resp).await?;
        resp.json().await.map_err(Into::into)
    }

    pub async fn get_logbook(&self, entity_id: &str, hours: u32) -> Result<Vec<Value>, AppError> {
        let start = format!("{}Z", chrono_offset(hours)?);
        let end = format!("{}Z", chrono_offset(0)?);
        let url = format!("{}/api/logbook/{start}", self.base_url);
        let req = self
            .client
            .get(&url)
            .query(&[("entity", entity_id), ("end_time", end.as_str())])
            .build()?;
        self.trace(&req);
        let resp = self.client.execute(req).await?;
        let resp = self.check_response(resp).await?;
        resp.json().await.map_err(Into::into)
    }

    pub async fn fire_event(&self, event_type: &str, data: Value) -> Result<Value, AppError> {
        let encoded = encode_path_segment(event_type);
        self.post(&format!("/events/{encoded}"), &data).await
    }

    /// Transform services array into domain -> services map
    pub fn services_to_map(services: &[Value]) -> HashMap<String, Value> {
        let mut map = HashMap::new();
        for item in services {
            if let (Some(domain), Some(svcs)) = (
                item.get("domain").and_then(|d| d.as_str()),
                item.get("services"),
            ) {
                map.insert(domain.to_string(), svcs.clone());
            }
        }
        map
    }
}

/// Public wrapper for chrono_offset, used by diff command.
pub fn chrono_offset_public(hours: u32) -> Result<String, AppError> {
    chrono_offset(hours)
}

/// Encode a URL path segment, preserving RFC 3986 unreserved characters.
/// Encodes everything except alphanumerics, underscores, hyphens, tildes, and periods.
const PATH_SEGMENT_ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC.remove(b'_').remove(b'-').remove(b'~');

fn encode_path_segment(s: &str) -> String {
    utf8_percent_encode(s, PATH_SEGMENT_ENCODE_SET).to_string()
}

fn chrono_offset(hours: u32) -> Result<String, AppError> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| AppError::Other("System clock is before Unix epoch".into()))?
        .as_secs();
    let offset = now - (hours as u64 * 3600);
    let secs_per_day = 86400u64;
    let days_since_epoch = offset / secs_per_day;
    let secs_today = offset % secs_per_day;
    let hours_today = secs_today / 3600;
    let mins = (secs_today % 3600) / 60;
    let secs_rem = secs_today % 60;

    let (year, month, day) = crate::time::days_to_ymd(days_since_epoch);
    Ok(format!(
        "{year:04}-{month:02}-{day:02}T{hours_today:02}:{mins:02}:{secs_rem:02}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression: the history window must be pinned at both ends and in UTC.
    /// Without the Z suffix HA reads the timestamp as server-local time; without
    /// end_time it caps the window at one day after start. Either one silently
    /// returns an empty history for entities that have plenty of recorded data.
    #[tokio::test]
    async fn get_history_sends_utc_start_and_end() {
        let server = httpmock::MockServer::start_async().await;
        let mock = server
            .mock_async(|when, then| {
                when.path_matches(regex::Regex::new(r"^/api/history/period/.*Z$").unwrap())
                    .query_param("filter_entity_id", "sensor.temp")
                    .query_param_exists("end_time");
                then.status(200).json_body(serde_json::json!([[]]));
            })
            .await;

        let client = HaClient::new(&AuthConfig {
            url: server.base_url(),
            token: "t".into(),
        })
        .unwrap();
        client.get_history("sensor.temp", 168).await.unwrap();
        mock.assert_async().await;
    }

    #[test]
    fn services_to_map_transforms_correctly() {
        let services = vec![
            serde_json::json!({
                "domain": "light",
                "services": {
                    "turn_on": { "description": "Turn on light" },
                    "turn_off": { "description": "Turn off light" }
                }
            }),
            serde_json::json!({
                "domain": "switch",
                "services": {
                    "toggle": { "description": "Toggle switch" }
                }
            }),
        ];

        let map = HaClient::services_to_map(&services);
        assert_eq!(map.len(), 2);
        assert!(map.contains_key("light"));
        assert!(map.contains_key("switch"));
        assert!(map["light"].get("turn_on").is_some());
    }

    #[test]
    fn services_to_map_empty_input() {
        let map = HaClient::services_to_map(&[]);
        assert!(map.is_empty());
    }

    #[test]
    fn chrono_offset_produces_valid_format() {
        let result = chrono_offset(24).unwrap();
        // Should look like YYYY-MM-DDTHH:MM:SS
        assert!(result.contains('T'));
        assert_eq!(result.len(), 19);
    }

    #[test]
    fn encode_path_segment_encodes_dots() {
        assert_eq!(encode_path_segment("light.kitchen"), "light%2Ekitchen");
        assert_eq!(encode_path_segment("sensor.temp"), "sensor%2Etemp");
    }

    #[test]
    fn encode_path_segment_preserves_alphanumeric() {
        assert_eq!(encode_path_segment("abc123"), "abc123");
    }

    #[test]
    fn encode_path_segment_preserves_underscores() {
        assert_eq!(encode_path_segment("select_option"), "select_option");
        assert_eq!(encode_path_segment("turn_on"), "turn_on");
        assert_eq!(encode_path_segment("set_value"), "set_value");
    }

    #[test]
    fn encode_path_segment_preserves_hyphens_and_tildes() {
        assert_eq!(encode_path_segment("my-service"), "my-service");
        assert_eq!(encode_path_segment("my~service"), "my~service");
    }

    #[test]
    fn encode_path_segment_encodes_special_chars() {
        assert_eq!(encode_path_segment("a b"), "a%20b");
        assert_eq!(encode_path_segment("a/b"), "a%2Fb");
        assert_eq!(encode_path_segment("a:b"), "a%3Ab");
    }

    #[test]
    fn service_call_url_preserves_underscores() {
        // Simulates the URL construction in call_service
        let domain = encode_path_segment("select");
        let service = encode_path_segment("select_option");
        let url = format!("/services/{domain}/{service}");
        assert_eq!(url, "/services/select/select_option");
    }
}
