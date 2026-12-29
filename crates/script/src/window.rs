//! The `window` global: location, history, navigator, screen, timers,
//! storage, console routing, scrolling, dialogs, and the remaining globals.

use crate::env::with_env;
use rabbithole_js::V;
use crate::host::*;
use rabbithole_js::{JsResult, ObjectId, PropertyKey, Realm, Value, ALL, CONFIGURABLE, ENUMERABLE, HIDDEN};
use rabbithole_net::Url;

const ACC: u8 = CONFIGURABLE | ENUMERABLE;

/// The current location href (pushState override or the document URL).
pub(crate) fn current_href() -> String {
    if let Some(o) = state().borrow().location_override.clone() {
        return o;
    }
    with_env(|env| env.document_url().to_string())
}

/// The referrer policy of requests from the running realm: a worker's own
/// (see `HostState::worker_referrer_policy`), else the document's.
pub(crate) fn request_referrer_policy() -> rabbithole_net::ReferrerPolicy {
    let worker = crate::host::try_state().and_then(|s| s.try_borrow().ok().and_then(|s| s.worker_referrer_policy));
    worker.unwrap_or_else(|| with_env(|env| env.referrer_policy()))
}

/// The document URL as a request's referrer source: where `pushState` or
/// a fragment navigation moved it, else the URL it was loaded from (the
/// referrer is the client's current URL, which can exceed the 4 KB limit
/// only after such a change).
pub(crate) fn referrer_source(document_url: Url) -> Url {
    // An about:srcdoc document's requests are referred by its creator;
    // its fallback base URL is the parent document's base URL.
    if document_url.scheme == "about" && document_url.path == "srcdoc" {
        let base = with_env(|env| env.base_url());
        if base.is_http() {
            return base;
        }
    }
    moved_url(&document_url).unwrap_or(document_url)
}

/// Where `pushState`, `replaceState` or a fragment navigation moved the
/// running document from `document_url`.
fn moved_url(document_url: &Url) -> Option<Url> {
    let moved = crate::host::try_state().and_then(|s| s.try_borrow().ok().and_then(|s| s.location_override.clone()));
    moved.and_then(|href| Url::parse_absolute(&href)).filter(|u| can_rewrite_url(document_url, u))
}

/// The address `document.cookie` reads and writes for: the document's
/// present URL.
pub(crate) fn cookie_url() -> Url {
    let document_url = with_env(|env| env.document_url());
    moved_url(&document_url).unwrap_or(document_url)
}

/// HTML "can have its URL rewritten": whether a document at `document`
/// may take `target` as its URL without a navigation (`pushState`,
/// `replaceState`, history traversal).
pub fn can_rewrite_url(document: &Url, target: &Url) -> bool {
    if document.scheme != target.scheme || document.username != target.username || document.password != target.password
        || document.has_host != target.has_host || document.host != target.host || document.port != target.port
    {
        return false;
    }
    match document.scheme.as_str() {
        "http" | "https" => true,
        "file" => document.path == target.path,
        _ => document.path == target.path && document.query == target.query,
    }
}

/// Throw the SecurityError of a history URL change the document may not make.
fn refuse_url_change(realm: &mut Realm, method: &str, url: &str) -> rabbithole_js::Value {
    let document = with_env(|env| env.document_url());
    crate::misc::dom_exception(realm, "SecurityError", &format!(
        "Failed to execute '{method}' on 'History': A history state object with URL '{url}' cannot be created in a document with URL '{document}'."))
}

/// A request of a document whose URL does not say who it is (about:blank,
/// about:srcdoc, `data:`, a sandboxed one) is made for that document's origin.
pub(crate) fn with_client_origin(mut req: rabbithole_net::Request) -> rabbithole_net::Request {
    let url = with_env(|env| env.document_url());
    if with_env(|env| env.opaque_origin()) {
        req.set_client(rabbithole_net::Initiator::Opaque(Some(url).filter(Url::is_http)));
    } else if !url.is_http() {
        req.set_client(rabbithole_net::Initiator::of_document(&with_env(|env| env.security_origin()), &url));
    }
    req
}

fn current_url() -> Url {
    Url::parse_absolute(&current_href()).unwrap_or_else(|| with_env(|env| env.document_url()))
}

// ------------------------------------------------------------- Location

/// The document of the running realm has no browsing context any more (a
/// removed frame's realm, see `crate::agent`): Location setters and
/// methods do nothing.
fn no_browsing_context() -> bool {
    !with_env(|env| env.has_browsing_context())
}

fn loc_get(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let which = native_data::<String>(realm).expect("component");
    let u = current_url();
    Ok(Value::str(&crate::fetch::url_component(&u, &which)))
}

/// Whether the script calling into this `Location` may navigate its browsing
/// context. The caller may be of another frame of the agent, whose sandbox
/// is the one that counts.
fn caller_may_navigate(realm: &mut Realm) -> bool {
    let Some(caller) = realm.frame_realm(0).filter(|&caller| caller != realm.current_realm) else { return true };
    if !crate::agent::multi_realm(realm) {
        return true;
    }
    let target = with_env(|env| env.frame_id());
    realm.in_realm(caller, |_| with_env(|env| crate::events::allowed_by_sandboxing(env, target)))
}

fn loc_set(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    if no_browsing_context() || !caller_may_navigate(realm) {
        return Ok(Value::Undefined);
    }
    let which = native_data::<String>(realm).expect("component");
    let v = arg_str(realm, args, 0)?;
    let mut u = current_url();
    match which.as_str() {
        "href" => {
            match crate::host::in_entry_realm(realm, base_url).join(&v) {
                Some(nu) => navigate_to(realm, nu, false),
                None => return Err(crate::misc::dom_exception(realm, "SyntaxError", &format!("Failed to set the 'href' property on 'Location': '{v}' is not a valid URL."))),
            }
            return Ok(Value::Undefined);
        }
        "hash" => {
            // Location's hash setter: an empty fragment, then the parser's
            // fragment state (percent-encoding) on the input.
            let input = v.strip_prefix('#').unwrap_or(&v);
            let mut nu = u.clone();
            if input.is_empty() {
                nu.fragment = Some(String::new());
            } else {
                nu.set_hash(&format!("#{input}"));
            }
            // Setting the current fragment again does nothing (no
            // navigation, no `hashchange`).
            if nu.fragment.as_deref().unwrap_or("") == u.fragment.as_deref().unwrap_or("") {
                return Ok(Value::Undefined);
            }
            navigate_fragment_in_script(realm, &u, nu, false);
            return Ok(Value::Undefined);
        }
        // The URL setters (URL Standard state overrides).
        "search" => u.set_search(&v),
        "pathname" => u.set_pathname(&v),
        "protocol" => u.set_protocol(&v),
        "host" => u.set_host(&v),
        "hostname" => u.set_hostname(&v),
        "port" => u.set_port(&v),
        _ => {}
    }
    navigate_to(realm, u, false);
    Ok(Value::Undefined)
}

/// `popstate` of a fragment navigation: at once, while `:target` is still the
/// old element (HTML "update document for history step application").
fn fire_popstate_now(realm: &mut Realm) {
    let id = crate::events::create_event(realm, "PopStateEvent", "popstate", &crate::EventInit::simple(false, false), true);
    let event_root = realm.native_root(Value::Object(id));
    realm.define_property(id, "state", Value::Null, ACC);
    crate::events::dispatch_object(realm, TargetKey::Window, id, None);
    realm.native_roots.truncate(event_root);
}

/// Queue `hashchange` (a task: listeners run after the script that changed
/// the fragment, like in browsers; a handler setting the hash again must
/// not recurse).
fn fire_hashchange(realm: &mut Realm, old: &str, new: &str) {
    let init = crate::EventInit::simple(false, false);
    let id = crate::events::create_event(realm, "HashChangeEvent", "hashchange", &init, true);
    let event_root = realm.native_root(Value::Object(id));
    realm.define_property(id, "oldURL", Value::str(old), ACC);
    realm.define_property(id, "newURL", Value::str(new), ACC);
    let f = realm.new_native_function("hashchange", 1, deliver_hashchange);
    add_timer(realm, Value::Object(f), 0.0, vec![Value::Object(id)], false);
    realm.native_roots.truncate(event_root);
}

fn deliver_hashchange(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    if let V::Object(id) = arg(args, 0).v() {
        crate::events::dispatch_object(realm, TargetKey::Window, id, None);
    }
    Ok(Value::Undefined)
}

/// Native embedder entry, called outside a running script stack.
pub(crate) fn navigate_fragment(realm: &mut Realm, old_url: &str, new_url: &str, push: bool, traversal: bool) {
    // A script may already have changed location.hash/pushState. Its override
    // is the actual previous location, not a stale embedder URL.
    let old = state().borrow().location_override.clone().unwrap_or_else(|| old_url.to_string());
    {
        let st = state();
        let mut st = st.borrow_mut();
        st.location_override = Some(new_url.to_string());
        if traversal {
            // Back/forward within this document: restore the entry's state
            // (the nearest entry with this URL; a fragment the embedder
            // reached on its own has none).
            let here = st.history_index;
            let found = (0..st.history_entries.len())
                .filter(|&i| st.history_entries[i].0 == new_url)
                .min_by_key(|&i| (i as isize - here as isize).unsigned_abs());
            match found {
                Some(i) => {
                    st.history_index = i;
                    st.history_state = st.history_entries[i].1.clone();
                }
                None => st.history_state = Value::Null,
            }
        } else if push {
            st.history_len += 1;
            if !st.history_entries.is_empty() {
                let i = st.history_index.min(st.history_entries.len() - 1);
                st.history_entries.truncate(i + 1);
                st.history_entries.push((new_url.to_string(), Value::Null));
                st.history_index = i + 1;
            }
            st.history_state = Value::Null;
        }
    }
    with_env(|env| env.history_url_changed(new_url));
    if !traversal {
        fire_popstate_now(realm);
    } else {
        let id = crate::events::create_event(realm, "PopStateEvent", "popstate", &crate::EventInit::simple(false, false), true);
        let event_root = realm.native_root(Value::Object(id));
        let value = state().borrow().history_state.clone();
        realm.define_property(id, "state", value, ACC);
        let deliver = realm.new_native_function("popstate", 1, deliver_hashchange);
        add_timer(realm, Value::Object(deliver), 0.0, vec![Value::Object(id)], false);
        realm.native_roots.truncate(event_root);
    }
    let old_fragment = Url::parse_absolute(&old).and_then(|u| u.fragment);
    let new_fragment = Url::parse_absolute(new_url).and_then(|u| u.fragment);
    if old_fragment != new_fragment { fire_hashchange(realm, &old, new_url); }
}

