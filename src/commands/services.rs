use crate::client::HaClient;
use crate::error::AppError;
use crate::output::{OutputMode, format_output};
use crate::validation::{parse_json_object_option, validate_service_format};
use serde_json::json;

pub async fn list(
    client: &HaClient,
    domain: Option<&str>,
    mode: OutputMode,
) -> Result<String, AppError> {
    let services = client.get_services().await?;
    let map = HaClient::services_to_map(&services);

    if mode == OutputMode::Compact {
        if let Some(d) = domain {
            if let Some(svcs) = map.get(d) {
                let lines: Vec<String> = svcs
                    .as_object()
                    .map(|obj| {
                        obj.iter()
                            .map(|(name, svc)| {
                                let fields = svc
                                    .get("fields")
                                    .and_then(|f| f.as_object())
                                    .map(|f| f.keys().cloned().collect::<Vec<_>>().join(", "))
                                    .unwrap_or_default();
                                format!("{d}.{name}({fields})")
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                Ok(lines.join("\n"))
            } else {
                Ok(String::new())
            }
        } else {
            let mut domains: Vec<&String> = map.keys().collect();
            domains.sort();
            Ok(domains
                .iter()
                .map(|d| d.as_str())
                .collect::<Vec<_>>()
                .join("\n"))
        }
    } else if let Some(d) = domain {
        if let Some(svcs) = map.get(d) {
            format_output(&json!({ d: svcs }), mode)
        } else {
            format_output(&json!({}), mode)
        }
    } else {
        format_output(&json!(map), mode)
    }
}

pub async fn call(
    client: &HaClient,
    service: &str,
    positional: &[&str],
    data_json: Option<&str>,
    target_json: Option<&str>,
    mode: OutputMode,
) -> Result<String, AppError> {
    let data_json = data_arg(service, positional, data_json)?;
    let (domain, service_name) = validate_service_format(service)?;

    let mut data = if let Some(d) = data_json {
        parse_json_object_option(d, "data")?
    } else {
        json!({})
    };

    // Merge target into data
    if let Some(t) = target_json {
        let target = parse_json_object_option(t, "target")?;
        if let (Some(data_obj), Some(target_obj)) = (data.as_object_mut(), target.as_object()) {
            for (k, v) in target_obj {
                data_obj.insert(k.clone(), v.clone());
            }
        }
    }

    let entity_ids = data.get("entity_id").cloned();
    let result = client.call_service(domain, service_name, data).await?;
    // HA silently ignores a typo'd entity_id; say so on stderr.
    for id in ids_to_check(entity_ids.as_ref(), &result) {
        if let Err(AppError::Http { status: 404, .. }) = client.get_state(&id).await {
            eprintln!("warning: entity {id} does not exist; the call changed nothing for it");
        }
    }
    format_output(&json!({ "success": true, "result": result }), mode)
}

/// Targeted ids that are absent from the changed states HA returned.
/// An unchanged-but-real entity is also absent; the caller's 404 check sorts those out.
fn ids_to_check(ids: Option<&serde_json::Value>, result: &serde_json::Value) -> Vec<String> {
    let ids: Vec<&str> = match ids {
        Some(serde_json::Value::String(s)) => s.split(',').map(str::trim).collect(),
        Some(serde_json::Value::Array(a)) => a.iter().filter_map(|v| v.as_str()).collect(),
        _ => return Vec::new(),
    };
    let changed: Vec<&str> = result
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["entity_id"].as_str())
        .collect();
    ids.into_iter()
        .filter(|id| !matches!(*id, "all" | "none" | "") && !changed.contains(id))
        .map(str::to_string)
        .collect()
}

/// Pick the service data from the positional argument or `--data`.
fn data_arg<'a>(
    service: &str,
    positional: &[&'a str],
    flag: Option<&'a str>,
) -> Result<Option<&'a str>, AppError> {
    if positional.len() > 1 && service.contains('.') {
        return Err(AppError::JsonParse {
            option: "data".into(),
            message: "expected one JSON argument after the service".into(),
        });
    }
    match (positional.first().copied(), flag) {
        (Some(_), Some(_)) => Err(AppError::JsonParse {
            option: "data".into(),
            message: "given both positionally and with --data; use one".into(),
        }),
        // `services call light turn_on`: the old space-separated form.
        (Some(p), None) if !service.contains('.') && !p.trim_start().starts_with('{') => {
            Err(AppError::InvalidServiceFormat {
                input: format!("{service} {p}"),
                hint: format!(". did you mean {service}.{p}?"),
            })
        }
        (p, f) => Ok(p.or(f)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positional_json_is_the_data() {
        assert_eq!(
            data_arg("homeassistant.restart", &["{}"], None).unwrap(),
            Some("{}")
        );
        assert_eq!(
            data_arg("light.turn_on", &[], Some("{}")).unwrap(),
            Some("{}")
        );
    }

    #[test]
    fn space_separated_service_suggests_dotted_form() {
        let err = data_arg("light", &["turn_on"], None).unwrap_err();
        assert_eq!(err.code(), "INVALID_SERVICE");
        assert!(
            err.to_string().contains("did you mean light.turn_on"),
            "{err}"
        );
    }

    #[test]
    fn old_three_part_form_also_gets_the_hint() {
        let err = data_arg("light", &["turn_on", "{}"], None).unwrap_err();
        assert!(
            err.to_string().contains("did you mean light.turn_on"),
            "{err}"
        );
    }

    #[test]
    fn data_given_twice_is_rejected() {
        assert!(data_arg("light.turn_on", &["{}"], Some("{}")).is_err());
    }
    #[test]
    fn only_ids_missing_from_the_result_are_checked() {
        let ids = json!(["light.a", "light.typo", "all"]);
        let result = json!([{"entity_id": "light.a", "state": "on"}]);
        assert_eq!(ids_to_check(Some(&ids), &result), vec!["light.typo"]);
        assert_eq!(
            ids_to_check(Some(&json!("none, light.b")), &json!([])),
            vec!["light.b"]
        );
    }
}
