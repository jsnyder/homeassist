use crate::client::HaClient;
use crate::error::AppError;
use crate::output::{OutputMode, format_output};
use crate::ws::HaWebSocket;
use serde_json::{Map, Value, json};

const MAX_VAR_CHARS: usize = 120;

/// Condense one `trace/get` result to what explains a run: when, how it ended,
/// where it stopped, conditions that were false, step errors, and the
/// variables each step set.
pub fn summarize_run(trace: &Value) -> Value {
    let mut steps: Vec<&Value> = trace["trace"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values())
        .filter_map(Value::as_array)
        .flatten()
        .collect();
    steps.sort_by_key(|s| s["timestamp"].as_str().unwrap_or(""));

    let mut vars = Map::new();
    let mut errors = Map::new();
    let mut false_conditions = Vec::new();
    for step in &steps {
        let path = step["path"].as_str().unwrap_or("");
        if let Some(cv) = step["changed_variables"].as_object() {
            let set: Map<String, Value> = cv
                .iter()
                .filter(|(k, _)| *k != "this" && *k != "context")
                .map(|(k, v)| (k.clone(), json!(truncate(v))))
                .collect();
            // A repeated step appears once per iteration; merge, later values win.
            if !set.is_empty()
                && let Value::Object(seen) =
                    vars.entry(path.to_string()).or_insert_with(|| json!({}))
            {
                seen.extend(set);
            }
        }
        if let Some(err) = step.get("error") {
            errors.insert(path.to_string(), err.clone());
        }
        // Leaf conditions: `.../condition/N`, `.../conditions/N`, repeat `while/N`, `until/N`.
        let is_condition = path
            .rsplit('/')
            .nth(1)
            .is_some_and(|seg| matches!(seg, "condition" | "conditions" | "while" | "until"));
        if is_condition && step["result"]["result"] == json!(false) {
            false_conditions.push(path);
        }
    }

    let last_step = trace["last_step"].as_str().unwrap_or("");
    let last_result = trace["trace"][last_step]
        .as_array()
        .and_then(|a| a.last())
        .map(|s| s["result"].clone())
        .unwrap_or(Value::Null);

    json!({
        "run_id": trace["run_id"],
        "start": trace["timestamp"]["start"],
        "execution": trace["script_execution"],
        "error": trace.get("error"),
        "last_step": last_step,
        "last_result": last_result,
        "false_conditions": false_conditions,
        "errors": errors,
        "vars": vars,
    })
}

fn truncate(v: &Value) -> String {
    let s = v.as_str().map_or_else(|| v.to_string(), str::to_string);
    if s.chars().count() <= MAX_VAR_CHARS {
        s
    } else {
        s.chars().take(MAX_VAR_CHARS).collect::<String>() + "..."
    }
}

/// Trace item_id: automations use their YAML `id`, scripts their object id.
async fn item_id(client: &HaClient, domain: &str, id: &str) -> Result<String, AppError> {
    match id.split_once('.') {
        Some(("automation", _)) if domain == "automation" => {
            let state = client.get_state(id).await?;
            state["attributes"]["id"]
                .as_str()
                .map(str::to_string)
                .ok_or_else(|| {
                    AppError::Other(format!(
                        "{id} has no `id:` in its config, so HA keeps no traces for it"
                    ))
                })
        }
        Some((d, object_id)) if d == domain => Ok(object_id.to_string()),
        _ => Ok(id.to_string()),
    }
}

/// A renamed script keeps its config key as the registry `unique_id`; traces use that.
async fn script_unique_id(ws: &mut HaWebSocket, entity_id: &str) -> Option<String> {
    let entry = ws
        .command_with_data(
            "config/entity_registry/get",
            json!({ "entity_id": entity_id }),
        )
        .await
        .ok()?;
    entry["unique_id"].as_str().map(str::to_string)
}

#[allow(clippy::too_many_arguments)]
pub async fn show(
    client: &HaClient,
    base_url: &str,
    token: &str,
    domain: &str,
    id: &str,
    last: usize,
    run: Option<&str>,
    mode: OutputMode,
) -> Result<String, AppError> {
    let mut item_id = item_id(client, domain, id).await?;
    let mut ws = HaWebSocket::connect(base_url, token).await?;
    if domain == "script"
        && id.starts_with("script.")
        && let Some(uid) = script_unique_id(&mut ws, id).await
    {
        item_id = uid;
    }
    let result = runs(&mut ws, domain, &item_id, last, run).await;
    ws.close().await;
    format_output(&result?, mode)
}