/// Navigate this browsing context to `u` (Location setters, `assign`,
/// `replace`, link activation). A URL that differs from the current one
/// only by a present fragment is a same-document fragment navigation
/// (HTML "navigate", step "navigate to a fragment"): the document, its
/// realm and its state stay; only the URL, history entry, scroll and
/// `hashchange` change. Everything else goes to the embedder.
pub(crate) fn navigate_to(realm: &mut Realm, u: Url, replace: bool) {
    navigate_link(realm, u, replace, None);
}

/// `navigate_to` for a link with its own referrer policy.
pub(crate) fn navigate_link(realm: &mut Realm, u: Url, replace: bool, policy: Option<rabbithole_net::ReferrerPolicy>) {
    let current = current_url();
    if u.fragment.is_some() && u.without_fragment() == current.without_fragment() {
        navigate_fragment_in_script(realm, &current, u, replace);
        return;
    }
    with_env(|env| env.navigate_link(u, replace, policy));
}

/// Same-document fragment navigation started by a script: update the
/// location, record the history entry for the embedder, scroll to the
/// fragment and queue `hashchange` when the fragment changed.
fn navigate_fragment_in_script(realm: &mut Realm, current: &Url, u: Url, replace: bool) {
    let old = current.to_string();
    let new = u.to_string();
    // Navigating to the URL already shown replaces its entry.
    let replace = replace || old == new;
    record_url_change(realm, &new, replace, Value::Null);
    state().borrow_mut().location_override = Some(new.clone());
    with_env(|env| env.history_url_changed(&new));
    fire_popstate_now(realm);
    // (A listener may have moved on: the target is where the URL is now.)
    if let Some(frag) = current_url().fragment {
        with_env(|env| env.indicate_fragment(&frag));
    }
    if current.fragment != u.fragment {
        fire_hashchange(realm, &old, &new);
    }
}

/// The document keeps its active history entry's state when its URL
/// changes during `document.open()`.
pub(crate) fn record_document_open_url(realm: &mut Realm, url: &Url) {
    let href = url.to_string();
    let history_state = state().borrow().history_state.clone();
    record_url_change(realm, &href, true, history_state);
    state().borrow_mut().location_override = Some(href);
}

/// Record a same-document URL change (fragment navigation, `pushState`,
/// `replaceState`) in the document's session history and queue it for the
/// embedder (address bar, back/forward list).
fn record_url_change(realm: &mut Realm, url: &str, replace: bool, value: Value) {
    root_value(realm, &value);
    let st = state();
    let mut st = st.borrow_mut();
    if st.history_entries.is_empty() {
        let first = st.location_override.clone().unwrap_or_else(|| with_env(|env| env.document_url().to_string()));
        let first_state = st.history_state.clone();
        st.history_entries.push((first, first_state));
        st.history_index = 0;
    }
    let i = st.history_index.min(st.history_entries.len() - 1);
    if replace {
        st.history_entries[i] = (url.to_string(), value.clone());
    } else {
        st.history_entries.truncate(i + 1);
        st.history_entries.push((url.to_string(), value.clone()));
        st.history_index = i + 1;
        st.history_len += 1;
    }
    st.history_state = value;
    push_session_change(&mut st.session_changes, SessionChange::Url { url: url.to_string(), replace });
}

fn loc_assign(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    if no_browsing_context() || !caller_may_navigate(realm) {
        return Ok(Value::Undefined);
    }
    let v = arg_str(realm, args, 0)?;
    if let Some(u) = crate::host::in_entry_realm(realm, current_url).join(&v) {
        navigate_to(realm, u, false);
    }
    Ok(Value::Undefined)
}

fn loc_replace(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    if no_browsing_context() || !caller_may_navigate(realm) {
        return Ok(Value::Undefined);
    }
    let v = arg_str(realm, args, 0)?;
    if let Some(u) = crate::host::in_entry_realm(realm, current_url).join(&v) {
        navigate_to(realm, u, true);
    }
    Ok(Value::Undefined)
}

fn loc_reload(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    if no_browsing_context() {
        return Ok(Value::Undefined);
    }
    // A reload is never a fragment navigation, even with a fragment.
    let u = current_url();
    // Reloading an about:blank document (an iframe's initial one, whose
    // own navigation may still be pending, e.g. lazy loading) leaves it.
    if u.is_blank_document() {
        return Ok(Value::Undefined);
    }
    with_env(|env| env.reload_document(u));
    Ok(Value::Undefined)
}

fn loc_to_string(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::str(&current_href()))
}

fn loc_ancestor_origins(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(realm.new_array_value(vec![]))
}

pub(crate) fn location_getter(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let l = state().borrow().protos.get("__location").copied();
    Ok(l.map(Value::Object).unwrap_or(Value::Undefined))
}

fn location_setter(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    if no_browsing_context() || !caller_may_navigate(realm) {
        return Ok(Value::Undefined);
    }
    let v = arg_str(realm, args, 0)?;
    if let Some(u) = crate::host::in_entry_realm(realm, current_url).join(&v) {
        navigate_to(realm, u, false);
    }
    Ok(Value::Undefined)
}

fn make_location(realm: &mut Realm) -> ObjectId {
    let p = define_class(realm, "Location", None, illegal_ctor);
    let o = realm.new_object_with_proto(Some(p));
    realm.set_class_name(o, "Location");
    for comp in ["href", "protocol", "host", "hostname", "port", "pathname", "search", "hash", "origin"] {
        let data: std::rc::Rc<dyn std::any::Any> = std::rc::Rc::new(comp.to_string());
        let g = realm.new_native_function_full(&format!("get {comp}"), 0, loc_get, Some(data.clone()), vec![], false);
        let s = if comp == "origin" { None } else { Some(Value::Object(realm.new_native_function_full(&format!("set {comp}"), 1, loc_set, Some(data), vec![], false))) };
        realm.define_accessor_values(o, comp, Some(Value::Object(g)), s, ACC);
    }
    realm.define_method(o, "assign", 1, loc_assign);
    realm.define_method(o, "replace", 1, loc_replace);
    realm.define_method(o, "reload", 0, loc_reload);
    realm.define_method(o, "toString", 0, loc_to_string);
    realm.define_accessor(o, "ancestorOrigins", Some(loc_ancestor_origins), None, ACC);
    realm.extra_roots.push(Value::Object(o));
    state().borrow_mut().protos.insert("__location", o);
    o
}

// -------------------------------------------------------------- History

fn hist_length(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::Number(state().borrow().history_len as f64))
}

fn hist_state(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(state().borrow().history_state.clone())
}

fn hist_scroll_restoration(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::str(if with_env(|env| env.manual_scroll_restoration()) { "manual" } else { "auto" }))
}

/// (A value that is not of the enumeration changes nothing.)
fn hist_set_scroll_restoration(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let value = realm.to_string(args.first().cloned().unwrap_or(Value::Undefined))?.to_string();
    if value == "auto" || value == "manual" {
        with_env(|env| env.set_manual_scroll_restoration(value == "manual"));
    }
    Ok(Value::Undefined)
}

fn hist_push(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    hist_update(realm, args, true)
}

fn hist_replace(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    hist_update(realm, args, false)
}

fn hist_update(realm: &mut Realm, args: &[Value], push: bool) -> JsResult<Value> {
    let st_val = arg(args, 0);
    let url = arg_str_opt(realm, args, 2)?;
    let current = current_url();
    let method = if push { "pushState" } else { "replaceState" };
    let target = match url {
        Some(u) => match current.join(&u) {
            Some(target) => target,
            None => return Err(refuse_url_change(realm, method, &u)),
        },
        None => current,
    };
    if !can_rewrite_url(&with_env(|env| env.document_url()), &target) {
        return Err(refuse_url_change(realm, method, &target.to_string()));
    }
    let href = target.to_string();
    record_url_change(realm, &href, !push, st_val);
    state().borrow_mut().location_override = Some(href.clone());
    with_env(|env| env.history_url_changed(&href));
    Ok(Value::Undefined)
}

/// `__rhNative.historyTraverse(delta, state, url)`: the session history
/// script (navigation.js) moved to another entry of this document: set the
/// location and state, and tell the embedder. Events are the caller's.
pub(crate) fn history_traverse_native(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let delta = match arg(args, 0).v() {
        V::Number(n) if n.is_finite() => n.trunc().clamp(-1e6, 1e6) as i32,
        _ => return Ok(Value::Undefined),
    };
    let value = arg(args, 1);
    let url = arg_str(realm, args, 2)?;
    let Some(target) = current_url().join(&url) else { return Ok(Value::Undefined) };
    // The URL comes from script objects: check it like a new one.
    if !can_rewrite_url(&with_env(|env| env.document_url()), &target) {
        return Err(refuse_url_change(realm, "go", &target.to_string()));
    }
    root_value(realm, &value);
    let href = target.to_string();
    let st = state();
    let mut st = st.borrow_mut();
    if !st.history_entries.is_empty() {
        let i = (st.history_index as i64 + delta as i64).clamp(0, st.history_entries.len() as i64 - 1) as usize;
        st.history_index = i;
        st.history_entries[i] = (href.clone(), value.clone());
    }
    st.history_state = value;
    st.location_override = Some(href.clone());
    push_session_change(&mut st.session_changes, SessionChange::Traversed { delta, url: href.clone() });
    drop(st);
    with_env(|env| env.history_url_changed(&href));
    Ok(Value::Undefined)
}

/// Queue a session change; an embedder that never drains them keeps only
/// the latest few.
fn push_session_change(queue: &mut Vec<SessionChange>, change: SessionChange) {
    const MAX: usize = 256;
    if queue.len() >= MAX {
        queue.drain(..queue.len() + 1 - MAX);
    }
    queue.push(change);
}

fn hist_back(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    traverse(realm, -1)
}

fn hist_forward(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    traverse(realm, 1)
}

fn hist_go(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let delta = match arg(args, 0).v() {
        V::Number(n) if n.is_finite() => n.trunc().clamp(-1e6, 1e6) as i32,
        _ => 0,
    };
    traverse(realm, delta)
}

/// Traversal belongs to the embedder's session history: queue it. `go(0)`
/// reloads the document.
fn traverse(_realm: &mut Realm, delta: i32) -> JsResult<Value> {
    if delta == 0 {
        let u = current_url();
        with_env(|env| env.navigate(u, true));
    } else {
        push_session_change(&mut state().borrow_mut().session_changes, SessionChange::Go(delta));
    }
    Ok(Value::Undefined)
}

fn make_history(realm: &mut Realm) -> ObjectId {
    let p = define_class(realm, "History", None, illegal_ctor);
    let o = realm.new_object_with_proto(Some(p));
    realm.define_accessor(o, "length", Some(hist_length), None, ACC);
    realm.define_accessor(o, "state", Some(hist_state), None, ACC);
    realm.define_accessor(o, "scrollRestoration", Some(hist_scroll_restoration), Some(hist_set_scroll_restoration), ACC);
    realm.define_method(o, "pushState", 3, hist_push);
    realm.define_method(o, "replaceState", 3, hist_replace);
    realm.define_method(o, "back", 0, hist_back);
    realm.define_method(o, "forward", 0, hist_forward);
    realm.define_method(o, "go", 1, hist_go);
    realm.extra_roots.push(Value::Object(o));
    o
}

