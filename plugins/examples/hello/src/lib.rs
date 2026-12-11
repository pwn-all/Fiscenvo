//! Hello: the smallest useful Fiscenvo plugin (docs/PLUGINS.md "Writing a plugin").
//!
//! - an action on the dashboard: greets with the `greeting` setting and the time in Dubai, asked from
//!   timeapi.io (`net:timeapi.io`; without it the greeting comes alone);
//! - a widget: how many times it greeted, kept in the plugin's own storage.

// `plugin_fn` expands to `extism_pdk::…` paths: bring the SDK's copy into scope.
use fiscenvo_plugin_sdk::{self as fiscenvo, FnResult, Json, extism_pdk, plugin_fn};
use serde_json::{Value, json};

const TIME_URL: &str = "https://timeapi.io/api/time/current/zone?timeZone=Asia/Dubai";

fn greeting() -> String {
    fiscenvo::setting("greeting").ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_else(|| "Hello".into())
}

fn count() -> u64 {
    fiscenvo::storage_get("greetings").ok().and_then(|v| v.as_u64()).unwrap_or(0)
}

#[plugin_fn]
pub fn action(Json(_input): Json<Value>) -> FnResult<Json<Value>> {
    let time = match fiscenvo::http("GET", TIME_URL, &[("accept", "application/json")], None) {
        Ok(r) if r.status == 200 => {
            r.json().ok().and_then(|v| v["time"].as_str().map(|t| format!(" It is {t} in Dubai.")))
        }
        Ok(r) => {
            fiscenvo::log("warn", &format!("timeapi.io answered {}", r.status));
            None
        }
        // Not granted, or the site is down: greet anyway.
        Err(e) => {
            fiscenvo::log("info", &format!("no time: {e}"));
            None
        }
    };
    fiscenvo::storage_set("greetings", json!(count() + 1))?;
    Ok(Json(json!({ "message": format!("{}!{}", greeting(), time.unwrap_or_default()) })))
}

#[plugin_fn]
pub fn widget(Json(_input): Json<Value>) -> FnResult<Json<Value>> {
    Ok(Json(json!({ "value": count(), "caption": greeting() })))
}
