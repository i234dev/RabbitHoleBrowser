//! Natives of js/navapi.js: site permission decisions, the async context and
//! the document's activity.
//!
//! Site permission decisions that differ from the built-in defaults.
//!
//! The Permissions API, Notification, Screen Wake Lock and the clipboard
//! read the state of a permission through `permissionOverride(name)`; with no
//! decision stored the page sees the engine's default for that permission.
//! An embedder (or the web-platform-tests runner, for `set_permission`)
//! records a decision with [`set_permission_override`].

use rabbithole_js::{JsResult, Realm, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

fn store() -> &'static Mutex<HashMap<String, String>> {
    static STORE: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Record the user's decision (`granted`, `denied` or `prompt`) for the
/// permission `name`; any other state removes the decision.
pub fn set_permission_override(name: &str, state: &str) {
    let mut s = store().lock().unwrap();
    match state {
        "granted" | "denied" | "prompt" => {
            s.insert(name.to_owned(), state.to_owned());
        }
        _ => {
            s.remove(name);
        }
    }
}

/// `N.permissionOverride(name)`: the stored state, or `undefined`.
pub(crate) fn permission_override(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let name = match args.first() {
        Some(v) => realm.to_rust_string(v.clone())?,
        None => return Ok(Value::Undefined),
    };
    use rabbithole_net::local_network::AddressSpace;
    let space = match name.as_str() {
        "local-network" => Some(AddressSpace::Local),
        "loopback-network" => Some(AddressSpace::Loopback),
        _ => None,
    };
    if let Some(space) = space {
        let decision = crate::env::with_env(|env| {
            let fetcher = env.detached_fetcher().filter(|f| f.checks_local_network())?;
            if !env.permissions_policy_allows(&name, true) { return Some("denied"); }
            Some(match fetcher.network_permission(&env.client(), space) {
                Some(true) => "granted",
                Some(false) => "denied",
                None => "prompt",
            })
        });
        if let Some(state) = decision { return Ok(Value::str(state)); }
    }
    let found = store().lock().unwrap().get(&name).cloned();
    Ok(found.map_or(Value::Undefined, |s| Value::str(&s)))
}

/// `N.asyncContext(value?)`: the realm's host-defined async context (it
/// follows promise reactions and microtasks, see `Realm::async_ctx`); with an
/// argument, make it current and return the previous one.
pub(crate) fn async_context(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    match args.first() {
        Some(v) => Ok(std::mem::replace(&mut realm.async_ctx, v.clone())),
        None => Ok(realm.async_ctx.clone()),
    }
}

/// `N.documentFullyActive()`: is the document of the realm running this
/// script fully active (still the document of a frame attached up to the
/// top-level browsing context)?
pub(crate) fn document_fully_active(realm: &mut Realm, _this: Value, _args: &[Value]) -> JsResult<Value> {
    let index = realm.current_realm;
    Ok(Value::Bool(crate::agent::realm_fully_active(realm, index)))
}

/// The permissions-policy features of this engine: name and whether the
/// default allowlist is `'self'` (else `*`).
pub const POLICY_FEATURES: &[(&str, bool)] = &[
    ("accelerometer", true), ("ambient-light-sensor", true), ("autoplay", true), ("bluetooth", true), ("camera", true),
    ("clipboard-read", true), ("clipboard-write", true), ("display-capture", true), ("encrypted-media", true),
    ("fullscreen", true), ("gamepad", true), ("geolocation", true), ("gyroscope", true), ("hid", true), ("idle-detection", true),
    ("local-fonts", true), ("magnetometer", true), ("microphone", true), ("midi", true), ("payment", true),
    ("picture-in-picture", false), ("publickey-credentials-get", true), ("screen-wake-lock", true), ("serial", true),
    ("speaker-selection", true), ("storage-access", false), ("sync-xhr", false), ("usb", true), ("web-share", true), ("deferred-fetch", true), ("deferred-fetch-minimal", false),
    ("window-management", true), ("xr-spatial-tracking", true),
    ("local-network", true), ("loopback-network", true),
];

/// `N.permissionsPolicy(feature)`: is the feature enabled in this document?
/// `undefined` for a feature this engine does not know.
pub(crate) fn permissions_policy(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let name = match args.first() {
        Some(v) => realm.to_rust_string(v.clone())?,
        None => return Ok(Value::Undefined),
    };
    let Some((_, default_self)) = POLICY_FEATURES.iter().find(|(n, _)| *n == name) else { return Ok(Value::Undefined) };
    Ok(Value::Bool(crate::env::with_env(|env| env.permissions_policy_allows(&name, *default_self))))
}

/// `N.permissionsPolicyFeatures()`: the known feature names.
pub(crate) fn permissions_policy_features(realm: &mut Realm, _this: Value, _args: &[Value]) -> JsResult<Value> {
    let names = POLICY_FEATURES.iter().map(|(n, _)| Value::str(n)).collect();
    Ok(realm.new_array_value(names))
}

/// Why the asynchronous clipboard is closed to the running document, if it
/// is. `activation`: whether the user's activation counts too, which a
/// cross-origin frame needs for a write its embedder delegated, unless the
/// permission was granted.
fn clipboard_refusal(realm: &mut Realm, write: bool, activation: bool) -> JsResult<Option<&'static str>> {
    let index = realm.current_realm;
    if !crate::agent::realm_fully_active(realm, index) {
        return Ok(Some("inactive"));
    }
    let feature = if write { "clipboard-write" } else { "clipboard-read" };
    let decision = store().lock().unwrap().get(feature).cloned();
    if decision.as_deref() == Some("denied") || !crate::env::with_env(|env| env.permissions_policy_allows(feature, true)) {
        return Ok(Some("denied"));
    }
    if write && activation && decision.as_deref() != Some("granted") && crate::env::with_env(|env| env.cross_origin_to_top()) {
        let active = crate::element::has_transient_activation(realm, Value::Undefined, &[])?;
        if !realm.to_boolean(&active) {
            return Ok(Some("denied"));
        }
    }
    Ok(None)
}

/// `N.clipboardRefusal(write)`: `'inactive'`, `'denied'` or null.
pub(crate) fn clipboard_refusal_native(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let write = realm.to_boolean(args.first().unwrap_or(&Value::Undefined));
    Ok(clipboard_refusal(realm, write, true)?.map_or(Value::Null, Value::str))
}

/// `N.clipboardWrite(text, html)`: whether the clipboard took them. (A write
/// that first awaits its data was allowed when it began: the user's
/// activation may be over by now.)
pub(crate) fn clipboard_write(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    if clipboard_refusal(realm, true, false)?.is_some() {
        return Ok(Value::Bool(false));
    }
    crate::natives::editing_store_clipboard(realm, this, args)?;
    Ok(Value::Bool(true))
}

/// `N.clipboardText()`: what the user copied anywhere in the browser. Null
/// until the embedder has granted `clipboard-read`.
pub(crate) fn clipboard_text(realm: &mut Realm, _this: Value, _args: &[Value]) -> JsResult<Value> {
    let granted = store().lock().unwrap().get("clipboard-read").is_some_and(|state| state == "granted");
    if !granted || clipboard_refusal(realm, false, false)?.is_some() {
        return Ok(Value::Null);
    }
    Ok(crate::env::with_env(|env| env.read_edit_clipboard()).map_or(Value::Null, |(text, _)| Value::str(&text)))
}