// ------------------------------------------------------------- Navigator

fn nav_user_agent(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::str(&with_env(|env| env.user_agent())))
}

/// `navigator.appVersion`: the User-Agent without its `Mozilla/` prefix.
fn nav_app_version(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let ua = with_env(|env| env.user_agent());
    Ok(Value::str(ua.strip_prefix("Mozilla/").unwrap_or(&ua)))
}

/// `navigator.vendor`: what Chromium-based engines report with a
/// Chromium-compatible User-Agent, empty otherwise.
fn nav_vendor(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let ua = with_env(|env| env.user_agent());
    Ok(Value::str(if chromium_major(&ua).is_some() { "Google Inc." } else { "" }))
}

/// Bytes of beacons still in flight, against the keepalive quota.
const BEACON_QUOTA: usize = 64 * 1024;
rabbithole_tls::thread_local! {
    static BEACONS: std::cell::RefCell<Vec<(u64, std::sync::mpsc::Receiver<Result<rabbithole_net::Response, String>>, usize)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// `navigator.sendBeacon(url, data)`: queue a credentialed keepalive POST
/// in the background. Returns false when the body exceeds what is left of
/// the 64 KiB keepalive quota shared by the frame's beacons still in flight.
fn nav_send_beacon(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    if args.is_empty() {
        return Err(realm.throw_type_error("Failed to execute 'sendBeacon' on 'Navigator': 1 argument required, but only 0 present."));
    }
    let url = arg_str(realm, args, 0)?;
    let Some(u) = resolve_url(&url) else {
        return Err(realm.throw_type_error(&format!("Failed to execute 'sendBeacon' on 'Navigator': Invalid URL '{url}'")));
    };
    if !u.is_http() {
        return Err(realm.throw_type_error(&format!("Failed to execute 'sendBeacon' on 'Navigator': Beacons are only supported over HTTP(S), not '{url}'")));
    }
    // connect-src governs beacons; a blocked one is reported and refused.
    if crate::csp::blocks(realm, "connect-src", &u, None, None) {
        return Ok(Value::Bool(false));
    }
    // As with WebSockets, a declared local target still needs a grant.
    if with_env(|env| env.security_origin()).starts_with("https:") && !rabbithole_net::cookies::is_secure_url(&u)
        && !crate::fetch::can_defer_local_check(&u)
    {
        return Ok(Value::Bool(false));
    }
    let data = arg(args, 1);
    let (bytes, content_type) = if data.is_undefined() || data.is_null() {
        (Vec::new(), None)
    } else {
        crate::fetch::body_bytes_from_value(realm, &data)?
    };
    let size = bytes.len();
    let frame = with_env(|env| env.frame_id());
    let in_flight = BEACONS.with(|b| {
        let mut b = b.borrow_mut();
        b.retain(|(_, rx, _)| matches!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)));
        b.iter().filter(|(f, _, _)| *f == frame).map(|(_, _, n)| n).sum::<usize>()
    });
    if size > BEACON_QUOTA.saturating_sub(in_flight) {
        return Ok(Value::Bool(false));
    }
    // A CORS-safelisted (or absent) Content-Type makes a no-cors request;
    // any other type goes through CORS (and its preflight).
    let safelisted = content_type.as_deref().is_none_or(|ct| {
        let essence = ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
        matches!(essence.as_str(), "application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain")
    });
    let mode = if safelisted { rabbithole_net::RequestMode::NoCors } else { rabbithole_net::RequestMode::Cors };
    let mut req = rabbithole_net::Request::post(u, rabbithole_net::Body { content_type: content_type.unwrap_or_default(), data: bytes });
    if data.is_undefined() || data.is_null() {
        req.body = None;
    }
    let (referer, policy) = with_env(|env| (env.document_url(), env.referrer_policy()));
    let req = req.with_dest(rabbithole_net::Destination::Empty).with_referer(referrer_source(referer)).with_referrer_policy(policy).with_mode(mode, rabbithole_net::CredentialsMode::Include);
    let mut req = with_client_origin(req);
    req.beacon = true;
    match with_env(|env| env.fetch_background(req.clone())) {
        Some(rx) => BEACONS.with(|b| b.borrow_mut().push((frame, rx, size))),
        // Environments without background requests (tests, embedders).
        None => {
            let _ = with_env(|env| env.fetch(req));
        }
    }
    Ok(Value::Bool(true))
}

fn resolved_undefined(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let (p, resolve, _) = realm.new_promise();
    realm.call(Value::Object(resolve), Value::Undefined, &[Value::Undefined])?;
    Ok(Value::Object(p))
}

fn resolved_empty_string(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let (p, resolve, _) = realm.new_promise();
    realm.call(Value::Object(resolve), Value::Undefined, &[Value::str("")])?;
    Ok(Value::Object(p))
}

fn nav_languages(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let tags = accepted_languages().into_iter().map(|t| Value::str(&t)).collect();
    Ok(realm.new_array_value(tags))
}

fn nav_language(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::str(&accepted_languages()[0]))
}

/// The language tags of the `Accept-Language` the page's requests carry,
/// in order and without weights (never empty).
fn accepted_languages() -> Vec<String> {
    let header = with_env(|env| env.accept_language());
    let mut tags: Vec<String> = header
        .split(',')
        .filter_map(|part| {
            let tag = part.split(';').next()?.trim();
            (!tag.is_empty() && tag != "*" && tag.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')).then(|| tag.to_string())
        })
        .collect();
    if tags.is_empty() {
        tags.push("en-US".to_string());
    }
    tags
}

fn nav_get_battery(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let b = object_from(realm, vec![("charging", Value::Bool(true)), ("level", Value::Number(1.0)), ("chargingTime", Value::Number(0.0)), ("dischargingTime", Value::Number(f64::INFINITY))]);
    let (p, resolve, _) = realm.new_promise();
    realm.call(Value::Object(resolve), Value::Undefined, &[b])?;
    Ok(Value::Object(p))
}

/// Major version of a Chromium-based User-Agent (`Chrome/142.0…`), if the
/// User-Agent is one.
fn chromium_major(ua: &str) -> Option<String> {
    let rest = &ua[ua.find("Chrome/")? + 7..];
    let major: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    (!major.is_empty()).then_some(major)
}

fn ua_platform() -> &'static str {
    if cfg!(target_os = "android") {
        "Android"
    } else if cfg!(windows) {
        "Windows"
    } else if cfg!(target_os = "macos") {
        "macOS"
    } else {
        "Linux"
    }
}

/// `[{brand, version}]` in the order of the `Sec-CH-UA` request header
/// (Chromium's GREASE brand algorithm, shared with the network layer).
fn ua_brands(realm: &mut Realm, major: &str, full: bool) -> Value {
    let m: u32 = major.parse().unwrap_or(rabbithole_net::CHROME_MAJOR);
    let mut list = Vec::new();
    for (b, ver) in rabbithole_net::ua_hints::brand_list(m, rabbithole_net::ua_hints::PRODUCT_BRAND, full) {
        let o = object_from(realm, vec![("brand", Value::str(&b)), ("version", Value::str(&ver))]);
        list.push(o);
    }
    realm.new_array_value(list)
}

fn current_ua_major() -> String {
    chromium_major(&with_env(|env| env.user_agent())).unwrap_or_default()
}

/// `navigator.userAgentData` (User-Agent Client Hints): present when the
/// User-Agent is the Chromium-compatible one (it then matches the
/// `Sec-CH-UA*` headers sent with requests), absent for the bot identity.
fn nav_user_agent_data(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    if chromium_major(&with_env(|env| env.user_agent())).is_none() {
        return Ok(Value::Undefined);
    }
    let data = realm.current_native().and_then(|n| realm.native_captures(n).first().cloned()).unwrap_or(Value::Undefined);
    Ok(data)
}

fn uad_brands(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let major = current_ua_major();
    Ok(ua_brands(realm, &major, false))
}

fn uad_mobile(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::Bool(cfg!(target_os = "android")))
}

fn uad_platform(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::str(ua_platform()))
}

fn uad_low_entropy(realm: &mut Realm) -> Vec<(&'static str, Value)> {
    let major = current_ua_major();
    let brands = ua_brands(realm, &major, false);
    vec![("brands", brands), ("mobile", Value::Bool(cfg!(target_os = "android"))), ("platform", Value::str(ua_platform()))]
}

fn uad_to_json(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let pairs = uad_low_entropy(realm);
    Ok(object_from(realm, pairs))
}

/// `getHighEntropyValues(hints)`: the low-entropy values plus each
/// requested hint we know.
fn uad_high_entropy(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let mut hints: Vec<String> = Vec::new();
    if let Some(V::Object(arr)) = args.first().map(Value::v) {
        let len = realm.get_str(Value::Object(arr), "length")?;
        let n = realm.to_number(len)? as usize;
        for i in 0..n.min(64) {
            let v = realm.get(Value::Object(arr), PropertyKey::index(i as u32))?;
            hints.push(realm.to_rust_string(v)?);
        }
    }
    let major = current_ua_major();
    let mut pairs = uad_low_entropy(realm);
    for h in &hints {
        let v = match h.as_str() {
            // Chromium on Android reports neither architecture nor bitness.
            "architecture" => Value::str(if cfg!(target_os = "android") { "" } else if cfg!(target_arch = "aarch64") { "arm" } else { "x86" }),
            "bitness" => Value::str(if cfg!(target_os = "android") { "" } else if cfg!(target_pointer_width = "64") { "64" } else { "32" }),
            "model" => Value::str(if cfg!(target_os = "android") { "K" } else { "" }),
            // UA Client Hints §3.10 returns an empty version for the Linux platform.
            "platformVersion" => Value::str(if cfg!(target_os = "android") { "10.0.0" } else if cfg!(windows) { "15.0.0" } else if cfg!(target_os = "macos") { "15.0.0" } else { "" }),
            "uaFullVersion" => Value::str(&if major == rabbithole_net::CHROME_MAJOR.to_string() { rabbithole_net::ua_hints::CHROME_FULL_VERSION.to_string() } else { format!("{major}.0.0.0") }),
            "fullVersionList" => ua_brands(realm, &major, true),
            "wow64" => Value::Bool(false),
            "formFactors" => {
                let d = Value::str(if cfg!(target_os = "android") { "Mobile" } else { "Desktop" });
                realm.new_array_value(vec![d])
            }
            _ => continue,
        };
        let key: &'static str = match h.as_str() {
            "architecture" => "architecture",
            "bitness" => "bitness",
            "model" => "model",
            "platformVersion" => "platformVersion",
            "uaFullVersion" => "uaFullVersion",
            "fullVersionList" => "fullVersionList",
            "wow64" => "wow64",
            _ => "formFactors",
        };
        pairs.push((key, v));
    }
    let o = object_from(realm, pairs);
    let (p, resolve, _) = realm.new_promise();
    realm.call(Value::Object(resolve), Value::Undefined, &[o])?;
    Ok(Value::Object(p))
}