async fn runs(
    ws: &mut HaWebSocket,
    domain: &str,
    item_id: &str,
    last: usize,
    run: Option<&str>,
) -> Result<Value, AppError> {
    let get = |run_id: &str| json!({"domain": domain, "item_id": item_id, "run_id": run_id});
    if let Some(run_id) = run {
        return ws.command_with_data("trace/get", get(run_id)).await;
    }
    let list = ws
        .command_with_data("trace/list", json!({"domain": domain, "item_id": item_id}))
        .await?;
    let mut ids: Vec<(String, String)> = list
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| {
            Some((
                t["timestamp"]["start"].as_str()?.to_string(),
                t["run_id"].as_str()?.to_string(),
            ))
        })
        .collect();
    ids.sort();
    let mut out = Vec::new();
    for (_, run_id) in ids.iter().rev().take(last) {
        match ws.command_with_data("trace/get", get(run_id)).await {
            Ok(trace) => out.push(summarize_run(&trace)),
            // HA keeps a few runs per item; one can expire between list and get.
            Err(e) if e.code() == "not_found" => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(Value::Array(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Shaped like a real script trace where an `if` template condition was
    /// false and the cause was only visible in a variable's value.
    fn failing_condition_trace() -> Value {
        json!({
            "run_id": "abc123",
            "script_execution": "finished",
            "last_step": "sequence/1/if/condition/1",
            "timestamp": {"start": "2026-12-05T03:44:19.234422+00:00"},
            "trace": {
                "sequence/0": [{
                    "path": "sequence/0",
                    "changed_variables": {
                        "activity": "using_litter confidence",
                        "this": {"entity_id": "script.visit"},
                        "context": {"id": "x"}
                    },
                    "result": {"result": true}
                }],
                "sequence/1/if/condition/0": [{"path": "sequence/1/if/condition/0", "result": {"result": true}}],
                "sequence/1/if/condition/1": [{"path": "sequence/1/if/condition/1", "result": {"entities": [], "result": false}}],
                "sequence/2": [{"path": "sequence/2", "error": "Service not found"}]
            }
        })
    }

    #[test]
    fn summary_shows_failing_condition_and_variable_values() {
        let s = summarize_run(&failing_condition_trace());
        assert_eq!(s["start"], "2026-12-05T03:44:19.234422+00:00");
        assert_eq!(s["execution"], "finished");
        assert_eq!(s["last_step"], "sequence/1/if/condition/1");
        assert_eq!(s["last_result"]["result"], false);
        assert_eq!(
            s["vars"]["sequence/0"]["activity"],
            "using_litter confidence"
        );
        assert!(
            s["vars"]["sequence/0"].get("this").is_none(),
            "this/context are noise"
        );
        assert_eq!(s["errors"]["sequence/2"], "Service not found");
    }

    #[test]
    fn long_variable_values_are_truncated() {
        let mut t = failing_condition_trace();
        t["trace"]["sequence/0"][0]["changed_variables"]["blob"] = json!("x".repeat(500));
        let s = summarize_run(&t);
        let blob = s["vars"]["sequence/0"]["blob"].as_str().unwrap();
        assert!(blob.len() <= 123 && blob.ends_with("..."), "{blob}");
    }

    /// An `if` that was false but whose run carried on to later steps.
    #[test]
    fn false_conditions_are_listed_even_when_not_the_last_step() {
        let mut t = failing_condition_trace();
        t["last_step"] = json!("sequence/2");
        let s = summarize_run(&t);
        assert_eq!(s["false_conditions"], json!(["sequence/1/if/condition/1"]));
    }

    #[test]
    fn repeated_step_keeps_vars_from_every_iteration() {
        let trace = json!({
            "trace": {"sequence/0/repeat/sequence/0": [
                {"path": "sequence/0/repeat/sequence/0", "timestamp": "1",
                 "changed_variables": {"a": 1}},
                {"path": "sequence/0/repeat/sequence/0", "timestamp": "2",
                 "changed_variables": {"b": 2}}
            ]}
        });
        let vars = &summarize_run(&trace)["vars"]["sequence/0/repeat/sequence/0"];
        assert_eq!(vars["a"], "1");
        assert_eq!(vars["b"], "2");
    }

    #[test]
    fn false_repeat_while_condition_is_reported() {
        let trace = json!({
            "trace": {"sequence/0/repeat/while/0": [
                {"path": "sequence/0/repeat/while/0", "timestamp": "1",
                 "result": {"result": false}}
            ]}
        });
        assert_eq!(
            summarize_run(&trace)["false_conditions"],
            json!(["sequence/0/repeat/while/0"])
        );
    }
}