fn make_navigator(realm: &mut Realm) -> ObjectId {
    // Dates and numbers without a locale speak the language of `navigator.language`.
    rabbithole_js::builtins::intl::set_default_locale(&accepted_languages()[0]);
    let p = define_class(realm, "Navigator", None, illegal_ctor);
    let o = realm.new_object_with_proto(Some(p));
    realm.define_accessor(o, "userAgent", Some(nav_user_agent), None, ACC);
    realm.define_accessor(o, "appVersion", Some(nav_app_version), None, ACC);
    realm.define_accessor(o, "vendor", Some(nav_vendor), None, ACC);
    realm.define_accessor(o, "languages", Some(nav_languages), None, ACC);
    realm.define_accessor(o, "language", Some(nav_language), None, ACC);
    for (k, v) in [
        ("platform", Value::str(if cfg!(target_os = "android") { "Linux armv8l" } else if cfg!(windows) { "Win32" } else if cfg!(target_os = "macos") { "MacIntel" } else { "Linux x86_64" })),
        ("appName", Value::str("Netscape")),
        ("appCodeName", Value::str("Mozilla")),
        ("product", Value::str("Gecko")),
        ("productSub", Value::str("20030107")),
        ("vendorSub", Value::str("")),
        ("onLine", Value::Bool(true)),
        ("cookieEnabled", Value::Bool(true)),
        ("hardwareConcurrency", Value::Number(std::thread::available_parallelism().map_or(4, |n| n.get()) as f64)),
        ("maxTouchPoints", Value::Number(if cfg!(target_os = "android") { 5.0 } else { 0.0 })),
        ("doNotTrack", Value::Null),
        ("pdfViewerEnabled", Value::Bool(false)),
        ("webdriver", Value::Bool(false)),
        ("deviceMemory", Value::Number(8.0)),
    ] {
        realm.define_property(o, k, v, ACC);
    }
    let uad_proto = define_class(realm, "NavigatorUAData", None, illegal_ctor);
    realm.define_accessor(uad_proto, "brands", Some(uad_brands), None, ACC);
    realm.define_accessor(uad_proto, "mobile", Some(uad_mobile), None, ACC);
    realm.define_accessor(uad_proto, "platform", Some(uad_platform), None, ACC);
    realm.define_method(uad_proto, "getHighEntropyValues", 1, uad_high_entropy);
    realm.define_method(uad_proto, "toJSON", 0, uad_to_json);
    let uad = realm.new_object_with_proto(Some(uad_proto));
    let getter = realm.new_native_function_full("get userAgentData", 0, nav_user_agent_data, None, vec![Value::Object(uad)], false);
    realm.define_accessor_values(o, "userAgentData", Some(Value::Object(getter)), None, ACC);
    let plugins = realm.new_array_value(vec![]);
    realm.define_property(o, "plugins", plugins.clone(), ACC);
    realm.define_property(o, "mimeTypes", plugins, ACC);
    let clipboard = realm.new_object();
    realm.define_method(clipboard, "writeText", 1, resolved_undefined);
    realm.define_method(clipboard, "readText", 0, resolved_empty_string);
    realm.define_property(o, "clipboard", Value::Object(clipboard), ACC);
    let perms = realm.new_object();
    realm.define_method(perms, "query", 1, permissions_query);
    realm.define_property(o, "permissions", Value::Object(perms), ACC);
    let conn = object_from(realm, vec![("effectiveType", Value::str("4g")), ("downlink", Value::Number(10.0)), ("rtt", Value::Number(50.0)), ("saveData", Value::Bool(false))]);
    realm.define_property(o, "connection", conn, ACC);
    let sw = realm.new_object();
    realm.define_method(sw, "register", 1, rejected_not_supported);
    realm.define_method(sw, "getRegistration", 0, resolved_undefined);
    realm.define_method(sw, "getRegistrations", 0, resolved_empty_array);
    realm.define_method(sw, "addEventListener", 2, noop);
    realm.define_property(sw, "controller", Value::Null, ACC);
    let (ready, _, _) = realm.new_promise();
    realm.define_property(sw, "ready", Value::Object(ready), ACC);
    realm.define_property(o, "serviceWorker", Value::Object(sw), ACC);
    let md = realm.new_object();
    realm.define_method(md, "enumerateDevices", 0, resolved_empty_array);
    realm.define_method(md, "getUserMedia", 1, rejected_not_supported);
    realm.define_property(o, "mediaDevices", Value::Object(md), ACC);
    let geo = realm.new_object();
    realm.define_method(geo, "getCurrentPosition", 1, noop);
    realm.define_method(geo, "watchPosition", 1, noop);
    realm.define_method(geo, "clearWatch", 1, noop);
    realm.define_property(o, "geolocation", Value::Object(geo), ACC);
    let storage = realm.new_object();
    realm.define_method(storage, "estimate", 0, resolved_undefined);
    realm.define_property(o, "storage", Value::Object(storage), ACC);
    realm.define_method(o, "sendBeacon", 1, nav_send_beacon);
    realm.define_method(o, "javaEnabled", 0, ret_false);
    realm.define_method(o, "vibrate", 1, ret_false);
    realm.define_method(o, "getBattery", 0, nav_get_battery);
    realm.define_method(o, "registerProtocolHandler", 2, noop);
    realm.define_method(o, "share", 1, rejected_not_supported);
    realm.define_method(o, "canShare", 1, ret_false);
    realm.define_method(o, "requestMediaKeySystemAccess", 2, rejected_not_supported);
    realm.extra_roots.push(Value::Object(o));
    o
}

fn permissions_query(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let status = object_from(realm, vec![("state", Value::str("denied")), ("onchange", Value::Null)]);
    if let V::Object(s) = status.v() {
        realm.define_method(s, "addEventListener", 2, noop);
    }
    let (p, resolve, _) = realm.new_promise();
    realm.call(Value::Object(resolve), Value::Undefined, &[status])?;
    Ok(Value::Object(p))
}

fn rejected_not_supported(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let (p, _, reject) = realm.new_promise();
    let e = crate::misc::dom_exception(realm, "NotSupportedError", "Not supported");
    realm.call(Value::Object(reject), Value::Undefined, &[e])?;
    Ok(Value::Object(p))
}

fn resolved_empty_array(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let (p, resolve, _) = realm.new_promise();
    let a = realm.new_array_value(vec![]);
    realm.call(Value::Object(resolve), Value::Undefined, &[a])?;
    Ok(Value::Object(p))
}

fn noop(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::Undefined)
}

fn ret_false(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::Bool(false))
}

fn ret_true(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::Bool(true))
}

// ------------------------------------------------------- screen / viewport

/// Marks the `screen` object (brand check of the Screen attributes).
struct ScreenData;

fn this_screen(realm: &mut Realm, this: &Value) -> JsResult<()> {
    match this.v() {
        V::Object(o) if realm.host_data::<ScreenData>(o).is_some() => Ok(()),
        _ => Err(realm.throw_type_error("Illegal invocation")),
    }
}

pub(crate) fn viewport_width(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::Number(with_env(|env| env.fresh_viewport().0) as f64))
}

pub(crate) fn viewport_height(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::Number(with_env(|env| env.fresh_viewport().1) as f64))
}

/// The scale (`index` 0) or the offset (1: x, 2: y) of the visual viewport,
/// or its scale on the layout viewport (3).
pub(crate) fn visual_viewport(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let index = realm.to_number(args.first().cloned().unwrap_or(Value::Undefined))?;
    let ((scale, x, y), zoom) = with_env(|env| (env.visual_viewport(), env.layout_zoom()));
    let value = if index == 1.0 { x } else if index == 2.0 { y } else if index == 3.0 { scale } else { scale * zoom };
    Ok(Value::Number(crate::element::exact(value)))
}

/// `innerWidth` / `innerHeight` are integers (CSSOM View: the viewport
/// size rounded); `visualViewport` keeps the fractional size.
fn inner_size(v: f32) -> f64 {
    f64::from(v).round()
}

fn screen_width(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    this_screen(realm, &this)?;
    Ok(Value::Number(inner_size(with_env(|env| env.screen_size().unwrap_or_else(|| env.fresh_viewport()).0))))
}

fn screen_height(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    this_screen(realm, &this)?;
    Ok(Value::Number(inner_size(with_env(|env| env.screen_size().unwrap_or_else(|| env.fresh_viewport()).1))))
}

fn screen_depth(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    this_screen(realm, &this)?;
    Ok(Value::Number(24.0))
}

fn make_screen(realm: &mut Realm) -> ObjectId {
    // (CSSOM View: Screen is not an EventTarget.)
    let p = define_class(realm, "Screen", None, illegal_ctor);
    let o = realm.new_object_with_proto(Some(p));
    realm.set_host_data(o, Box::new(ScreenData), rabbithole_js::Holds::Nothing);
    realm.set_class_name(o, "Screen");
    for name in ["width", "availWidth"] {
        realm.define_accessor(p, name, Some(screen_width), None, ACC);
    }
    for name in ["height", "availHeight"] {
        realm.define_accessor(p, name, Some(screen_height), None, ACC);
    }
    realm.define_accessor(p, "colorDepth", Some(screen_depth), None, ACC);
    realm.define_accessor(p, "pixelDepth", Some(screen_depth), None, ACC);
    realm.define_property(o, "availLeft", Value::Number(0.0), ACC);
    realm.define_property(o, "availTop", Value::Number(0.0), ACC);
    realm.define_property(o, "onchange", Value::Null, ALL);
    // ScreenOrientation: an EventTarget ("change") with a fixed landscape type.
    let op = define_class(realm, "ScreenOrientation", Some("EventTarget"), illegal_ctor);
    realm.define_method(op, "lock", 1, rejected_not_supported);
    realm.define_method(op, "unlock", 0, noop);
    let oo = realm.new_object_with_proto(Some(op));
    realm.set_class_name(oo, "ScreenOrientation");
    realm.define_property(oo, "type", Value::str("landscape-primary"), ACC);
    realm.define_property(oo, "angle", Value::Number(0.0), ACC);
    realm.define_property(oo, "onchange", Value::Null, ALL);
    realm.define_property(o, "orientation", Value::Object(oo), ACC);
    realm.extra_roots.push(Value::Object(o));
    o
}

fn win_inner_width(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    window_receiver(realm, &this)?;
    Ok(Value::Number(inner_size(with_env(|env| env.inner_size().0))))
}

fn win_inner_height(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    window_receiver(realm, &this)?;
    Ok(Value::Number(inner_size(with_env(|env| env.inner_size().1))))
}

fn win_device_pixel_ratio(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    window_receiver(realm, &this)?;
    Ok(Value::Number(f64::from(with_env(|env| env.device_pixel_ratio()))))
}

fn win_screen_x(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    window_receiver(realm, &this)?;
    Ok(Value::Number(with_env(|env| env.window_screen_position().0) as f64))
}

fn win_screen_y(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    window_receiver(realm, &this)?;
    Ok(Value::Number(with_env(|env| env.window_screen_position().1) as f64))
}

fn win_scroll_x(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    window_receiver(realm, &this)?;
    Ok(Value::Number(crate::element::exact(with_env(|env| env.scroll_settled().0))))
}

fn win_scroll_y(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    window_receiver(realm, &this)?;
    Ok(Value::Number(crate::element::exact(with_env(|env| env.scroll_settled().1))))
}

fn win_scroll_to(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let (x, y, behavior) = crate::element::scroll_to_args(realm, args)?;
    crate::element::with_scroll_behavior(behavior, || {
        with_env(|env| {
            let (cx, cy) = env.scroll();
            let nx = x.map(|v| v as f32).unwrap_or(cx);
            let ny = y.map(|v| v as f32).unwrap_or(cy);
            env.set_scroll(nx, ny);
        })
    });
    Ok(Value::Undefined)
}

fn win_scroll_by(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let (x, y, behavior) = crate::element::scroll_to_args(realm, args)?;
    crate::element::with_scroll_behavior(behavior, || {
        with_env(|env| {
            let (cx, cy) = env.scroll();
            env.set_scroll_relative(true);
            env.set_scroll(cx + x.unwrap_or(0.0) as f32, cy + y.unwrap_or(0.0) as f32);
            env.set_scroll_relative(false);
        })
    });
    Ok(Value::Undefined)
}

// ----------------------------------------------------------------- timers

/// The callback, delay and arguments of setTimeout/setInterval; `None`
/// when Content Security Policy refuses to compile string code (the timer
/// is not created and the call returns 0).
fn timer_callback_args(realm: &mut Realm, args: &[Value], method: &str) -> JsResult<Option<(Value, f64, Vec<Value>)>> {
    let cb = arg(args, 0);
    let cb = if realm.is_callable(&cb) {
        cb
    } else {
        // (Function or TrustedScript or DOMString): string code, through
        // Trusted Types, compiled to a function.
        let worker = state().borrow().worker_info.is_some();
        let sink = format!("{} {method}", if worker { "WorkerGlobalScope" } else { "Window" });
        let code = crate::csp::trusted_string(realm, "TrustedScript", cb, &sink)?;
        if crate::csp::ensure_can_compile_strings(realm, "timer", &code).is_err() {
            return Ok(None);
        }
        let src = format!("(function() {{\n{}\n}})", code);
        realm.eval_for_running_script(&src, "timer")?
    };
    let delay = match (args.get(1)).map(Value::v) {
        None | Some(V::Undefined) => 0.0,
        Some(v) => realm.to_number(v.to_value())?,
    };
    let delay = if delay.is_nan() || delay < 0.0 { 0.0 } else { delay };
    // HTML "timer initialisation steps": a timer created by a timer task whose nesting level is above 5 waits at
    // least 4 ms. `cur_chain` is the nesting level of the task being run (0 outside timers).
    let delay = if state().borrow().cur_chain > 5 && delay < 4.0 { 4.0 } else { delay };
    let extra: Vec<Value> = args.iter().skip(2).cloned().collect();
    Ok(Some((cb, delay, extra)))
}

pub(crate) fn add_timer(realm: &mut Realm, cb: Value, delay: f64, args: Vec<Value>, repeat: bool) -> u32 {
    schedule(realm, cb, delay, args, if repeat { Task::Interval } else { Task::Timeout })
}

pub(crate) fn defer_host_task(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let cb = arg(args, 0);
    if !realm.is_callable(&cb) {
        return Err(realm.throw_type_error("The callback provided as parameter 1 is not a function."));
    }
    let delay = realm.to_number(arg(args, 1))?.max(0.0);
    schedule(realm, cb, delay, Vec::new(), Task::Host);
    Ok(Value::Undefined)
}

enum Task {
    Timeout,
    Interval,
    Host,
}

fn schedule(realm: &mut Realm, cb: Value, delay: f64, args: Vec<Value>, task: Task) -> u32 {
    let now = with_env(|env| env.now_ms());
    root_value(realm, &cb);
    for a in &args {
        root_value(realm, a);
    }
    let st = state();
    let mut st = st.borrow_mut();
    let id = st.next_timer_id;
    st.next_timer_id += 1;
    let host_task = matches!(task, Task::Host);
    let chain = if host_task { 0 } else { st.cur_chain };
    let interval = matches!(task, Task::Interval).then_some(delay.max(4.0));
    st.timers.push(Timer { id, due: now + delay, callback: cb, args, interval, host_task, chain });
    id
}

/// Queue a task on the event loop to run native `f`.
pub(crate) fn queue_task(realm: &mut Realm, name: &str, f: rabbithole_js::NativeFn) {
    let cb = realm.new_native_function(name, 0, f);
    // These tasks only dispatch events: they hold Rust values and node ids, and the dispatch roots what it
    // creates, exactly as when the host loop runs it at top level. The collector may run inside the listeners.
    realm.set_gc_safe(cb);
    schedule(realm, Value::Object(cb), 0.0, Vec::new(), Task::Host);
}

fn set_timeout(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let Some((cb, delay, extra)) = timer_callback_args(realm, args, "setTimeout")? else { return Ok(Value::Number(0.0)) };
    Ok(Value::Number(add_timer(realm, cb, delay, extra, false) as f64))
}

fn set_interval(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let Some((cb, delay, extra)) = timer_callback_args(realm, args, "setInterval")? else { return Ok(Value::Number(0.0)) };
    Ok(Value::Number(add_timer(realm, cb, delay, extra, true) as f64))
}

pub(crate) fn clear_timer(realm: &mut Realm, id: u32) {
    let removed = {
        let st = state();
        let mut st = st.borrow_mut();
        let pos = st.timers.iter().position(|t| !t.host_task && t.id == id);
        pos.map(|p| st.timers.remove(p))
    };
    if let Some(t) = removed {
        unroot_value(realm, &t.callback);
        for a in &t.args {
            unroot_value(realm, a);
        }
    }
}

fn clear_timeout(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    if let Some(v) = args.first() {
        if let Ok(n) = realm.to_number(v.clone()) {
            if n.is_finite() {
                clear_timer(realm, n as u32);
            }
        }
    }
    Ok(Value::Undefined)
}

fn request_animation_frame(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let cb = arg(args, 0);
    if !realm.is_callable(&cb) {
        return Err(realm.throw_type_error("The callback provided as parameter 1 is not a function."));
    }
    root_value(realm, &cb);
    let st = state();
    let mut st = st.borrow_mut();
    let id = st.next_timer_id;
    st.next_timer_id += 1;
    st.rafs.push(RafCallback { id, callback: cb });
    Ok(Value::Number(id as f64))
}

fn cancel_animation_frame(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let id = realm.to_number(arg(args, 0))? as u32;
    let removed = {
        let st = state();
        let mut st = st.borrow_mut();
        let pos = st.rafs.iter().position(|r| r.id == id);
        pos.map(|p| st.rafs.remove(p))
    };
    if let Some(r) = removed {
        unroot_value(realm, &r.callback);
    }
    Ok(Value::Undefined)
}

fn request_idle_callback(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let cb = arg(args, 0);
    let f = realm.new_native_function_full("idleWrapper", 0, idle_wrapper, None, vec![cb.clone()], false);
    root_value(realm, &cb);
    Ok(Value::Number(add_timer(realm, Value::Object(f), 1.0, vec![], false) as f64))
}

fn idle_wrapper(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let caps = native_captures(realm);
    let Some(cb) = caps.first().cloned() else { return Ok(Value::Undefined) };
    let deadline = realm.new_object();
    realm.define_method(deadline, "timeRemaining", 0, idle_time_remaining);
    realm.define_property(deadline, "didTimeout", Value::Bool(false), ACC);
    realm.call(cb, Value::Undefined, &[Value::Object(deadline)])
}

fn idle_time_remaining(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::Number(50.0))
}

fn queue_microtask(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let cb = arg(args, 0);
    if !realm.is_callable(&cb) {
        return Err(realm.throw_type_error("The callback provided as parameter 1 is not a function."));
    }
    realm.enqueue_callback(cb, Value::Undefined, vec![]);
    Ok(Value::Undefined)
}

// ---------------------------------------------------------------- dialogs

fn win_alert(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let msg = arg_str_opt(realm, args, 0)?.unwrap_or_default();
    with_env(|env| env.alert(&msg));
    Ok(Value::Undefined)
}

fn win_confirm(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let msg = arg_str_opt(realm, args, 0)?.unwrap_or_default();
    Ok(Value::Bool(with_env(|env| env.confirm(&msg))))
}

fn win_prompt(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let msg = arg_str_opt(realm, args, 0)?.unwrap_or_default();
    let def = arg_str_opt(realm, args, 1)?.unwrap_or_default();
    Ok(match with_env(|env| env.prompt(&msg, &def)) {
        Some(s) => Value::str(&s),
        None => Value::Null,
    })
}

fn win_open(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    crate::windows::open(realm, args)
}

fn win_post_message(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let data = arg(args, 0);
    root_value(realm, &data);
    let f = realm.new_native_function_full("postMessageDeliver", 0, post_message_deliver, None, vec![data], false);
    realm.enqueue_callback(Value::Object(f), Value::Undefined, vec![]);
    Ok(Value::Undefined)
}

fn post_message_deliver(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let caps = native_captures(realm);
    let data = caps.first().cloned().unwrap_or(Value::Undefined);
    let init = crate::EventInit::simple(false, false);
    let id = crate::events::create_event(realm, "MessageEvent", "message", &init, true);
    realm.define_property(id, "data", data.clone(), ACC);
    realm.define_property(id, "origin", Value::str(&with_env(|env| env.security_origin())), ACC);
    let w = crate::events::window_value(realm);
    realm.define_property(id, "source", w, ACC);
    let ports = realm.new_array_value(vec![]);
    realm.define_property(id, "ports", ports, ACC);
    crate::events::dispatch_object(realm, TargetKey::Window, id, None);
    unroot_value(realm, &data);
    Ok(Value::Undefined)
}

fn win_get_selection(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    crate::misc::selection_object(realm)
}

fn win_self(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(crate::events::window_value(realm))
}

fn win_document(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::Object(state().borrow().document_obj))
}

fn win_event(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let _ = realm;
    Ok(state().borrow().event_stack.last().map(|e| Value::Object(*e)).unwrap_or(Value::Undefined))
}

fn win_origin(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::str(&with_env(|env| env.security_origin())))
}

fn win_is_secure(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let url = current_url();
    // about:blank and about:srcdoc documents are as secure as the origin
    // they inherit from their creator.
    if url.is_inherited_document() {
        let origin = with_env(|env| env.security_origin());
        return Ok(Value::Bool(Url::parse_absolute(&origin).is_some_and(|o| crate::service_worker::trustworthy(&o))));
    }
    Ok(Value::Bool(crate::service_worker::trustworthy(&url)))
}

fn win_structured_clone(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let v = arg(args, 0);
    if !v.is_object() {
        return Ok(v);
    }
    let json = realm.get_str(Value::Object(realm.global()), "JSON")?;
    let stringify = realm.get_str(json.clone(), "stringify")?;
    let parse = realm.get_str(json.clone(), "parse")?;
    let s = realm.call(stringify, json.clone(), &[v])?;
    if s.is_undefined() {
        return Ok(Value::Undefined);
    }
    realm.call(parse, json, &[s])
}

fn win_get_computed_style_pseudo(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::Null)
}

// ---------------------------------------------------------------- Storage

struct StorageRef {
    local: bool,
}

/// A document with an opaque origin has no storage area.
fn require_storage_access(realm: &mut Realm) -> JsResult<()> {
    if with_env(|env| env.storage_denied()) {
        return Err(crate::misc::dom_exception(realm, "SecurityError", "Access is denied for this document."));
    }
    Ok(())
}

fn storage_target(realm: &mut Realm, args: &[Value]) -> JsResult<bool> {
    require_storage_access(realm)?;
    match (arg(args, 0)).v() {
        V::Object(o) => match realm.host_data::<StorageRef>(o) {
            Some(r) => Ok(r.local),
            None => Err(realm.throw_type_error("Illegal invocation")),
        },
        _ => Err(realm.throw_type_error("Illegal invocation")),
    }
}

fn storage_this(realm: &mut Realm, this: &Value) -> JsResult<bool> {
    require_storage_access(realm)?;
    match host_obj(realm, this) {
        Some(o) => match realm.host_data::<StorageRef>(o) {
            Some(r) => Ok(r.local),
            None => Err(realm.throw_type_error("Illegal invocation")),
        },
        None => Err(realm.throw_type_error("Illegal invocation")),
    }
}

fn storage_arity(realm: &mut Realm, args: &[Value], n: usize, method: &str) -> JsResult<()> {
    if args.len() < n {
        return Err(realm.throw_type_error(&format!("Failed to execute '{method}' on 'Storage': {n} argument{} required, but only {} present.", if n == 1 { "" } else { "s" }, args.len())));
    }
    Ok(())
}

/// Store `value` under `key`, or throw QuotaExceededError when the area
/// has no room for it (the area is left unchanged).
fn storage_store(realm: &mut Realm, local: bool, key: &str, value: &str) -> JsResult<()> {
    if with_env(|env| env.storage_exceeds_quota(local, key, value)) {
        let g = Value::Object(realm.global());
        let ctor = realm.get_str(g, "QuotaExceededError")?;
        let msg = Value::str(&format!("Failed to set the '{key}' property on 'Storage': Setting the value exceeded the quota."));
        let err = if ctor.is_object() { realm.construct(ctor.clone(), &[msg], ctor)? } else { crate::misc::dom_exception(realm, "QuotaExceededError", "The quota has been exceeded.") };
        return Err(err);
    }
    with_env(|env| env.storage_set(local, key, Some(value)));
    Ok(())
}

fn storage_get_item(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let local = storage_this(realm, &this)?;
    storage_arity(realm, args, 1, "getItem")?;
    let k = arg_str(realm, args, 0)?;
    Ok(match with_env(|env| env.storage_get(local, &k)) {
        Some(v) => Value::str(&v),
        None => Value::Null,
    })
}

fn storage_set_item(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let local = storage_this(realm, &this)?;
    storage_arity(realm, args, 2, "setItem")?;
    let k = arg_str(realm, args, 0)?;
    let v = arg_str(realm, args, 1)?;
    storage_store(realm, local, &k, &v)?;
    Ok(Value::Undefined)
}

fn storage_remove_item(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let local = storage_this(realm, &this)?;
    storage_arity(realm, args, 1, "removeItem")?;
    let k = arg_str(realm, args, 0)?;
    with_env(|env| env.storage_set(local, &k, None));
    Ok(Value::Undefined)
}

fn storage_clear(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let local = storage_this(realm, &this)?;
    with_env(|env| env.storage_clear(local));
    Ok(Value::Undefined)
}

fn storage_key(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let local = storage_this(realm, &this)?;
    storage_arity(realm, args, 1, "key")?;
    // WebIDL `unsigned long`: ToUint32 (modulo 2^32).
    let n = realm.to_number(arg(args, 0))?;
    let i = if n.is_finite() { n.trunc().rem_euclid(4294967296.0) as usize } else { 0 };
    let keys = with_env(|env| env.storage_keys(local));
    Ok(keys.get(i).map(|k| Value::str(k)).unwrap_or(Value::Null))
}

fn storage_length(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let local = storage_this(realm, &this)?;
    Ok(Value::Number(with_env(|env| env.storage_keys(local).len()) as f64))
}

// The Storage objects are legacy platform objects with a named getter,
// setter and deleter and no [LegacyOverrideBuiltIns] (WebIDL §3.9): a
// stored key is an own property unless the object (its target here) or
// its prototype chain has a property of that name; symbols and shadowed
// names behave as on an ordinary object.

/// The target object and the storage area of a trap call.
fn storage_trap(realm: &mut Realm, args: &[Value]) -> JsResult<(ObjectId, bool)> {
    let local = storage_target(realm, args)?;
    match arg(args, 0).v() {
        V::Object(t) => Ok((t, local)),
        _ => Err(realm.throw_type_error("Illegal invocation")),
    }
}

/// The named property visibility algorithm: Some(stored key) when `key`
/// is a supported property name not shadowed by an own or inherited
/// property.
fn storage_visible(realm: &mut Realm, target: ObjectId, local: bool, key: &PropertyKey) -> JsResult<Option<String>> {
    let PropertyKey::String(s) = key else { return Ok(None) };
    let k = s.to_rust_string();
    if with_env(|env| env.storage_get(local, &k)).is_none() || realm.get_own_property_any(target, key)?.is_some() {
        return Ok(None);
    }
    if let Some(proto) = realm.get_prototype_of(target)? {
        if realm.has_property(proto, key)? {
            return Ok(None);
        }
    }
    Ok(Some(k))
}

fn storage_proxy_get(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let (target, local) = storage_trap(realm, args)?;
    let key = realm.to_property_key(arg(args, 1))?;
    if let Some(k) = storage_visible(realm, target, local, &key)? {
        if let Some(v) = with_env(|env| env.storage_get(local, &k)) {
            return Ok(Value::str(&v));
        }
    }
    realm.get_from_object(target, &key, arg(args, 2))
}

fn storage_proxy_set(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let (target, local) = storage_trap(realm, args)?;
    let key = realm.to_property_key(arg(args, 1))?;
    let value = arg(args, 2);
    let receiver = arg(args, 3);
    // [[Set]] with the object itself as receiver: the named setter, for
    // any string key (even one shadowed by the prototype).
    let own_receiver = matches!(receiver.v(), V::Object(r) if matches!(&realm.obj(r).kind, rabbithole_js::ObjectKind::Proxy { target: t, .. } if *t == target));
    if let (true, PropertyKey::String(s)) = (own_receiver, &key) {
        let k = s.to_rust_string();
        let v = realm.to_rust_string(value)?;
        storage_store(realm, local, &k, &v)?;
        return Ok(Value::Bool(true));
    }
    Ok(Value::Bool(realm.set_on_object(target, key, value, receiver)?))
}

fn storage_proxy_define(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let (target, local) = storage_trap(realm, args)?;
    let key = realm.to_property_key(arg(args, 1))?;
    let desc = realm.to_prop_desc(arg(args, 2))?;
    if let PropertyKey::String(s) = &key {
        if realm.get_own_property_any(target, &key)?.is_none() {
            // A named property: data descriptors store their value.
            if desc.is_accessor() {
                return Ok(Value::Bool(false));
            }
            let k = s.to_rust_string();
            let v = realm.to_rust_string(desc.value.clone().unwrap_or(Value::Undefined))?;
            storage_store(realm, local, &k, &v)?;
            return Ok(Value::Bool(true));
        }
    }
    Ok(Value::Bool(realm.define_own_desc(target, key, desc)?))
}

fn storage_proxy_delete(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let (target, local) = storage_trap(realm, args)?;
    let key = realm.to_property_key(arg(args, 1))?;
    if let Some(k) = storage_visible(realm, target, local, &key)? {
        with_env(|env| env.storage_set(local, &k, None));
        return Ok(Value::Bool(true));
    }
    Ok(Value::Bool(realm.delete_property(target, &key)?))
}

fn storage_proxy_has(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let (target, local) = storage_trap(realm, args)?;
    let key = realm.to_property_key(arg(args, 1))?;
    if let PropertyKey::String(s) = &key {
        if with_env(|env| env.storage_get(local, &s.to_rust_string())).is_some() {
            return Ok(Value::Bool(true));
        }
    }
    Ok(Value::Bool(realm.has_property(target, &key)?))
}

fn storage_proxy_own_keys(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let (target, local) = storage_trap(realm, args)?;
    let own = realm.own_keys(target)?;
    let mut keys: Vec<Value> = Vec::new();
    // Visible supported names first, then the ordinary own keys.
    for k in with_env(|env| env.storage_keys(local)) {
        let key = PropertyKey::str(&k);
        if storage_visible(realm, target, local, &key)?.is_some() {
            keys.push(Value::str(&k));
        }
    }
    for k in own {
        keys.push(match k {
            PropertyKey::String(s) => Value::String(s),
            PropertyKey::Symbol(sym) => Value::Symbol(sym),
        });
    }
    Ok(realm.new_array_value(keys))
}

fn storage_proxy_gopd(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let (target, local) = storage_trap(realm, args)?;
    let key = realm.to_property_key(arg(args, 1))?;
    if let Some(k) = storage_visible(realm, target, local, &key)? {
        if let Some(v) = with_env(|env| env.storage_get(local, &k)) {
            return Ok(object_from(realm, vec![("value", Value::str(&v)), ("writable", Value::Bool(true)), ("enumerable", Value::Bool(true)), ("configurable", Value::Bool(true))]));
        }
    }
    match realm.get_own_property_any(target, &key)? {
        Some(p) => Ok(realm.from_property_descriptor(&p)),
        None => Ok(Value::Undefined),
    }
}

/// Fire a `storage` event at this window: another document changed a
/// storage area it shares (`key` None: the area was cleared).
pub(crate) fn storage_event(realm: &mut Realm, key: Option<&str>, old: Option<&str>, new: Option<&str>, url: &str, local: bool) -> JsResult<()> {
    let g = Value::Object(realm.global());
    let ctor = realm.get_str(g.clone(), "StorageEvent")?;
    let area = realm.get_str(g.clone(), if local { "localStorage" } else { "sessionStorage" })?;
    let opt = |s: Option<&str>| s.map(Value::str).unwrap_or(Value::Null);
    let init = object_from(realm, vec![("key", opt(key)), ("oldValue", opt(old)), ("newValue", opt(new)), ("url", Value::str(url)), ("storageArea", area)]);
    let _init_root = realm.root(init.clone());
    let ev = realm.construct(ctor.clone(), &[Value::str("storage"), init], ctor)?;
    let _ev_root = realm.root(ev.clone());
    let dispatch = realm.get_str(g.clone(), "dispatchEvent")?;
    realm.call(dispatch, g, &[ev])?;
    Ok(())
}

/// HTML "notify about rejected promises": fire `unhandledrejection` (cancelable)
/// for each promise still unhandled at this checkpoint, and `rejectionhandled`
/// for reported promises that have since received a handler. An uncanceled
/// `unhandledrejection` is logged to the console. Returns whether anything
/// was notified (the listeners may have queued more jobs).
pub(crate) fn notify_rejections(realm: &mut Realm) -> bool {
    let rejected = realm.take_unhandled_rejection_promises();
    let handled = realm.take_rejections_handled_late();
    if rejected.is_empty() && handled.is_empty() {
        return false;
    }
    let roots: Vec<_> = rejected.iter().chain(handled.iter()).map(|&p| realm.root(Value::Object(p))).collect();
    // HTML HostPromiseRejectionTracker associates the notification with
    // the rejecting global. A frame's last checkpoint can run in its
    // parent, including after the frame was discarded.
    for (promises, ty, cancelable) in [
        (&rejected, "unhandledrejection", true),
        (&handled, "rejectionhandled", false),
    ] {
        for &p in promises {
            let Some(target) = realm.rejection_realm(p) else { continue };
            if crate::agent::multi_realm(realm) && !crate::agent::realm_fully_active(realm, target) {
                continue;
            }
            realm.in_realm(target, |realm| {
                let reason = realm.promise_reason(p);
                let _reason_root = realm.root(reason.clone());
                // HostPromiseRejectionTracker: nothing for a muted script.
                if realm.rejection_is_muted(p) {
                    if cancelable {
                        let text = crate::host::quiet_error_text(realm, &reason);
                        with_env(|env| env.log("warn", &format!("Muted script: unhandled rejection: {text}")));
                    }
                    return;
                }
                let uncanceled = fire_rejection_event(realm, ty, p, reason.clone(), cancelable);
                if cancelable && !matches!(uncanceled, Ok(false)) {
                    let msg = realm.error_to_string(&reason);
                    crate::host::log("error", &format!("Uncaught (in promise) {msg}"));
                }
            });
        }
    }
    drop(roots);
    true
}

/// Dispatch a PromiseRejectionEvent at the global; false when canceled.
fn fire_rejection_event(realm: &mut Realm, ty: &str, promise: rabbithole_js::ObjectId, reason: Value, cancelable: bool) -> JsResult<bool> {
    let g = Value::Object(realm.global());
    let ctor = realm.get_str(g.clone(), "PromiseRejectionEvent")?;
    let init = object_from(realm, vec![("promise", Value::Object(promise)), ("reason", reason), ("cancelable", Value::Bool(cancelable))]);
    let _init_root = realm.root(init.clone());
    let ev = realm.construct(ctor.clone(), &[Value::str(ty), init], ctor)?;
    let _ev_root = realm.root(ev.clone());
    let dispatch = realm.get_str(g.clone(), "dispatchEvent")?;
    let r = realm.call(dispatch, g, &[ev])?;
    Ok(!matches!(r.v(), V::Bool(false)))
}

fn make_storage(realm: &mut Realm, local: bool) -> Value {
    let p = proto("Storage");
    let target = realm.new_object_with_proto(Some(p));
    realm.set_host_data(target, Box::new(StorageRef { local }), rabbithole_js::Holds::Nothing);
    realm.set_class_name(target, "Storage");
    let v = crate::element::make_proxy(realm, target, &[("get", storage_proxy_get), ("set", storage_proxy_set), ("defineProperty", storage_proxy_define), ("deleteProperty", storage_proxy_delete), ("has", storage_proxy_has), ("ownKeys", storage_proxy_own_keys), ("getOwnPropertyDescriptor", storage_proxy_gopd)]);
    realm.extra_roots.push(v.clone());
    v
}

// ------------------------------------------------------------ performance

fn perf_now(_realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let origin = state().borrow().time_origin;
    Ok(Value::Number(with_env(|env| env.now_ms()) - origin))
}

fn perf_entries(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(realm.new_array_value(vec![]))
}

fn perf_mark(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let name = arg_str_opt(realm, args, 0)?.unwrap_or_default();
    let t = perf_now(realm, Value::Undefined, &[])?;
    Ok(object_from(realm, vec![("name", Value::str(&name)), ("entryType", Value::str("mark")), ("startTime", t), ("duration", Value::Number(0.0))]))
}

fn perf_to_json(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let origin = state().borrow().time_origin;
    Ok(object_from(realm, vec![("timeOrigin", Value::Number(origin))]))
}

fn make_performance(realm: &mut Realm) -> ObjectId {
    let p = define_class(realm, "Performance", Some("EventTarget"), illegal_ctor);
    let o = realm.new_object_with_proto(Some(p));
    realm.define_method(o, "now", 0, perf_now);
    realm.define_method(o, "mark", 1, perf_mark);
    realm.define_method(o, "measure", 1, perf_mark);
    realm.define_method(o, "getEntries", 0, perf_entries);
    realm.define_method(o, "getEntriesByType", 1, perf_entries);
    realm.define_method(o, "getEntriesByName", 1, perf_entries);
    realm.define_method(o, "clearMarks", 0, noop);
    realm.define_method(o, "clearMeasures", 0, noop);
    realm.define_method(o, "clearResourceTimings", 0, noop);
    realm.define_method(o, "setResourceTimingBufferSize", 1, noop);
    realm.define_method(o, "toJSON", 0, perf_to_json);
    let origin = state().borrow().time_origin;
    realm.define_property(o, "timeOrigin", Value::Number(origin), ACC);
    let timing = object_from(realm, vec![("navigationStart", Value::Number(origin)), ("fetchStart", Value::Number(origin)), ("domLoading", Value::Number(origin)), ("domInteractive", Value::Number(origin)), ("domContentLoadedEventStart", Value::Number(origin)), ("domContentLoadedEventEnd", Value::Number(origin)), ("domComplete", Value::Number(origin)), ("loadEventStart", Value::Number(origin)), ("loadEventEnd", Value::Number(origin)), ("responseStart", Value::Number(origin)), ("responseEnd", Value::Number(origin))]);
    realm.define_property(o, "timing", timing, ACC);
    let nav = object_from(realm, vec![("type", Value::Number(0.0)), ("redirectCount", Value::Number(0.0))]);
    realm.define_property(o, "navigation", nav, ACC);
    realm.extra_roots.push(Value::Object(o));
    o
}

// --------------------------------------------------------------- crypto

fn crypto_get_random_values(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    use rabbithole_js::builtins::typed_array::{array_buffer_data, view_length};
    use rabbithole_js::heap::TypedArrayKind::{Float16, Float32, Float64};
    use rabbithole_js::ObjectKind;

    const LIMIT: usize = 65_536;
    const NOT_VIEW: &str = "Failed to execute 'getRandomValues' on 'Crypto': parameter 1 is not of type 'ArrayBufferView'.";
    let array = arg(args, 0);
    let V::Object(object) = array.v() else {
        return Err(realm.throw_type_error(NOT_VIEW));
    };
    let (view, kind) = match &realm.obj(object).kind {
        ObjectKind::TypedArray(view) if !matches!(view.kind, Float16 | Float32 | Float64) => {
            (Some(**view), view.kind.name())
        }
        ObjectKind::TypedArray(view) => (None, view.kind.name()),
        ObjectKind::DataView(_) => (None, "DataView"),
        _ => return Err(realm.throw_type_error(NOT_VIEW)),
    };
    let Some(view) = view else {
        return Err(crate::misc::dom_exception(realm, "TypeMismatchError", &format!(
            "Failed to execute 'getRandomValues' on 'Crypto': The provided ArrayBufferView is of type '{kind}', which is not an integer array type."
        )));
    };
    let buffer = array_buffer_data(realm, view.buffer).expect("TypedArray buffer");
    if buffer.shared || buffer.immutable {
        return Err(realm.throw_type_error("getRandomValues requires a writable, non-shared ArrayBuffer"));
    }
    let Some(elements) = view_length(realm, &view) else {
        return Err(realm.throw_type_error("getRandomValues requires an in-bounds view on an attached ArrayBuffer"));
    };
    let len = elements * view.kind.element_size();
    if len > LIMIT {
        let message = format!("Failed to execute 'getRandomValues' on 'Crypto': The ArrayBufferView's byte length ({len}) exceeds the number of bytes of entropy available via this API ({LIMIT}).");
        // The public JS binding passes the realm's original QuotaExceededError.
        let ctor = arg(args, 1);
        let error = if ctor.is_object() {
            realm.construct(ctor.clone(), &[Value::str(&message)], ctor)?
        } else {
            crate::misc::dom_exception(realm, "QuotaExceededError", &message)
        };
        return Err(error);
    }
    if len != 0 {
        let storage = buffer.bytes.clone();
        let mut bytes = vec![0; len];
        crate::webcrypto::fill_random(realm, &mut bytes)?;
        let start = view.byte_offset;
        storage.borrow_mut()[start..start + len].copy_from_slice(&bytes);
    }
    Ok(array)
}

fn crypto_random_uuid(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::str(&crate::webcrypto::random_uuid(realm)?))
}

fn make_crypto(realm: &mut Realm) -> ObjectId {
    let o = realm.new_object();
    realm.set_class_name(o, "Crypto");
    realm.define_method(o, "getRandomValues", 1, crypto_get_random_values);
    realm.define_method(o, "randomUUID", 0, crypto_random_uuid);
    let subtle = realm.new_object();
    for m in ["digest", "encrypt", "decrypt", "sign", "verify", "generateKey", "importKey", "exportKey", "deriveKey", "deriveBits"] {
        realm.define_method(subtle, m, 2, rejected_not_supported);
    }
    realm.define_property(o, "subtle", Value::Object(subtle), ACC);
    realm.extra_roots.push(Value::Object(o));
    o
}

// Web IDL [Replaceable]: CreateDataPropertyOrThrow on the Window receiver,
// rather than mutating a host slot or making readonly properties writable.
// https://webidl.spec.whatwg.org/#Replaceable
fn win_replaceable_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    // Web IDL attribute setters use their realm's global for null/undefined.
    let receiver = match this.v() {
        V::Null | V::Undefined => realm.global(),
        V::Object(receiver) => receiver,
        _ => return Err(realm.throw_type_error("Illegal invocation")),
    };
    if receiver != realm.global() {
        return Err(realm.throw_type_error("Illegal invocation"));
    }
    let name = native_data::<String>(realm).expect("replaceable attribute name");
    realm.define_property_or_throw(receiver, name.as_str().into(), rabbithole_js::descriptor::PropDesc {
        value: Some(arg(args, 0)), writable: Some(true), enumerable: Some(true), configurable: Some(true),
        ..Default::default()
    })?;
    Ok(Value::Undefined)
}

/// A Window attribute getter's receiver check (Web IDL §3.7.6): the global
/// object of its realm, or null/undefined for it.
pub(crate) fn window_receiver(realm: &mut Realm, this: &Value) -> JsResult<()> {
    match this.v() {
        V::Null | V::Undefined => Ok(()),
        V::Object(o) if o == realm.global() => Ok(()),
        _ => Err(realm.throw_type_error("Illegal invocation")),
    }
}

fn win_replaceable_value(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    window_receiver(realm, &this)?;
    Ok(native_captures(realm).into_iter().next().unwrap_or(Value::Undefined))
}

fn replaceable_accessor(realm: &mut Realm, name: &str, get: Value) {
    let data = std::rc::Rc::new(name.to_string());
    let set = realm.new_native_function_full(&format!("set {name}"), 1, win_replaceable_set, Some(data), vec![], false);
    let global = realm.global();
    realm.define_accessor_values(global, name, Some(get), Some(Value::Object(set)), ACC);
}

fn replaceable_native(realm: &mut Realm, name: &str, getter: rabbithole_js::NativeFn) {
    let get = realm.new_native_function(&format!("get {name}"), 0, getter);
    replaceable_accessor(realm, name, Value::Object(get));
}

fn replaceable_value(realm: &mut Realm, name: &str, value: Value) {
    // Captures are traced by GC; native Any data would not root an object value.
    let get = realm.new_native_function_full(&format!("get {name}"), 0, win_replaceable_value, None, vec![value], false);
    replaceable_accessor(realm, name, Value::Object(get));
}

/// A read-only attribute of the global object holding a fixed value: an
/// accessor, as Web IDL defines attributes (scripts read its getter).
/// `localStorage` and `sessionStorage`: the getter throws a SecurityError
/// in a document whose origin is opaque.
fn storage_accessor(realm: &mut Realm, name: &str, value: Value) {
    let g = realm.global();
    let get = realm.new_native_function_full(&format!("get {name}"), 0, win_storage_getter, None, vec![value], false);
    realm.define_accessor_values(g, name, Some(Value::Object(get)), None, ACC);
}

fn win_storage_getter(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    require_storage_access(realm)?;
    Ok(native_captures(realm).into_iter().next().unwrap_or(Value::Undefined))
}

fn readonly_value(realm: &mut Realm, name: &str, value: Value) {
    let g = realm.global();
    let get = realm.new_native_function_full(&format!("get {name}"), 0, win_replaceable_value, None, vec![value], false);
    realm.define_accessor_values(g, name, Some(Value::Object(get)), None, ACC);
}

// -------------------------------------------------------------- install

/// Build the window object (the global) and all its members.
pub(crate) fn install(realm: &mut Realm) {
    let g = realm.global();
    // window inherits from Window.prototype → EventTarget.prototype.
    let wp = define_class(realm, "Window", Some("EventTarget"), illegal_ctor);
    realm.obj_mut(g).set_proto(Some(wp));
    realm.set_class_name(g, "Window");
    state().borrow_mut().window = g;
    state().borrow_mut().protos.insert("__window", g);
    for name in ["window", "top", "globalThis"] {
        realm.define_accessor(g, name, Some(win_self), None, ACC);
    }
    for name in ["self", "parent", "frames"] { replaceable_native(realm, name, win_self); }
    realm.define_accessor(g, "document", Some(win_document), None, ACC);
    let loc = make_location(realm);
    let lg = realm.new_native_function("get location", 0, location_getter);
    let ls_fn = realm.new_native_function("set location", 1, location_setter);
    realm.define_accessor_values(g, "location", Some(Value::Object(lg)), Some(Value::Object(ls_fn)), ACC);
    let _ = loc;
    let hist = make_history(realm);
    readonly_value(realm, "history", Value::Object(hist));
    let nav = make_navigator(realm);
    readonly_value(realm, "navigator", Value::Object(nav.clone_id()));
    replaceable_value(realm, "clientInformation", Value::Object(nav));
    let screen = make_screen(realm);
    replaceable_value(realm, "screen", Value::Object(screen));
    replaceable_native(realm, "innerWidth", win_inner_width);
    replaceable_native(realm, "innerHeight", win_inner_height);
    replaceable_native(realm, "outerWidth", win_inner_width);
    replaceable_native(realm, "outerHeight", win_inner_height);
    replaceable_native(realm, "scrollX", win_scroll_x);
    replaceable_native(realm, "scrollY", win_scroll_y);
    replaceable_native(realm, "pageXOffset", win_scroll_x);
    replaceable_native(realm, "pageYOffset", win_scroll_y);
    replaceable_native(realm, "event", win_event);
    replaceable_native(realm, "origin", win_origin);
    realm.define_accessor(g, "isSecureContext", Some(win_is_secure), None, ACC);
    replaceable_native(realm, "devicePixelRatio", win_device_pixel_ratio);
    realm.define_property(g, "name", Value::str(""), ALL);
    realm.define_property(g, "status", Value::str(""), ALL);
    readonly_value(realm, "closed", Value::Bool(false));
    replaceable_value(realm, "length", Value::Number(0.0));
    replaceable_value(realm, "opener", Value::Null);
    realm.define_accessor(g, "frameElement", Some(win_frame_element), None, ACC);
    replaceable_native(realm, "screenX", win_screen_x);
    replaceable_native(realm, "screenY", win_screen_y);
    replaceable_native(realm, "screenLeft", win_screen_x);
    replaceable_native(realm, "screenTop", win_screen_y);
    realm.define_property(g, "speechSynthesis", Value::Undefined, ALL);
    realm.define_method(g, "scrollTo", 2, win_scroll_to);
    realm.define_method(g, "scroll", 2, win_scroll_to);
    realm.define_method(g, "scrollBy", 2, win_scroll_by);
    realm.define_method(g, "setTimeout", 2, set_timeout);
    realm.define_method(g, "setInterval", 2, set_interval);
    realm.define_method(g, "clearTimeout", 1, clear_timeout);
    realm.define_method(g, "clearInterval", 1, clear_timeout);
    realm.define_method(g, "requestAnimationFrame", 1, request_animation_frame);
    realm.define_method(g, "cancelAnimationFrame", 1, cancel_animation_frame);
    realm.define_method(g, "webkitRequestAnimationFrame", 1, request_animation_frame);
    realm.define_method(g, "requestIdleCallback", 1, request_idle_callback);
    realm.define_method(g, "cancelIdleCallback", 1, clear_timeout);
    realm.define_method(g, "queueMicrotask", 1, queue_microtask);
    realm.define_method(g, "alert", 1, win_alert);
    realm.define_method(g, "confirm", 1, win_confirm);
    realm.define_method(g, "prompt", 2, win_prompt);
    realm.define_method(g, "open", 1, win_open);
    realm.define_method(g, "close", 0, noop);
    realm.define_method(g, "focus", 0, noop);
    realm.define_method(g, "blur", 0, noop);
    realm.define_method(g, "print", 0, noop);
    realm.define_method(g, "stop", 0, noop);
    realm.define_method(g, "postMessage", 2, win_post_message);
    realm.define_method(g, "getSelection", 0, win_get_selection);
    realm.define_method(g, "structuredClone", 1, win_structured_clone);
    realm.define_method(g, "captureEvents", 1, noop);
    realm.define_method(g, "releaseEvents", 1, noop);
    realm.define_method(g, "find", 1, ret_false);
    let _ = win_get_computed_style_pseudo;
    let _ = ret_true;
    crate::events::install_handler_props(realm, wp, crate::element::EVENT_HANDLER_NAMES);
    crate::events::install_handler_props(realm, wp, &["hashchange", "popstate", "beforeunload", "unload", "message", "pageshow", "pagehide", "online", "offline", "storage", "unhandledrejection", "rejectionhandled", "DOMContentLoaded", "orientationchange", "visibilitychange", "languagechange"]);
    // Storage
    define_class_storage(realm);
    let ls = make_storage(realm, true);
    let ss = make_storage(realm, false);
    storage_accessor(realm, "localStorage", ls);
    storage_accessor(realm, "sessionStorage", ss);
    let perf = make_performance(realm);
    replaceable_value(realm, "performance", Value::Object(perf));
    let crypto = make_crypto(realm);
    realm.define_property(g, "crypto", Value::Object(crypto), ACC);
    let vv = object_from(realm, vec![("offsetLeft", Value::Number(0.0)), ("offsetTop", Value::Number(0.0)), ("pageLeft", Value::Number(0.0)), ("pageTop", Value::Number(0.0)), ("scale", Value::Number(1.0))]);
    if let V::Object(v) = vv.v() {
        realm.define_accessor(v, "width", Some(viewport_width), None, ACC);
        realm.define_accessor(v, "height", Some(viewport_height), None, ACC);
        realm.define_method(v, "addEventListener", 2, noop);
        realm.define_method(v, "removeEventListener", 2, noop);
    }
    replaceable_value(realm, "visualViewport", vv);
    let _ = HIDDEN;
}

fn define_class_storage(realm: &mut Realm) {
    let p = define_class(realm, "Storage", None, illegal_ctor);
    realm.define_method(p, "getItem", 1, storage_get_item);
    realm.define_method(p, "setItem", 2, storage_set_item);
    realm.define_method(p, "removeItem", 1, storage_remove_item);
    realm.define_method(p, "clear", 0, storage_clear);
    realm.define_method(p, "key", 1, storage_key);
    realm.define_accessor(p, "length", Some(storage_length), None, ACC);
}

trait CloneId {
    fn clone_id(&self) -> ObjectId;
}

impl CloneId for ObjectId {
    fn clone_id(&self) -> ObjectId {
        *self
    }
}

/// `window.frameElement`: the `<iframe>` hosting this document, as a node
/// of the (same-origin) parent document; null for top-level and
/// cross-origin frames.
fn win_frame_element(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let Some((parent, node)) = with_env(|env| env.frame_element()) else { return Ok(Value::Null) };
    let Some(doc) = crate::host::frame_doc_ref(parent) else { return Ok(Value::Null) };
    Ok(crate::host::wrap(realm, crate::host::NodeRef { doc, node }))
}
