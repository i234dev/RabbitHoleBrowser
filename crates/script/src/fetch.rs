//! Networking APIs: `fetch`, `Headers`, `Request`, `Response`,
//! `XMLHttpRequest`, `URL`, `URLSearchParams`, `FormData`,
//! `TextEncoder`/`TextDecoder`, `atob`/`btoa`, `Blob` (minimal).

use crate::env::with_env;
use rabbithole_js::V;
use crate::host::*;
use rabbithole_dom::NodeId;
use rabbithole_js::{JsResult, ObjectId, PropertyKey, Realm, Value, ALL, CONFIGURABLE, ENUMERABLE, HIDDEN};
use rabbithole_net::local_network::AddressSpace;
use rabbithole_net::{Body, Request, RequestHeaderValue, Url};

pub(crate) fn can_defer_local_check(url: &Url) -> bool {
    rabbithole_net::local_network::declared_local(url)
        && with_env(|env| env.detached_fetcher().is_some_and(|fetcher| fetcher.checks_local_network()))
}

const ACC: u8 = CONFIGURABLE | ENUMERABLE;

// ------------------------------------------------------------------ URL

pub(crate) fn url_component(u: &Url, which: &str) -> String {
    match which {
        "href" => u.to_string(),
        "protocol" => format!("{}:", u.scheme),
        "username" => u.username.clone(),
        "password" => u.password.clone(),
        "host" => u.host_component(),
        "hostname" => u.host.clone(),
        "port" => u.port.map(|p| p.to_string()).unwrap_or_default(),
        "pathname" => u.pathname(),
        "search" => u.search(),
        "hash" => u.hash(),
        "origin" => u.origin(),
        _ => String::new(),
    }
}

pub(crate) struct UrlData {
    pub url: Url,
    pub params: Option<ObjectId>,
}

fn url_data(realm: &mut Realm, this: &Value) -> JsResult<Url> {
    match this.v() {
        V::Object(o) => match realm.host_data::<UrlData>(o) {
            Some(d) => Ok(d.url.clone()),
            None => Err(realm.throw_type_error("Illegal invocation")),
        },
        _ => Err(realm.throw_type_error("Illegal invocation")),
    }
}

fn set_url_data(realm: &mut Realm, this: &Value, u: Url) {
    if let V::Object(o) = this.v() {
        if let Some(d) = realm.host_data_mut::<UrlData>(o) {
            d.url = u;
        }
    }
}

pub(crate) fn make_url_object(realm: &mut Realm, u: Url) -> Value {
    let p = proto("URL");
    let o = realm.new_object_with_proto(Some(p));
    realm.set_host_data(o, Box::new(UrlData { url: u, params: None }), rabbithole_js::Holds::Kept);
    realm.set_class_name(o, "URL");
    Value::Object(o)
}

fn parse_url_args(realm: &mut Realm, args: &[Value]) -> JsResult<Option<Url>> {
    let input = arg(args, 0);
    if let Some(u) = realm_url_of(realm, &input) {
        return Ok(Some(u));
    }
    let input = realm.to_rust_string(input)?;
    let base = match (args.get(1)).map(Value::v) {
        None | Some(V::Undefined) => None,
        Some(v) => match realm_url_of(realm, &v.to_value()) {
            Some(u) => Some(u),
            None => {
                let s = realm.to_rust_string(v.to_value())?;
                match Url::parse_absolute(&s) {
                    Some(u) => Some(u),
                    None => return Ok(None),
                }
            }
        },
    };
    Ok(match base {
        Some(b) => b.join(&input),
        None => Url::parse_absolute(&input),
    })
}

fn realm_url_of(realm: &Realm, v: &Value) -> Option<Url> {
    match v.v() {
        V::Object(o) => realm.host_data::<UrlData>(o).map(|d| d.url.clone()),
        _ => None,
    }
}

fn url_ctor(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    match parse_url_args(realm, args)? {
        Some(u) => {
            let v = make_url_object(realm, u);
            if let V::Object(id) = v.v() {
                let p = realm.proto_from_new_target(proto("URL"));
                realm.obj_mut(id).set_proto(Some(p));
            }
            Ok(v)
        }
        None => {
            let s = arg_str(realm, args, 0).unwrap_or_default();
            Err(realm.throw_type_error(&format!("Failed to construct 'URL': Invalid URL: {s}")))
        }
    }
}

/// WebIDL: an operation called with fewer than its required arguments
/// throws a TypeError.
fn require_args(realm: &mut Realm, args: &[Value], required: usize, operation: &str, interface: &str) -> JsResult<()> {
    if args.len() >= required {
        return Ok(());
    }
    let noun = if required == 1 { "argument" } else { "arguments" };
    Err(realm.throw_type_error(&format!("Failed to execute '{operation}' on '{interface}': {required} {noun} required, but only {} present.", args.len())))
}

fn url_can_parse(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    require_args(realm, args, 1, "canParse", "URL")?;
    Ok(Value::Bool(parse_url_args(realm, args)?.is_some()))
}

fn url_parse_static(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    require_args(realm, args, 1, "parse", "URL")?;
    Ok(match parse_url_args(realm, args)? {
        Some(u) => make_url_object(realm, u),
        None => Value::Null,
    })
}

fn url_get(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let which = native_data::<String>(realm).expect("component");
    let u = url_data(realm, &this)?;
    Ok(Value::str(&url_component(&u, &which)))
}

fn url_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let which = native_data::<String>(realm).expect("component");
    let mut u = url_data(realm, &this)?;
    let v = arg_str(realm, args, 0)?;
    match which.as_str() {
        "href" => match Url::parse_absolute(&v) {
            Some(nu) => u = nu,
            None => return Err(realm.throw_type_error(&format!("Failed to set the 'href' property on 'URL': Invalid URL '{v}'"))),
        },
        "protocol" => u.set_protocol(&v),
        "username" => u.set_username(&v),
        "password" => u.set_password(&v),
        "host" => u.set_host(&v),
        "hostname" => u.set_hostname(&v),
        "port" => u.set_port(&v),
        "pathname" => u.set_pathname(&v),
        "search" => u.set_search(&v),
        "hash" => u.set_hash(&v),
        _ => {}
    }
    set_url_data(realm, &this, u.clone());
    // Keep searchParams in sync.
    if which.as_str() == "search" || which.as_str() == "href" {
        if let V::Object(o) = this.v() {
            if let Some(d) = realm.host_data::<UrlData>(o) {
                if let Some(p) = d.params {
                    let pairs = parse_query(u.query.as_deref().unwrap_or(""));
                    if let Some(pd) = realm.host_data_mut::<ParamsData>(p) {
                        pd.pairs = pairs;
                    }
                }
            }
        }
    }
    Ok(Value::Undefined)
}

fn url_to_string(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let u = url_data(realm, &this)?;
    Ok(Value::str(&u.to_string()))
}

fn url_search_params(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let u = url_data(realm, &this)?;
    let V::Object(o) = this.v() else { unreachable!() };
    if let Some(d) = realm.host_data::<UrlData>(o) {
        if let Some(p) = d.params {
            return Ok(Value::Object(p));
        }
    }
    let pairs = parse_query(u.query.as_deref().unwrap_or(""));
    let p = make_params(realm, pairs, Some(o));
    // Host payloads are opaque to the collector. Store the relationship
    // in a private property as well, so the SameObject query list stays
    // alive with this URL, including when the public object is frozen.
    let slot = state().borrow().url_links.0;
    realm.define_property(o, slot, Value::Object(p), 0);
    if let Some(d) = realm.host_data_mut::<UrlData>(o) {
        d.params = Some(p);
    }
    Ok(Value::Object(p))
}

// ------------------------------------------------------------ URLSearchParams

pub(crate) struct ParamsData {
    pub pairs: Vec<(String, String)>,
    /// Owning URL object (searchParams of a URL) to write back to.
    pub owner: Option<ObjectId>,
}

fn decode_form(bytes: &[u8]) -> String {
    let input: Vec<u8> = bytes.iter().map(|&byte| if byte == b'+' { b' ' } else { byte }).collect();
    String::from_utf8_lossy(&rabbithole_net::url::percent_decode_to_bytes(&input)).into_owned()
}

pub(crate) fn parse_query(query: &str) -> Vec<(String, String)> {
    parse_form_encoded(query.as_bytes())
}

fn parse_form_encoded(body: &[u8]) -> Vec<(String, String)> {
    body.split(|&byte| byte == b'&')
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            let mut fields = entry.splitn(2, |&byte| byte == b'=');
            (decode_form(fields.next().unwrap_or_default()), decode_form(fields.next().unwrap_or_default()))
        })
        .collect()
}

pub(crate) fn serialize_query(pairs: &[(String, String)]) -> String {
    pairs.iter().map(|(k, v)| format!("{}={}", rabbithole_net::form_encode(k), rabbithole_net::form_encode(v))).collect::<Vec<_>>().join("&")
}

fn make_params(realm: &mut Realm, pairs: Vec<(String, String)>, owner: Option<ObjectId>) -> ObjectId {
    let p = proto("URLSearchParams");
    let o = realm.new_object_with_proto(Some(p));
    realm.set_host_data(o, Box::new(ParamsData { pairs, owner }), rabbithole_js::Holds::Kept);
    realm.set_class_name(o, "URLSearchParams");
    if let Some(owner) = owner {
        // A separately retained query list must still update its URL.
        // This is an ordinary traced edge, not a permanent realm root;
        // an unreachable URL/list cycle can therefore be collected.
        let slot = state().borrow().url_links.1;
        realm.define_property(o, slot, Value::Object(owner), 0);
    }
    o
}

fn params_of(realm: &mut Realm, this: &Value) -> JsResult<ObjectId> {
    match this.v() {
        V::Object(o) if realm.host_data::<ParamsData>(o).is_some() => Ok(o),
        _ => Err(realm.throw_type_error("Illegal invocation")),
    }
}

fn params_pairs(realm: &Realm, o: ObjectId) -> Vec<(String, String)> {
    realm.host_data::<ParamsData>(o).map(|d| d.pairs.clone()).unwrap_or_default()
}

fn params_update(realm: &mut Realm, o: ObjectId, pairs: Vec<(String, String)>) {
    let owner = realm.host_data::<ParamsData>(o).and_then(|d| d.owner);
    let q = serialize_query(&pairs);
    if let Some(d) = realm.host_data_mut::<ParamsData>(o) {
        d.pairs = pairs;
    }
    if let Some(u) = owner {
        if let Some(d) = realm.host_data_mut::<UrlData>(u) {
            d.url.query = if q.is_empty() { None } else { Some(q) };
        }
    }
}

fn params_ctor(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let init = arg(args, 0);
    let pairs: Vec<(String, String)> = match init.v() {
        V::Undefined | V::Null => Vec::new(),
        // A string init drops one leading "?".
        V::String(s) => {
            let s = s.to_rust_string();
            parse_query(s.strip_prefix('?').unwrap_or(&s))
        }
        V::Object(o) => {
            if let Some(d) = realm.host_data::<ParamsData>(o) {
                d.pairs.clone()
            } else if realm.obj(o).is_array() || realm.get_method(init.clone(), PropertyKey::Symbol(rabbithole_js::realm::SYM_ITERATOR))?.is_some() {
                let items = realm.iterate_to_vec(init.clone())?;
                let mut out = Vec::new();
                for it in items {
                    let pair = realm.create_list_from_array_like(it)?;
                    if pair.len() != 2 {
                        return Err(realm.throw_type_error("Failed to construct 'URLSearchParams': Sequence initializer must only contain pair elements"));
                    }
                    let k = realm.to_rust_string(pair[0].clone())?;
                    let v = realm.to_rust_string(pair[1].clone())?;
                    out.push((k, v));
                }
                out
            } else {
                let keys = realm.own_enumerable_string_keys(o)?;
                let mut out = Vec::new();
                for k in keys {
                    let v = realm.get(init.clone(), k.clone())?;
                    let ks = k.as_str().map(|s| s.to_rust_string()).unwrap_or_default();
                    let vs = realm.to_rust_string(v)?;
                    // A record: keys equal after USVString conversion keep
                    // the first position and the last value.
                    match out.iter_mut().find(|(kk, _): &&mut (String, String)| *kk == ks) {
                        Some(pair) => pair.1 = vs,
                        None => out.push((ks, vs)),
                    }
                }
                out
            }
        }
        other => {
            let s = realm.to_rust_string(other.to_value())?;
            parse_query(s.strip_prefix('?').unwrap_or(&s))
        }
    };
    let o = make_params(realm, pairs, None);
    let p = realm.proto_from_new_target(proto("URLSearchParams"));
    realm.obj_mut(o).set_proto(Some(p));
    Ok(Value::Object(o))
}

fn params_get(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let o = params_of(realm, &this)?;
    require_args(realm, args, 1, "get", "URLSearchParams")?;
    let k = arg_str(realm, args, 0)?;
    Ok(params_pairs(realm, o).iter().find(|(kk, _)| *kk == k).map(|(_, v)| Value::str(v)).unwrap_or(Value::Null))
}

fn params_get_all(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let o = params_of(realm, &this)?;
    require_args(realm, args, 1, "getAll", "URLSearchParams")?;
    let k = arg_str(realm, args, 0)?;
    let vals: Vec<Value> = params_pairs(realm, o).iter().filter(|(kk, _)| *kk == k).map(|(_, v)| Value::str(v)).collect();
    Ok(realm.new_array_value(vals))
}

fn params_has(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let o = params_of(realm, &this)?;
    require_args(realm, args, 1, "has", "URLSearchParams")?;
    let k = arg_str(realm, args, 0)?;
    let v = arg_str_opt(realm, args, 1)?;
    Ok(Value::Bool(params_pairs(realm, o).iter().any(|(kk, vv)| *kk == k && v.as_ref().map(|v| vv == v).unwrap_or(true))))
}

fn params_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let o = params_of(realm, &this)?;
    require_args(realm, args, 2, "set", "URLSearchParams")?;
    let k = arg_str(realm, args, 0)?;
    let v = arg_str(realm, args, 1)?;
    let mut pairs = params_pairs(realm, o);
    match pairs.iter().position(|(kk, _)| *kk == k) {
        Some(i) => {
            pairs[i].1 = v;
            let mut seen = false;
            pairs.retain(|(kk, _)| {
                if *kk == k {
                    if seen {
                        return false;
                    }
                    seen = true;
                }
                true
            });
        }
        None => pairs.push((k, v)),
    }
    params_update(realm, o, pairs);
    Ok(Value::Undefined)
}

fn params_append(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let o = params_of(realm, &this)?;
    require_args(realm, args, 2, "append", "URLSearchParams")?;
    let k = arg_str(realm, args, 0)?;
    let v = arg_str(realm, args, 1)?;
    let mut pairs = params_pairs(realm, o);
    pairs.push((k, v));
    params_update(realm, o, pairs);
    Ok(Value::Undefined)
}

fn params_delete(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let o = params_of(realm, &this)?;
    require_args(realm, args, 1, "delete", "URLSearchParams")?;
    let k = arg_str(realm, args, 0)?;
    let v = arg_str_opt(realm, args, 1)?;
    let mut pairs = params_pairs(realm, o);
    pairs.retain(|(kk, vv)| !(*kk == k && v.as_ref().map(|v| vv == v).unwrap_or(true)));
    params_update(realm, o, pairs);
    Ok(Value::Undefined)
}

fn params_sort(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let o = params_of(realm, &this)?;
    let mut pairs = params_pairs(realm, o);
    pairs.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
    params_update(realm, o, pairs);
    Ok(Value::Undefined)
}

fn params_to_string(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let o = params_of(realm, &this)?;
    Ok(Value::str(&serialize_query(&params_pairs(realm, o))))
}

fn params_size(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let o = params_of(realm, &this)?;
    Ok(Value::Number(params_pairs(realm, o).len() as f64))
}

fn params_for_each(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let o = params_of(realm, &this)?;
    let f = arg(args, 0);
    if !realm.is_callable(&f) {
        return Err(realm.throw_type_error("Failed to execute 'forEach' on 'URLSearchParams': The callback provided as parameter 1 is not a function."));
    }
    // Iterates the live list (WebIDL iterable): changes made by the
    // callback are seen.
    let mut i = 0;
    loop {
        let Some((k, v)) = realm.host_data::<ParamsData>(o).and_then(|d| d.pairs.get(i).cloned()) else { break };
        realm.call(f.clone(), arg(args, 1), &[Value::str(&v), Value::str(&k), this.clone()])?;
        i += 1;
    }
    Ok(Value::Undefined)
}

#[derive(Clone, Copy, PartialEq)]
enum PairList { Query, Form, Header }

#[derive(Clone, Copy)]
struct PairCursor {
    owner: Option<ObjectId>,
    list: PairList,
    kind: u8,
    index: usize,
}

impl PairList {
    fn at(self, realm: &mut Realm, owner: ObjectId, index: usize) -> Option<(Value, Value)> {
        match self {
            Self::Query => realm.host_data::<ParamsData>(owner)?.pairs.get(index).map(|(k, v)| (Value::str(k), Value::str(v))),
            Self::Form => realm.host_data::<FormDataData>(owner)?.fields.get(index).map(|(k, v)| (Value::str(k), v.as_value())),
            Self::Header => realm.host_data_mut::<HeadersData>(owner)?.sorted().get(index).map(|(k, v)| (Value::str(k), Value::str(v))),
        }
    }

    fn iterator(self, realm: &mut Realm, owner: ObjectId, kind: u8) -> Value {
        let (name, next): (_, rabbithole_js::NativeFn) = match self {
            Self::Query => ("URLSearchParams Iterator", params_next),
            Self::Form => ("FormData Iterator", fd_next),
            Self::Header => ("Headers Iterator", headers_next),
        };
        let cached = state().borrow().protos.get(name).copied();
        let prototype = cached.unwrap_or_else(|| {
            let p = realm.new_object_with_proto(Some(realm.intrinsics.iterator_proto));
            let next = realm.define_method(p, "next", 0, next);
            if self == Self::Header {
                realm.define_property(p, "next", Value::Object(next), ALL);
            }
            realm.define_property(p, rabbithole_js::realm::SYM_TO_STRING_TAG, Value::str(name), CONFIGURABLE);
            crate::host::keep_by_name(realm, name, p);
            p
        });
        let it = realm.new_object_with_proto(Some(prototype));
        realm.set_host_data(it, Box::new(PairCursor { owner: Some(owner), list: self, kind, index: 0 }), rabbithole_js::Holds::Kept);
        realm.define_property(it, state().borrow().pair_iterator_owner, Value::Object(owner), 0);
        Value::Object(it)
    }

    fn next(self, realm: &mut Realm, this: Value) -> JsResult<Value> {
        let Some((id, cursor)) = this.as_object().and_then(|id| Some((id, *realm.host_data::<PairCursor>(id)?))).filter(|(_, c)| c.list == self) else {
            return Err(realm.throw_type_error("Illegal invocation"));
        };
        if let Some(owner) = cursor.owner {
            if let Some((key, value)) = self.at(realm, owner, cursor.index) {
                realm.host_data_mut::<PairCursor>(id).unwrap().index += 1;
                let item = match cursor.kind { 0 => key, 1 => value, _ => realm.new_array_value(vec![key, value]) };
                return Ok(realm.create_iter_result(item, false));
            }
            realm.host_data_mut::<PairCursor>(id).unwrap().owner = None;
            realm.define_property(id, state().borrow().pair_iterator_owner, Value::Null, 0);
        }
        Ok(realm.create_iter_result(Value::Undefined, true))
    }
}

fn params_next(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    PairList::Query.next(realm, this)
}

fn fd_next(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    PairList::Form.next(realm, this)
}

fn params_iter(realm: &mut Realm, this: Value, kind: u8) -> JsResult<Value> {
    let o = params_of(realm, &this)?;
    Ok(PairList::Query.iterator(realm, o, kind))
}

fn params_entries(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    params_iter(realm, this, 2)
}

fn params_keys(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    params_iter(realm, this, 0)
}

fn params_values(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    params_iter(realm, this, 1)
}

// --------------------------------------------------------------- Headers

pub(crate) struct HeadersData {
    pub list: Vec<(String, String)>,
    sorted: Option<Vec<(String, String)>>,
    guard: HeaderGuard,
}

#[derive(Clone, Copy)]
enum HeaderGuard {
    None,
    Request,
    RequestNoCors,
    Response,
    Immutable,
}

impl HeadersData {
    fn sorted(&mut self) -> &[(String, String)] {
        self.sorted.get_or_insert_with(|| combined_headers(&self.list))
    }
}

fn combined_headers(fields: &[(String, String)]) -> Vec<(String, String)> {
    let mut fields = fields.to_vec();
    fields.sort_by(|a, b| a.0.cmp(&b.0));
    let mut combined: Vec<(String, String)> = Vec::new();
    for (name, value) in fields {
        if let Some((_, previous)) = combined.last_mut().filter(|(key, _)| *key == name && name != "set-cookie") {
            previous.push_str(", ");
            previous.push_str(&value);
        } else {
            combined.push((name, value));
        }
    }
    combined
}

fn headers_of(realm: &mut Realm, this: &Value) -> JsResult<ObjectId> {
    match this.v() {
        V::Object(o) if realm.host_data::<HeadersData>(o).is_some() => Ok(o),
        _ => Err(realm.throw_type_error("Illegal invocation")),
    }
}

pub(crate) fn make_headers(realm: &mut Realm, list: Vec<(String, String)>) -> ObjectId {
    let p = proto("Headers");
    let o = realm.new_object_with_proto(Some(p));
    realm.set_host_data(o, Box::new(HeadersData { list, sorted: None, guard: HeaderGuard::None }), rabbithole_js::Holds::Nothing);
    realm.set_class_name(o, "Headers");
    o
}

/// Copy the list of a native Headers object for an internal HTTP handoff.
pub(crate) fn headers_from_init(realm: &mut Realm, init: &Value) -> JsResult<Vec<(String, String)>> {
    if let Some(headers) = init.as_object().and_then(|id| realm.host_data::<HeadersData>(id)) {
        return Ok(headers.list.clone());
    }
    convert_headers_init(realm, init)
}

fn convert_headers_init(realm: &mut Realm, init: &Value) -> JsResult<Vec<(String, String)>> {
    if init.is_undefined() {
        return Ok(Vec::new());
    }
    let Some(id) = init.as_object() else {
        return realm.type_error("Headers init must be a sequence or record");
    };
    let method = realm.get_method(init.clone(), PropertyKey::Symbol(rabbithole_js::realm::SYM_ITERATOR))?;
    if let Some(method) = method {
        let (iterator, next) = realm.get_iterator_from_method(init.clone(), method)?;
        let mut pairs = Vec::new();
        realm.for_each_step(iterator, next, |realm, item, index| {
            if index >= rabbithole_js::interop::MAX_LIST_LENGTH {
                return Err(realm.out_of_memory());
            }
            if !item.is_object() {
                return realm.type_error("Headers sequence entries must be iterable objects");
            }
            let mut pair = Vec::new();
            realm.for_each_iterated(item, |realm, value, index| {
                if index >= rabbithole_js::interop::MAX_LIST_LENGTH {
                    return Err(realm.out_of_memory());
                }
                pair.push(to_byte_string(realm, value)?);
                Ok(())
            })?;
            pairs.push(pair);
            Ok(())
        })?;
        return pairs.into_iter().map(|pair| {
            let Ok([name, value]) = <[String; 2]>::try_from(pair) else {
                return realm.type_error("Headers sequence entries must have two items");
            };
            header_pair(realm, name, value)
        }).collect();
    }
    let mut fields = Vec::new();
    for key in realm.own_keys(id)? {
        if !realm.get_own_property_any(id, &key)?.is_some_and(|property| property.enumerable()) {
            continue;
        }
        let PropertyKey::String(name) = &key else {
            return realm.type_error("A Symbol cannot be converted to a header name");
        };
        let name = to_byte_string(realm, Value::String(name.clone()))?;
        let value = realm.get(init.clone(), key)?;
        fields.push((name, to_byte_string(realm, value)?));
    }
    fields.into_iter().map(|(name, value)| header_pair(realm, name, value)).collect()
}

fn header_name(realm: &mut Realm, name: String) -> JsResult<String> {
    if !rabbithole_net::mime::is_http_token(&name) {
        return realm.type_error("Invalid HTTP header name");
    }
    Ok(name.to_ascii_lowercase())
}

fn header_pair(realm: &mut Realm, name: String, value: String) -> JsResult<(String, String)> {
    let name = header_name(realm, name)?;
    let value = value.trim_matches([' ', '\t', '\r', '\n']);
    if value.contains(['\0', '\r', '\n']) {
        return realm.type_error("Invalid HTTP header value");
    }
    Ok((name, value.to_string()))
}

fn header_name_arg(realm: &mut Realm, args: &[Value]) -> JsResult<String> {
    let name = byte_string(realm, args, 0)?;
    header_name(realm, name)
}

fn header_pair_args(realm: &mut Realm, args: &[Value]) -> JsResult<(String, String)> {
    if args.len() < 2 {
        return realm.type_error("A header name and value are required");
    }
    let name = byte_string(realm, args, 0)?;
    let value = byte_string(realm, args, 1)?;
    header_pair(realm, name, value)
}

fn is_response_cookie(name: &str) -> bool {
    matches!(name, "set-cookie" | "set-cookie2")
}

enum HeaderEdit<'a> {
    Set(&'a str),
    Append(&'a str),
    Delete,
}

fn forbidden_request_header(name: &str, value: &str) -> bool {
    rabbithole_net::cors::is_forbidden_request_header(name)
        || (matches!(name, "x-http-method" | "x-http-method-override" | "x-method-override")
            && value.split(',').any(|method| forbidden_method(method.trim())))
}

fn request_header_change_allowed(fields: &[(String, String)], name: &str, edit: HeaderEdit, no_cors: bool) -> bool {
    let value = match edit { HeaderEdit::Set(value) | HeaderEdit::Append(value) => value, HeaderEdit::Delete => "" };
    if forbidden_request_header(name, value) {
        return false;
    }
    if !no_cors {
        return true;
    }
    if !matches!(name, "accept" | "accept-language" | "content-language" | "content-type" | "range") {
        return false;
    }
    match edit {
        HeaderEdit::Delete => true,
        HeaderEdit::Set(value) => name != "range" && is_safelisted_byte_string(name, value),
        HeaderEdit::Append(value) => {
            if name == "range" {
                return false;
            }
            let joined = fields.iter().filter(|(key, _)| key == name).map(|(_, v)| v.as_str())
                .chain(std::iter::once(value)).collect::<Vec<_>>().join(", ");
            is_safelisted_byte_string(name, &joined)
        }
    }
}

fn is_safelisted_byte_string(name: &str, value: &str) -> bool {
    if value.is_ascii() {
        return rabbithole_net::cors::is_safelisted_request_header(name, value);
    }
    RequestHeaderValue::from_byte_string(value).is_some_and(|value| {
        rabbithole_net::cors::is_safelisted_request_header_bytes(name, value.as_bytes())
    })
}

fn header_change_allowed(realm: &mut Realm, id: ObjectId, name: &str, edit: HeaderEdit) -> JsResult<bool> {
    let headers = realm.host_data::<HeadersData>(id).unwrap();
    match headers.guard {
        HeaderGuard::None => Ok(true),
        HeaderGuard::Request => Ok(request_header_change_allowed(&headers.list, name, edit, false)),
        HeaderGuard::RequestNoCors => Ok(request_header_change_allowed(&headers.list, name, edit, true)),
        HeaderGuard::Response => Ok(!is_response_cookie(name)),
        HeaderGuard::Immutable => realm.type_error("Headers are immutable"),
    }
}

fn header_change_finished(headers: &mut HeadersData) {
    if matches!(headers.guard, HeaderGuard::RequestNoCors) {
        headers.list.retain(|(name, _)| name != "range");
    }
    headers.sorted = None;
}

fn request_headers(headers: Vec<(String, String)>, no_cors: bool) -> Vec<(String, String)> {
    let mut list = Vec::new();
    for (name, value) in headers {
        if request_header_change_allowed(&list, &name, HeaderEdit::Append(&value), no_cors) {
            list.push((name, value));
        }
    }
    list
}

fn headers_ctor(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    if realm.new_target().is_undefined() {
        return realm.type_error("Headers requires new");
    }
    let list = convert_headers_init(realm, &arg(args, 0))?;
    let headers = make_headers(realm, list);
    let prototype = realm.proto_from_new_target(proto("Headers"));
    realm.obj_mut(headers).set_proto(Some(prototype));
    Ok(Value::Object(headers))
}

fn headers_get(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let o = headers_of(realm, &this)?;
    let k = header_name_arg(realm, args)?;
    let vals: Vec<String> = realm.host_data::<HeadersData>(o).unwrap().list.iter().filter(|(kk, _)| *kk == k).map(|(_, v)| v.clone()).collect();
    Ok(if vals.is_empty() { Value::Null } else { Value::str(&vals.join(", ")) })
}

fn headers_has(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let o = headers_of(realm, &this)?;
    let k = header_name_arg(realm, args)?;
    Ok(Value::Bool(realm.host_data::<HeadersData>(o).unwrap().list.iter().any(|(kk, _)| *kk == k)))
}

fn headers_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let o = headers_of(realm, &this)?;
    let (k, v) = header_pair_args(realm, args)?;
    if !header_change_allowed(realm, o, &k, HeaderEdit::Set(&v))? {
        return Ok(Value::Undefined);
    }
    let d = realm.host_data_mut::<HeadersData>(o).unwrap();
    d.list.retain(|(kk, _)| *kk != k);
    d.list.push((k, v));
    header_change_finished(d);
    Ok(Value::Undefined)
}

fn headers_append(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let o = headers_of(realm, &this)?;
    let (k, v) = header_pair_args(realm, args)?;
    if !header_change_allowed(realm, o, &k, HeaderEdit::Append(&v))? {
        return Ok(Value::Undefined);
    }
    let fields = realm.host_data_mut::<HeadersData>(o).unwrap();
    fields.list.push((k, v));
    header_change_finished(fields);
    Ok(Value::Undefined)
}

fn headers_delete(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let o = headers_of(realm, &this)?;
    let k = header_name_arg(realm, args)?;
    if !header_change_allowed(realm, o, &k, HeaderEdit::Delete)? {
        return Ok(Value::Undefined);
    }
    let fields = realm.host_data_mut::<HeadersData>(o).unwrap();
    fields.list.retain(|(kk, _)| *kk != k);
    header_change_finished(fields);
    Ok(Value::Undefined)
}

fn headers_for_each(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let o = headers_of(realm, &this)?;
    let f = arg(args, 0);
    if !realm.is_callable(&f) {
        return realm.type_error("Headers callback is not a function");
    }
    let mut index = 0;
    while let Some((name, value)) = PairList::Header.at(realm, o, index) {
        realm.call(f.clone(), arg(args, 1), &[value, name, this.clone()])?;
        index += 1;
    }
    Ok(Value::Undefined)
}

fn headers_iter(realm: &mut Realm, this: Value, kind: u8) -> JsResult<Value> {
    let o = headers_of(realm, &this)?;
    Ok(PairList::Header.iterator(realm, o, kind))
}

fn headers_next(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    PairList::Header.next(realm, this)
}

fn headers_get_set_cookie(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let o = headers_of(realm, &this)?;
    let values = realm.host_data::<HeadersData>(o).unwrap().list.iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("set-cookie"))
        .map(|(_, value)| Value::str(value))
        .collect();
    Ok(realm.new_array_value(values))
}

fn headers_entries(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    headers_iter(realm, this, 2)
}

fn headers_keys(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    headers_iter(realm, this, 0)
}

fn headers_values(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    headers_iter(realm, this, 1)
}

// --------------------------------------------------------- Request/Response

pub(crate) struct BodyData {
    pub bytes: Vec<u8>,
    pub used: bool,
    present: bool,
    network: Option<NetworkBody>,
    /// Privileged source navigation metadata; never derived from JS properties.
    pub navigation: Option<Request>,
    /// The response was produced by a service worker (its redirects stay invisible to ResourceTiming).
    intercepted: bool,
    /// Where an opaque response came from. Scripts see no URL.
    opaque_url: Option<Url>,
    /// The address space a server's answer came from, as the network code
    /// saw it. Scripts neither see nor set it.
    from: Option<rabbithole_net::local_network::AddressSpace>,
}

struct NetworkBody {
    reader: Option<rabbithole_net::fetch::ApiBodyStream>,
    keepalive: Option<std::rc::Rc<KeepaliveReservation>>,
    // The response keeps it (see `Heap::link`): the read that settles it
    // can end before the page's code asks for it.
    opaque_completion: Option<ObjectId>,
}

/// The upload counts against its client group until the fetch finishes,
/// including the interval after a streaming response exposes its headers.
struct KeepaliveReservation {
    total: std::rc::Rc<std::cell::Cell<usize>>,
    bytes: usize,
}

impl Drop for KeepaliveReservation {
    fn drop(&mut self) {
        self.total.set(self.total.get() - self.bytes);
    }
}

fn reserve_keepalive(request: &Request, keepalive: bool) -> Result<Option<KeepaliveReservation>, ()> {
    if !keepalive || !request.url.is_http() {
        return Ok(None);
    }
    let bytes = request.body.as_ref().map_or(0, |body| body.data.len());
    if bytes == 0 {
        return Ok(None);
    }
    let state = state();
    let mut state = state.borrow_mut();
    let total = state.keepalive_bytes.get_or_insert_with(Default::default);
    let next = total.get().checked_add(bytes).filter(|&size| size <= 64 * 1024).ok_or(())?;
    total.set(next);
    Ok(Some(KeepaliveReservation { total: total.clone(), bytes }))
}

pub(crate) struct PendingFetchRead {
    owner: ObjectId,
    resolve: Value,
    reject: Value,
    result: std::sync::mpsc::Receiver<Result<Vec<u8>, rabbithole_net::fetch::FetchError>>,
    /// Set for a Cache.put read, which gathers the body natively.
    capture: Option<Box<CacheCapture>>,
}

#[derive(Clone)]
struct FileInfo {
    name: String,
    last_modified: i64,
}

struct BlobData {
    file: Option<FileInfo>,
    bytes: Vec<u8>,
    mime: String,
}

pub(crate) fn body_bytes_from_value(realm: &mut Realm, v: &Value) -> JsResult<(Vec<u8>, Option<String>)> {
    match v.v() {
        V::Undefined | V::Null => Ok((Vec::new(), None)),
        V::String(s) => Ok((s.to_rust_string().into_bytes(), Some("text/plain;charset=UTF-8".into()))),
        V::Object(o) => {
            if let Some(p) = realm.host_data::<ParamsData>(o) {
                return Ok((serialize_query(&p.pairs).into_bytes(), Some("application/x-www-form-urlencoded;charset=UTF-8".into())));
            }
            if let Some(f) = realm.host_data::<FormDataData>(o) {
                use rabbithole_net::fetch::MultipartValue;
                let b = Body::multipart_entries(f.fields.iter().map(|(name, entry)| {
                    let part = match entry {
                        FormValue::Text(text) => MultipartValue::Text(text),
                        FormValue::File(id) => {
                            let blob = realm.host_data::<BlobData>(*id).unwrap();
                            MultipartValue::File { filename: &blob.file.as_ref().unwrap().name, mime: &blob.mime, bytes: &blob.bytes }
                        }
                    };
                    (name.as_str(), part)
                }));
                return Ok((b.data, Some(b.content_type)));
            }
            if let Some(blob) = realm.host_data::<BlobData>(o) {
                return Ok((blob.bytes.clone(), (!blob.mime.is_empty()).then(|| blob.mime.clone())));
            }
            if let Some(b) = realm.host_data::<BodyData>(o) {
                return Ok((b.bytes.clone(), None));
            }
            let buffer = match &realm.obj(o).kind {
                rabbithole_js::ObjectKind::ArrayBuffer(_) => Some(o),
                rabbithole_js::ObjectKind::TypedArray(view) | rabbithole_js::ObjectKind::DataView(view) =>
                    Some(view.buffer),
                _ => None,
            };
            if let Some(buffer) = buffer {
                let shared = matches!(&realm.obj(buffer).kind,
                    rabbithole_js::ObjectKind::ArrayBuffer(data) if data.shared || data.block.is_some());
                if shared {
                    return realm.type_error("BodyInit requires a non-shared buffer");
                }
                // A detached buffer copies as no bytes (Web IDL).
                return Ok((buffer_source_bytes(realm, v, "BodyInit")?, None));
            }
            let s = realm.to_rust_string(v.clone())?;
            Ok((s.into_bytes(), Some("text/plain;charset=UTF-8".into())))
        }
        other => {
            let s = realm.to_rust_string(other.to_value())?;
            Ok((s.into_bytes(), Some("text/plain;charset=UTF-8".into())))
        }
    }
}

/// Internal slots of Request and Response objects, read by the Web IDL
/// attribute getters on their prototypes. Private symbols: invisible to
/// scripts, and traced with the object.
pub(crate) const FETCH_SLOTS: &[&str] = &["url", "status", "statusText", "headers", "type", "redirected", "method",
    "credentials", "mode", "cache", "redirect", "referrer", "signal", "destination", "referrerPolicy", "keepalive", "integrity", "upload", "targetAddressSpace"];

fn slot_key(name: &str) -> PropertyKey {
    let index = FETCH_SLOTS.iter().position(|slot| *slot == name).expect("unknown fetch slot");
    PropertyKey::Symbol(state().borrow().fetch_slots[index])
}

fn set_slot(realm: &mut Realm, o: ObjectId, name: &str, value: Value) {
    realm.define_property(o, slot_key(name), value, rabbithole_js::WRITABLE | CONFIGURABLE);
}

/// Host-side write of a Request slot (service worker dispatch).
pub(crate) fn set_request_slot(realm: &mut Realm, o: ObjectId, name: &str, value: Value) { set_slot(realm, o, name, value); }

fn slot_value(realm: &mut Realm, this: &Value, class: &str, name: &str) -> JsResult<Value> {
    let Some(o) = this.as_object().filter(|o| realm.obj(*o).class_name() == Some(class)) else {
        return realm.type_error(&format!("Illegal invocation: {name} of a non-{class}"));
    };
    let key = slot_key(name);
    Ok(realm.obj(o).props.get(&key).map(|p| p.value.clone()).unwrap_or_else(|| match name {
        "keepalive" => Value::Bool(false),
        "targetAddressSpace" => Value::str("unknown"),
        _ => Value::str(""),
    }))
}

/// Internal-slot read of a Request's field, never observable through script
/// overrides on the instance. Same defaults as the prototype getters.
fn request_slot(realm: &Realm, o: ObjectId, name: &str) -> Value {
    let key = slot_key(name);
    realm.obj(o).props.get(&key).map(|p| p.value.clone()).unwrap_or_else(|| match name {
        "keepalive" => Value::Bool(false),
        "signal" => Value::Undefined,
        "targetAddressSpace" => Value::str("unknown"),
        _ => Value::str(""),
    })
}

macro_rules! slot_getters {
    ($class:literal: $($f:ident $name:literal),*) => {
        $(fn $f(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> { slot_value(realm, &this, $class, $name) })*
    };
}
slot_getters!("Response": response_url "url", response_status "status", response_status_text "statusText", response_headers "headers", response_type "type", response_redirected "redirected");
slot_getters!("Request": request_method "method", request_url "url", get_request_headers "headers", request_destination "destination", request_referrer "referrer",
    request_referrer_policy "referrerPolicy", request_mode "mode", request_credentials "credentials", request_cache "cache", request_redirect "redirect",
    request_integrity "integrity", request_keepalive "keepalive", request_signal "signal", request_target_address_space "targetAddressSpace");

slot_getters!("XMLHttpRequest": xhr_upload "upload");

fn response_ok(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let status = slot_value(realm, &this, "Response", "status")?;
    Ok(Value::Bool(status.as_number().is_some_and(|s| (200.0..300.0).contains(&s))))
}

/// Build a Response object from bytes + metadata.
fn make_response(realm: &mut Realm, url: &str, status: u16, status_text: &str, mut headers: Vec<(String, String)>, body: Option<Vec<u8>>, ty: &str) -> Value {
    let p = proto("Response");
    let o = realm.new_object_with_proto(Some(p));
    realm.set_host_data(o, Box::new(BodyData { present: body.is_some(), bytes: body.unwrap_or_default(), used: false, network: None, navigation: None, intercepted: false, opaque_url: None, from: None }), rabbithole_js::Holds::Kept);
    realm.set_class_name(o, "Response");
    realm.native_root(Value::Object(o));
    headers.retain(|(name, _)| !is_response_cookie(name));
    let h = make_headers(realm, headers);
    realm.host_data_mut::<HeadersData>(h).unwrap().guard = if ty == "default" { HeaderGuard::Response } else { HeaderGuard::Immutable };
    set_slot(realm, o, "url", Value::str(url));
    set_slot(realm, o, "status", Value::Number(status as f64));
    set_slot(realm, o, "statusText", Value::str(status_text));
    set_slot(realm, o, "headers", Value::Object(h));
    set_slot(realm, o, "type", Value::str(ty));
    set_slot(realm, o, "redirected", Value::Bool(false));
    Value::Object(o)
}

/// The engine's record of a Response: its internal slots. Properties a script
/// defines on the object never change it.
pub(crate) struct ResponseRecord {
    pub url: String,
    pub status: u16,
    pub status_text: String,
    pub ty: String,
    pub redirected: bool,
    pub headers: Vec<(String, String)>,
}

/// Where the opaque response `o` was loaded from (none for a stored one).
pub(crate) fn opaque_response_url(realm: &Realm, o: ObjectId) -> Option<Url> {
    realm.host_data::<BodyData>(o)?.opaque_url.clone()
}

/// Where the network code saw the answer `o` come from. None for one that a
/// script made or a cache kept.
pub(crate) fn response_from(realm: &Realm, o: ObjectId) -> Option<rabbithole_net::local_network::AddressSpace> {
    realm.host_data::<BodyData>(o)?.from
}

/// The record of `value`, when it is a Response.
pub(crate) fn response_record(realm: &mut Realm, value: &Value) -> Option<ResponseRecord> {
    let o = value.as_object().filter(|o| realm.obj(*o).class_name() == Some("Response") && realm.host_data::<BodyData>(*o).is_some())?;
    let slot = |realm: &Realm, name: &str| realm.obj(o).props.get(&slot_key(name)).map(|p| p.value.clone());
    let text = |realm: &mut Realm, name: &str| slot(realm, name).and_then(|v| realm.to_rust_string(v).ok()).unwrap_or_default();
    let url = text(realm, "url");
    let status_text = text(realm, "statusText");
    let ty = text(realm, "type");
    let status = slot(realm, "status").and_then(|v| v.as_number()).unwrap_or(0.0) as u16;
    let redirected = slot(realm, "redirected").is_some_and(|v| realm.to_boolean(&v));
    let headers = slot(realm, "headers").and_then(|v| v.as_object()).and_then(|h| realm.host_data::<HeadersData>(h)).map(|d| d.list.clone()).unwrap_or_default();
    Some(ResponseRecord { url, status, status_text, ty, redirected, headers })
}

/// `bodyLimit(kind)`: the most bytes read from a script's own stream for a
/// `"cache"` entry or a `"response"`, whose limit is the network's.
pub(crate) fn body_limit(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let limit = if arg_str(realm, args, 0)? == "cache" { crate::CacheStorageLimits::default().max_origin_bytes } else { MAX_STREAM_REPLY };
    Ok(Value::Number(limit as f64))
}

const MAX_STREAM_REPLY: usize = 32 * 1024 * 1024;
const CACHE_QUOTA: &str = "Cache entry exceeds the storage quota";

/// What Cache.put stores for one Response, read from the object's slots. A
/// script only ever holds it as an opaque object.
pub(crate) struct CacheCapture {
    pub record: ResponseRecord,
    pub body: Vec<u8>,
}

/// `cacheCapture(response, fallback)`: a promise for the response's capture.
/// `fallback` is the body of a Response the script built over its own stream;
/// it is used only for a response that has neither a native body nor a URL.
pub(crate) fn cache_capture(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let response = arg(args, 0);
    let Some(record) = response_record(realm, &response) else {
        return rejected(realm, "TypeError", "Cache.put requires a Response");
    };
    if record.status == 206 {
        return rejected(realm, "TypeError", "Partial responses cannot be cached.");
    }
    if record.headers.iter().any(|(name, value)| name.eq_ignore_ascii_case("vary") && value.split(',').any(|v| v.trim() == "*")) {
        return rejected(realm, "TypeError", "Responses with Vary: * cannot be cached.");
    }
    let owner = response.as_object().expect("a recorded response is an object");
    let data = realm.host_data::<BodyData>(owner).expect("a recorded response has a body record");
    let (present, used, streamed) = (data.present, data.used, data.network.is_some());
    if present && used {
        return rejected(realm, "TypeError", "body stream already read");
    }
    if present && streamed {
        let read = realm.host_data::<BodyData>(owner).and_then(|data| data.network.as_ref())
            .and_then(|network| network.reader.as_ref()).map(|reader| reader.read());
        let Some(result) = read else { return rejected(realm, "TypeError", "A streamed body must be consumed through its reader") };
        realm.host_data_mut::<BodyData>(owner).unwrap().used = true;
        let promise = queue_fetch_read(realm, owner, result);
        if let Some(pending) = state().borrow_mut().pending_fetch_reads.last_mut() {
            pending.capture = Some(Box::new(CacheCapture { record, body: Vec::new() }));
        }
        return Ok(Value::Object(promise));
    }
    let body = if present {
        take_body(realm, &response)?
    } else if record.url.is_empty() && !arg(args, 1).is_undefined() {
        buffer_source_bytes(realm, &arg(args, 1), "Failed to read the response body")?
    } else {
        Vec::new()
    };
    let capture = make_cache_capture(realm, CacheCapture { record, body });
    realm.native_root(capture.clone());
    resolved(realm, capture)
}

fn make_cache_capture(realm: &mut Realm, capture: CacheCapture) -> Value {
    // No prototype: resolving a promise with it looks nothing up on the page.
    let o = realm.new_object_with_proto(None);
    realm.set_host_data(o, Box::new(capture), rabbithole_js::Holds::Nothing);
    Value::Object(o)
}

/// A Response holding a stored record (a Cache Storage match) in its own slots.
pub(crate) fn make_recorded_response(realm: &mut Realm, record: ResponseRecord, body: Vec<u8>) -> Value {
    let value = make_response(realm, &record.url, record.status, &record.status_text, record.headers, Some(body), &record.ty);
    let o = value.as_object().unwrap();
    set_slot(realm, o, "redirected", Value::Bool(record.redirected));
    if let Some(headers) = realm.obj(o).props.get(&slot_key("headers")).and_then(|p| p.value.as_object()) {
        // Cached response headers stay writable, as a constructed Response's are.
        realm.host_data_mut::<HeadersData>(headers).unwrap().guard = HeaderGuard::Response;
    }
    value
}

/// A `basic` Response object for a network response (a service worker's
/// navigation preload response).
pub(crate) fn make_network_response(realm: &mut Realm, r: &rabbithole_net::Response) -> Value {
    let text = r.status_text.clone().unwrap_or_else(|| status_text(r.status).to_string());
    let value = make_response(realm, &r.url.to_string(), r.status, &text, r.headers.clone(), Some(r.body.clone()), "basic");
    if let Some(data) = value.as_object().and_then(|o| realm.host_data_mut::<BodyData>(o)) { data.from = r.from; }
    value
}

fn status_text(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        206 => "Partial Content",
        301 => "Moved Permanently",
        302 => "Found",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "",
    }
}

pub(crate) fn take_body(realm: &mut Realm, this: &Value) -> JsResult<Vec<u8>> {
    let V::Object(o) = this.v() else {
        return Err(realm.throw_type_error("Illegal invocation"));
    };
    let Some(b) = realm.host_data_mut::<BodyData>(o) else {
        return Err(realm.throw_type_error("Illegal invocation"));
    };
    if !b.present {
        return Ok(Vec::new());
    }
    if b.network.is_some() {
        return realm.type_error("A streamed body must be consumed through its reader");
    }
    if b.used {
        return Err(realm.throw_type_error("body stream already read"));
    }
    b.used = true;
    Ok(b.bytes.clone())
}

/// The body of a Response handed to the page by a service worker
/// (`respondWith`): bytes of a buffered body, or the live network reader of
/// a streamed one, which moves to the intercepted request's page.
pub(crate) fn take_body_for_reply(realm: &mut Realm, this: &Value, keep_body: bool) -> JsResult<(Vec<u8>, FetchReplyBody)> {
    let V::Object(o) = this.v() else {
        return Err(realm.throw_type_error("Illegal invocation"));
    };
    let Some(b) = realm.host_data_mut::<BodyData>(o) else {
        return Err(realm.throw_type_error("Illegal invocation"));
    };
    if !b.present || !keep_body {
        return Ok((Vec::new(), FetchReplyBody::Buffered));
    }
    if b.used {
        return Err(realm.throw_type_error("body stream already read"));
    }
    if let Some(network) = b.network.as_mut() {
        let Some(reader) = network.reader.take() else {
            return realm.type_error("A streamed body must be consumed through its reader");
        };
        b.used = true;
        return Ok((Vec::new(), FetchReplyBody::Network(Some(reader))));
    }
    b.used = true;
    Ok((b.bytes.clone(), FetchReplyBody::Buffered))
}

/// Whether the body of `response` is in the native object.
pub(crate) fn has_native_body(realm: &Realm, response: ObjectId) -> bool {
    realm.host_data::<BodyData>(response).is_some_and(|body| body.present)
}

pub(crate) fn has_fetch_body(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    fetch_body_flag(realm, args, |body| body.present)
}

pub(crate) fn fetch_body_used(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    fetch_body_flag(realm, args, |body| body.used)
}

pub(crate) fn has_network_fetch_body(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    fetch_body_flag(realm, args, |body| body.present && body.network.is_some())
}

/// `fetchClass(value)`: "Request" or "Response" for a fetch object of any realm of the agent, else "".
pub(crate) fn fetch_class(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let class = arg(args, 0).as_object().filter(|id| realm.host_data::<BodyData>(*id).is_some()).and_then(|id| realm.obj(id).class_name().map(str::to_string));
    Ok(Value::str(class.as_deref().filter(|c| matches!(*c, "Request" | "Response")).unwrap_or("")))
}

pub(crate) fn is_intercepted_response(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    fetch_body_flag(realm, args, |body| body.intercepted)
}

pub(crate) fn take_opaque_fetch_completion(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let completion = arg(args, 0).as_object()
        .and_then(|owner| realm.host_data_mut::<BodyData>(owner))
        .and_then(|body| body.network.as_mut())
        .and_then(|network| network.opaque_completion.take());
    Ok(completion.map_or(Value::Undefined, Value::Object))
}

pub(crate) fn fetch_take_body_bytes(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let bytes = take_body(realm, &arg(args, 0))?;
    Ok(make_array_buffer(realm, bytes))
}

pub(crate) fn fetch_read_body(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(owner) = arg(args, 0).as_object() else {
        return rejected(realm, "TypeError", "Illegal invocation");
    };
    let Some(network) = realm.host_data::<BodyData>(owner).and_then(|body| body.network.as_ref()) else {
        return rejected(realm, "TypeError", "Response has no network body");
    };
    let Some(reader) = &network.reader else {
        return resolved(realm, Value::Null);
    };
    let result = reader.read();
    Ok(Value::Object(queue_fetch_read(realm, owner, result)))
}

fn queue_fetch_read(
    realm: &mut Realm,
    owner: ObjectId,
    result: std::sync::mpsc::Receiver<Result<Vec<u8>, rabbithole_net::fetch::FetchError>>,
) -> ObjectId {
    let (promise, resolve, reject) = realm.new_promise();
    let (resolve, reject) = (Value::Object(resolve), Value::Object(reject));
    for value in [Value::Object(owner), resolve.clone(), reject.clone()] {
        crate::host::root_value(realm, &value);
    }
    state().borrow_mut().pending_fetch_reads.push(PendingFetchRead { owner, resolve, reject, result, capture: None });
    promise
}

pub(crate) fn fetch_cancel_body(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(owner) = arg(args, 0).as_object() else { return realm.type_error("Illegal invocation") };
    if let Some(reader) = take_network_body_reader(realm, owner) {
        reader.cancel();
    }
    Ok(Value::Undefined)
}

fn take_network_body_reader(realm: &mut Realm, owner: ObjectId) -> Option<rabbithole_net::fetch::ApiBodyStream> {
    let body = realm.host_data_mut::<BodyData>(owner)?.network.as_mut()?;
    drop(body.keepalive.take());
    body.opaque_completion = None;
    body.reader.take()
}

/// Resolve the body reads whose data has arrived. A page that reads a body
/// in a loop issues its next read from the continuation of the previous one.
/// The network thread answers a read within microseconds when the data is
/// already buffered, but those reads were only looked at on the next turn of
/// the event loop, and a turn can take a long time on a busy page: a body of
/// many small parts took that many turns to arrive. After a read has been
/// served, the reads its continuation issued are given a moment to answer
/// and served in the same turn, within a small time budget.
fn run_fetch_read_jobs(realm: &mut Realm, started: std::time::Instant) -> bool {
    // Each finished read is a task of its own (its promise reactions are
    // the page's body-reading continuations: `json()`, `text()`): after
    // about one time slice since `started` the rest wait for the next tick.
    let mut any = false;
    let mut patience = std::time::Duration::ZERO;
    let signal = with_env(|env| env.network_signal());
    loop {
        state().borrow_mut().looks.reads.take(signal.as_ref());
        if !run_fetch_read_jobs_once(realm, patience) {
            break;
        }
        any = true;
        patience = std::time::Duration::from_millis(1);
        if started.elapsed() >= crate::TICK_SLICE {
            state().borrow_mut().looks.reads.again();
            break;
        }
    }
    any
}

/// One pass over the pending reads. With `patience`, the first read that has
/// not answered yet is waited for that long.
fn run_fetch_read_jobs_once(realm: &mut Realm, mut patience: std::time::Duration) -> bool {
    use std::sync::mpsc::{RecvTimeoutError, TryRecvError};
    let ready = {
        let st = state();
        let mut st = st.borrow_mut();
        let mut ready = Vec::new();
        let mut i = 0;
        while i < st.pending_fetch_reads.len() {
            let mut received = st.pending_fetch_reads[i].result.try_recv();
            if matches!(received, Err(TryRecvError::Empty)) && !patience.is_zero() {
                received = match st.pending_fetch_reads[i].result.recv_timeout(std::mem::take(&mut patience)) {
                    Ok(result) => Ok(result),
                    Err(RecvTimeoutError::Timeout) => Err(TryRecvError::Empty),
                    Err(RecvTimeoutError::Disconnected) => Err(TryRecvError::Disconnected),
                };
            }
            let result = match received {
                Ok(result) => result.map_err(|error| error.to_string()),
                Err(TryRecvError::Disconnected) => Err("Connection closed while reading Fetch body".into()),
                Err(TryRecvError::Empty) => { i += 1; continue; }
            };
            ready.push((st.pending_fetch_reads.remove(i), result));
            break;
        }
        ready
    };
    let ran = !ready.is_empty();
    for (mut pending, outcome) in ready {
        // A read for Cache.put collects the whole body here.
        if let Some(mut capture) = pending.capture.take() {
            let settled = match outcome {
                Ok(bytes) if !bytes.is_empty() && capture.body.len() + bytes.len() > crate::CacheStorageLimits::default().max_origin_bytes => {
                    if let Some(reader) = take_network_body_reader(realm, pending.owner) {
                        reader.cancel();
                    }
                    Err(CACHE_QUOTA.to_string())
                }
                Ok(bytes) if !bytes.is_empty() => {
                    capture.body.extend_from_slice(&bytes);
                    let next = realm.host_data::<BodyData>(pending.owner).and_then(|body| body.network.as_ref())
                        .and_then(|network| network.reader.as_ref()).map(|reader| reader.read());
                    match next {
                        Some(result) => {
                            pending.result = result;
                            pending.capture = Some(capture);
                            state().borrow_mut().pending_fetch_reads.push(pending);
                            continue;
                        }
                        None => Err("The response body was cancelled".to_string()),
                    }
                }
                Ok(_) => Ok(capture),
                Err(message) => Err(message),
            };
            drop(take_network_body_reader(realm, pending.owner));
            match settled {
                Ok(capture) => {
                    let capture = make_cache_capture(realm, *capture);
                    let _ = realm.call(pending.resolve.clone(), Value::Undefined, &[capture]);
                }
                Err(message) => {
                    let error = if message == CACHE_QUOTA {
                        crate::misc::dom_exception(realm, "QuotaExceededError", &message)
                    } else {
                        realm.throw_type_error(&message)
                    };
                    let _ = realm.call(pending.reject.clone(), Value::Undefined, &[error]);
                }
            }
            for value in [Value::Object(pending.owner), pending.resolve, pending.reject] {
                crate::host::unroot_value(realm, &value);
            }
            realm.run_jobs();
            continue;
        }
        // Another side of a clone may still hold these bytes. The collector
        // does not see them, but collecting that side releases them.
        let split = realm.host_data::<BodyData>(pending.owner).and_then(|body| body.network.as_ref())
            .and_then(|network| network.reader.as_ref()).is_some_and(|reader| reader.is_split());
        if let (true, Ok(bytes)) = (split, &outcome) {
            realm.note_external_bytes(bytes.len() as isize);
        }
        match outcome {
            Ok(bytes) => {
                let chunk = if bytes.is_empty() {
                    drop(take_network_body_reader(realm, pending.owner));
                    Value::Null
                } else {
                    let chunk = realm.new_object_with_proto(None);
                    let _root = realm.root_object(chunk);
                    let buffer = make_array_buffer(realm, bytes);
                    realm.define_property(chunk, "buffer", buffer, ALL);
                    Value::Object(chunk)
                };
                let _ = realm.call(pending.resolve.clone(), Value::Undefined, &[chunk]);
            }
            Err(message) => {
                drop(take_network_body_reader(realm, pending.owner));
                crate::host::log_network_failure("a response body", &message);
                let error = realm.throw_type_error("network error");
                let _ = realm.call(pending.reject.clone(), Value::Undefined, &[error]);
            }
        }
        for value in [Value::Object(pending.owner), pending.resolve, pending.reject] {
            crate::host::unroot_value(realm, &value);
        }
        realm.run_jobs();
    }
    ran
}

fn fetch_body_flag(realm: &mut Realm, args: &[Value], flag: impl FnOnce(&BodyData) -> bool) -> JsResult<Value> {
    let Some(body) = arg(args, 0).as_object().and_then(|id| realm.host_data::<BodyData>(id)) else {
        return realm.type_error("Illegal invocation");
    };
    Ok(Value::Bool(flag(body)))
}

fn resolved(realm: &mut Realm, v: Value) -> JsResult<Value> {
    let (p, resolve, _) = realm.new_promise();
    realm.call(Value::Object(resolve), Value::Undefined, &[v])?;
    Ok(Value::Object(p))
}

fn rejected(realm: &mut Realm, kind: &str, msg: &str) -> JsResult<Value> {
    let (p, _, reject) = realm.new_promise();
    let e = realm.new_error(kind, msg);
    realm.call(Value::Object(reject), Value::Undefined, &[e])?;
    Ok(Value::Object(p))
}

/// Encoding Standard UTF-8 decode consumes one leading signature.
fn decode_utf8(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))
}

fn body_text(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let bytes = match take_body(realm, &this) {
        Ok(b) => b,
        Err(e) => {
            let msg = realm.error_to_string(&e);
            return rejected(realm, "TypeError", &msg);
        }
    };
    let s = decode_utf8(&bytes);
    resolved(realm, Value::str(&s))
}

fn body_json(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let bytes = match take_body(realm, &this) {
        Ok(b) => b,
        Err(e) => {
            let msg = realm.error_to_string(&e);
            return rejected(realm, "TypeError", &msg);
        }
    };
    let s = decode_utf8(&bytes);
    let json = realm.get_str(Value::Object(realm.global()), "JSON")?;
    let parse = realm.get_str(json.clone(), "parse")?;
    match realm.call(parse, json, &[Value::str(&s)]) {
        Ok(v) => resolved(realm, v),
        Err(e) => {
            let (p, _, reject) = realm.new_promise();
            realm.call(Value::Object(reject), Value::Undefined, &[e])?;
            Ok(Value::Object(p))
        }
    }
}

pub fn make_array_buffer(realm: &mut Realm, bytes: Vec<u8>) -> Value {
    Value::Object(rabbithole_js::builtins::typed_array::buffer_from_bytes(realm, bytes))
}

fn body_array_buffer(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let bytes = match take_body(realm, &this) {
        Ok(b) => b,
        Err(e) => {
            let msg = realm.error_to_string(&e);
            return rejected(realm, "TypeError", &msg);
        }
    };
    let receiver_realm = if crate::agent::multi_realm(realm) {
        this.as_object().map(|id| crate::agent::object_realm(realm, id)).unwrap_or(realm.current_realm)
    } else {
        realm.current_realm
    };
    let buffer = realm.in_realm(receiver_realm, |realm| make_array_buffer(realm, bytes));
    realm.native_root(buffer.clone());
    resolved(realm, buffer)
}

fn body_blob(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let bytes = match take_body(realm, &this) {
        Ok(b) => b,
        Err(e) => {
            let msg = realm.error_to_string(&e);
            return rejected(realm, "TypeError", &msg);
        }
    };
    let ct = body_mime(realm, this)?;
    let blob = make_blob(realm, bytes, &ct);
    resolved(realm, blob)
}

fn body_mime(realm: &mut Realm, body: Value) -> JsResult<String> {
    let headers = body.as_object().map_or(Value::Undefined, |o| request_slot(realm, o, "headers"));
    Ok(headers.as_object().and_then(|id| realm.host_data::<HeadersData>(id)).map_or_else(String::new, |data| {
        rabbithole_net::mime::from_content_type_headers(data.list.iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case("content-type")).map(|(_, value)| value.as_str()))
    }))
}

fn body_form_data(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let bytes = match take_body(realm, &this) {
        Ok(b) => b,
        Err(e) => {
            let msg = realm.error_to_string(&e);
            return rejected(realm, "TypeError", &msg);
        }
    };
    let mime = body_mime(realm, this)?;
    let (essence, parameters) = mime.split_once(';').unwrap_or((&mime, ""));
    let fd = match essence {
        "application/x-www-form-urlencoded" => make_form_data(realm, parse_form_encoded(&bytes)),
        "multipart/form-data" => {
            let Some(boundary) = rabbithole_net::mime::parse_parameters(parameters).into_iter()
                .find_map(|(name, value)| (name == "boundary").then_some(value))
            else {
                return rejected(realm, "TypeError", "A multipart body requires a boundary");
            };
            let Some(entries) = parse_multipart_form(&bytes, boundary.as_bytes()) else {
                return rejected(realm, "TypeError", "Invalid multipart form data");
            };
            let fields = entries.into_iter().map(|entry| {
                let value = match entry.filename {
                    Some(name) => {
                        let file = FileInfo { name, last_modified: rabbithole_js::builtins::date::now_ms() as i64 };
                        let id = make_blob_object(realm, BlobData { bytes: entry.bytes.to_vec(), mime: entry.mime, file: Some(file) }, proto("File"));
                        FormValue::File(id.as_object().unwrap())
                    }
                    None => FormValue::Text(String::from_utf8_lossy(entry.bytes).into_owned()),
                };
                (entry.name, value)
            }).collect();
            make_form_data_fields(realm, fields)
        }
        _ => return rejected(realm, "TypeError", "The body is not form data"),
    };
    resolved(realm, Value::Object(fd))
}

struct MultipartPart<'a> {
    name: String,
    filename: Option<String>,
    mime: String,
    bytes: &'a [u8],
}

fn multipart_delimiter_suffix(bytes: &[u8]) -> Option<(bool, &[u8])> {
    let (closing, bytes) = bytes.strip_prefix(b"--").map_or((false, bytes), |rest| (true, rest));
    let end = bytes.iter().position(|byte| !matches!(*byte, b' ' | b'\t')).unwrap_or(bytes.len());
    let bytes = &bytes[end..];
    if closing && bytes.is_empty() {
        return Some((true, bytes));
    }
    bytes.strip_prefix(b"\r\n").map(|rest| (closing, rest))
}

fn find_multipart_delimiter<'a>(bytes: &'a [u8], marker: &[u8]) -> Option<(usize, bool, &'a [u8])> {
    bytes.windows(marker.len()).enumerate().find_map(|(index, window)| {
        if window != marker {
            return None;
        }
        multipart_delimiter_suffix(&bytes[index + marker.len()..]).map(|(closing, rest)| (index, closing, rest))
    })
}

fn parse_multipart_form<'a>(bytes: &'a [u8], boundary: &[u8]) -> Option<Vec<MultipartPart<'a>>> {
    if boundary.is_empty() || boundary.len() > 70 || boundary.last() == Some(&b' ')
        || !boundary.iter().all(|byte| byte.is_ascii_alphanumeric() || b"'()+_,-./:=? ".contains(byte))
    {
        return None;
    }
    let first_marker = [&b"--"[..], boundary].concat();
    let marker = [&b"\r\n"[..], first_marker.as_slice()].concat();
    let first = bytes.strip_prefix(&first_marker[..]).and_then(multipart_delimiter_suffix)
        .or_else(|| find_multipart_delimiter(bytes, &marker).map(|(_, closing, rest)| (closing, rest)))?;
    let (mut closing, mut remaining) = first;
    let mut fields = Vec::new();
    while !closing {
        let header_end = remaining.windows(4).position(|bytes| bytes == b"\r\n\r\n")?;
        // Header grammar parses byte strings. Decode UTF-8 only after
        // extracting the field and file names.
        let headers: String = remaining[..header_end].iter().map(|byte| char::from(*byte)).collect();
        let mut name = None;
        let mut filename = None;
        let mut mime = None;
        for line in headers.split("\r\n") {
            let (field, value) = line.split_once(':')?;
            if !rabbithole_net::mime::is_http_token(field) {
                return None;
            }
            if field.eq_ignore_ascii_case("content-disposition") {
                let (disposition, parameters) = value.split_once(';')?;
                if !disposition.trim().eq_ignore_ascii_case("form-data") {
                    return None;
                }
                for (key, value) in rabbithole_net::mime::parse_parameters(parameters) {
                    let bytes: Vec<u8> = value.chars().map(|character| character as u8).collect();
                    match key.as_str() {
                        "name" => name = Some(String::from_utf8_lossy(&bytes).into_owned()),
                        "filename" => filename = Some(String::from_utf8_lossy(&bytes).into_owned()),
                        _ => {}
                    }
                }
            } else if field.eq_ignore_ascii_case("content-type") {
                mime = Some(value.trim_matches([' ', '\t']));
            }
        }
        let body = &remaining[header_end + 4..];
        let (end, last, rest) = find_multipart_delimiter(body, &marker)?;
        let mime = mime.unwrap_or("text/plain").to_owned();
        fields.push(MultipartPart { name: name?, filename, mime, bytes: &body[..end] });
        closing = last;
        remaining = rest;
    }
    Some(fields)
}

fn response_clone(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let Some(body) = this.as_object()
        .filter(|id| realm.obj(*id).class_name() == Some("Response"))
        .and_then(|id| realm.host_data::<BodyData>(id)) else {
        return realm.type_error("Illegal invocation");
    };
    if body.used {
        return realm.type_error("Response body is already used");
    }
    let bytes = body.present.then(|| body.bytes.clone());
    let (opaque_url, from) = (body.opaque_url.clone(), body.from);
    let split = body.present && body.network.is_some();
    let source = this.as_object().unwrap();
    let Some(ResponseRecord { url, status, status_text, ty, redirected, headers }) = response_record(realm, &this) else {
        return realm.type_error("Illegal invocation");
    };
    let guard = realm.obj(source).props.get(&slot_key("headers")).and_then(|p| p.value.as_object())
        .and_then(|h| realm.host_data::<HeadersData>(h)).map_or(HeaderGuard::Response, |d| d.guard);
    let clone = make_response(realm, &url, status, &status_text, headers, bytes, &ty);
    let id = clone.as_object().unwrap();
    let data = realm.host_data_mut::<BodyData>(id).unwrap();
    (data.opaque_url, data.from) = (opaque_url, from);
    set_slot(realm, id, "redirected", Value::Bool(redirected));
    set_owner_header_guard(realm, &clone, guard)?;
    if split {
        // respondWith can transfer either side to a different realm, and
        // Cache.put reads the native body of either side. Cloning only the
        // empty buffered payload would lose the body.
        let network = realm.host_data_mut::<BodyData>(source).unwrap().network.as_mut().unwrap();
        if let Some(reader) = network.reader.take() {
            let (original, branch) = reader.tee();
            network.reader = Some(original);
            let keepalive = network.keepalive.clone();
            realm.host_data_mut::<BodyData>(id).unwrap().network = Some(NetworkBody {
                reader: Some(branch), keepalive, opaque_completion: None,
            });
        }
    }
    Ok(clone)
}

fn set_owner_header_guard(realm: &mut Realm, owner: &Value, guard: HeaderGuard) -> JsResult<()> {
    // A Request or a Response.
    let headers = owner.as_object().map_or(Value::Undefined, |o| request_slot(realm, o, "headers"));
    let id = headers_of(realm, &headers)?;
    realm.host_data_mut::<HeadersData>(id).unwrap().guard = guard;
    Ok(())
}

fn initialize_response(realm: &mut Realm, init: &Value, bytes: Option<Vec<u8>>, ct: Option<String>) -> JsResult<Value> {
    if !init.is_nullish() && !init.is_object() {
        return realm.type_error("Response init must be a dictionary");
    }
    let headers = dict_value(realm, init, "headers")?;
    let mut headers = convert_headers_init(realm, &headers)?;
    let status = dict_value(realm, init, "status")?;
    let status = if status.is_undefined() { 200 } else { realm.to_uint32(status)? as u16 };
    let status_text = dict_value(realm, init, "statusText")?;
    let status_text = if status_text.is_undefined() { String::new() } else { to_byte_string(realm, status_text)? };
    if !(200..=599).contains(&status) {
        return realm.range_error("Response status must be between 200 and 599");
    }
    if status_text.chars().any(|c| c != '\t' && (c < ' ' || c == '\u{7f}')) {
        return realm.type_error("Invalid Response status text");
    }
    if bytes.is_some() && response_status_has_no_body(status) {
        return realm.type_error("Response status does not allow a body");
    }
    if let Some(ct) = ct {
        if !headers.iter().any(|(k, _)| k == "content-type") {
            headers.push(("content-type".into(), ct));
        }
    }
    Ok(make_response(realm, "", status, &status_text, headers, bytes, "default"))
}

fn response_status_has_no_body(status: u16) -> bool {
    matches!(status, 101 | 103 | 204 | 205 | 304)
}

fn response_ctor(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    if realm.new_target().is_undefined() {
        return realm.type_error("Response requires new");
    }
    let value = arg(args, 0);
    let (bytes, mime) = if value.is_nullish() {
        (None, None)
    } else {
        let (bytes, mime) = body_bytes_from_value(realm, &value)?;
        (Some(bytes), mime)
    };
    let response = initialize_response(realm, &arg(args, 1), bytes, mime)?;
    let proto = realm.proto_from_new_target(proto("Response"));
    realm.obj_mut(response.as_object().unwrap()).set_proto(Some(proto));
    Ok(response)
}

fn response_error(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(make_response(realm, "", 0, "", vec![], None, "error"))
}

fn response_json_static(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let json = realm.get_str(Value::Object(realm.global()), "JSON")?;
    let stringify = realm.get_str(json.clone(), "stringify")?;
    let s = realm.call(stringify, json, &[arg(args, 0)])?;
    if s.is_undefined() {
        return realm.type_error("Response data is not JSON serializable");
    }
    let s = realm.to_rust_string(s)?;
    initialize_response(realm, &arg(args, 1), Some(s.into_bytes()), Some("application/json".into()))
}

fn response_redirect(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    if args.is_empty() {
        return realm.type_error("A Response redirect URL is required");
    }
    let target = arg_str(realm, args, 0)?;
    let status = arg(args, 1);
    let status = if status.is_undefined() { 302 } else { realm.to_uint32(status)? as u16 };
    let Some(url) = resolve_url(&target) else {
        return realm.type_error("Invalid Response redirect URL");
    };
    if !matches!(status, 301 | 302 | 303 | 307 | 308) {
        return realm.range_error("Invalid Response redirect status");
    }
    let response = make_response(realm, "", status, "", vec![("location".into(), url.to_string())], None, "default");
    set_owner_header_guard(realm, &response, HeaderGuard::Immutable)?;
    Ok(response)
}

/// Request object: stores url/method/headers/body as properties + host body.
pub(crate) fn make_request(realm: &mut Realm, url: &str, method: &str, headers: Vec<(String, String)>, body: Option<Vec<u8>>) -> Value {
    let p = proto("Request");
    let o = realm.new_object_with_proto(Some(p));
    realm.set_host_data(o, Box::new(BodyData { present: body.is_some(), bytes: body.unwrap_or_default(), used: false, network: None, navigation: None, intercepted: false, opaque_url: None, from: None }), rabbithole_js::Holds::Kept);
    realm.set_class_name(o, "Request");
    let h = make_headers(realm, headers);
    realm.host_data_mut::<HeadersData>(h).unwrap().guard = HeaderGuard::Request;
    set_slot(realm, o, "url", Value::str(url));
    set_slot(realm, o, "method", Value::str(method));
    set_slot(realm, o, "headers", Value::Object(h));
    set_slot(realm, o, "credentials", Value::str("same-origin"));
    set_slot(realm, o, "mode", Value::str("cors"));
    set_slot(realm, o, "cache", Value::str("default"));
    set_slot(realm, o, "targetAddressSpace", Value::str("unknown"));
    set_slot(realm, o, "redirect", Value::str("follow"));
    set_slot(realm, o, "referrer", Value::str("about:client"));
    let signal = crate::misc::new_abort_signal(realm);
    set_slot(realm, o, "signal", Value::Object(signal));
    Value::Object(o)
}

/// The request's Web IDL Headers view interprets every wire octet
/// independently, even when the sequence would also decode as UTF-8.
/// The Request a service worker's FetchEvent exposes for `source`: its
/// mode, credentials mode, redirect mode, destination, referrer policy and
/// referrer (after the policy is applied, as main fetch does before
/// handling the fetch).
pub(crate) fn make_network_request(realm: &mut Realm, source: &Request) -> Value {
    let headers = source.headers.iter().map(|(name, value)| (name.clone(), value.to_byte_string())).collect();
    let request = make_request(realm, &source.url.to_string(), &source.method, headers, source.body.as_ref().map(|body| body.data.clone()));
    let Some(id) = request.as_object() else { return request };
    realm.native_root(request.clone());
    let referrer = source.referer.as_ref().and_then(|r| rabbithole_net::cors::referrer_for(r, &source.url, source.referrer_policy)).unwrap_or_default();
    let mode = source.mode.map_or("no-cors", rabbithole_net::RequestMode::as_str);
    for (name, value) in [
        ("mode", mode),
        ("credentials", credentials_name(source.credentials)),
        ("redirect", redirect_name(source.redirect)),
        ("destination", source.dest.as_str()),
        ("cache", cache_mode_name(source.cache)),
        ("targetAddressSpace", target_space_name(source.target_address_space)),
        ("referrerPolicy", source.referrer_policy.as_str()),
        ("referrer", referrer.as_str()),
    ] {
        set_slot(realm, id, name, Value::str(value));
    }
    request
}

fn navigation_of(realm: &mut Realm, input: &Value) -> JsResult<Option<Request>> {
    let source = input.as_object().and_then(|id| realm.host_data::<BodyData>(id)).and_then(|body| body.navigation.clone());
    let Some(mut source) = source else { return Ok(None) };
    // The native slot protects navigation authority, not the mutable header
    // list. Copy its current Headers before cloning or forwarding the request.
    let headers = request_slot(realm, input.as_object().unwrap(), "headers");
    realm.native_root(headers.clone());
    source.headers = byte_string_headers(headers_from_init(realm, &headers)?)
        .map_err(|error| realm.throw_type_error(&error))?;
    Ok(Some(source))
}
fn credentials_name(value: rabbithole_net::CredentialsMode) -> &'static str { match value { rabbithole_net::CredentialsMode::Omit => "omit", rabbithole_net::CredentialsMode::Include => "include", _ => "same-origin" } }
fn redirect_name(value: rabbithole_net::RedirectMode) -> &'static str { match value { rabbithole_net::RedirectMode::Manual => "manual", rabbithole_net::RedirectMode::Error => "error", _ => "follow" } }
/// Only host-created FetchEvents can create this slot. Clone preserves it;
/// public RequestInit.mode='navigate' can never acquire it.
pub(crate) fn make_navigation_request(realm: &mut Realm, source: &Request) -> Value {
    let request = make_network_request(realm, source);
    realm.native_root(request.clone());
    let id = request.as_object().unwrap();
    realm.host_data_mut::<BodyData>(id).unwrap().navigation = Some(source.clone());
    for (name, value) in [("mode", "navigate"), ("credentials", credentials_name(source.credentials)), ("redirect", redirect_name(source.redirect)), ("destination", source.dest.as_str())] { set_slot(realm, id, name, Value::str(value)); }
    let referer = source.referer.as_ref().map(ToString::to_string).unwrap_or_default();
    set_slot(realm, id, "referrer", Value::str(&referer));
    set_slot(realm, id, "referrerPolicy", Value::str(source.referrer_policy.as_str()));
    request
}
/// Snapshot a navigation override dictionary exactly once, including inherited
/// and non-enumerable members. An empty init preserves the privileged source;
/// any supplied member resets mode/origin/referrer to the worker client.
fn navigation_init(realm: &mut Realm, source: &Option<Request>, init: Value) -> JsResult<(Value, bool)> {
    if source.is_none() || init.is_nullish() { return Ok((init, false)); }
    if init.as_object().is_none() { return Err(realm.throw_type_error("Request init must be a dictionary")); }
    let snapshot = realm.new_object_with_proto(None); realm.native_root(Value::Object(snapshot));
    let mut overridden = false;
    for name in ["body", "cache", "credentials", "duplex", "headers", "integrity", "keepalive", "method", "mode", "priority", "redirect", "referrer", "referrerPolicy", "signal", "targetAddressSpace", "window"] {
        let value = realm.get_str(init.clone(), name)?;
        if !value.is_undefined() { realm.native_root(value.clone()); realm.define_property(snapshot, name, value, ALL); overridden = true; }
    }
    Ok((Value::Object(snapshot), overridden))
}
struct RequestParts {
    url: String,
    method: String,
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
    body_from_input: bool,
}

fn request_id(realm: &Realm, value: &Value) -> Option<ObjectId> {
    value.as_object().filter(|id| realm.obj(*id).class_name() == Some("Request") && realm.host_data::<BodyData>(*id).is_some())
}

fn normalize_http_method(method: &str) -> String {
    let upper = method.to_ascii_uppercase();
    if matches!(upper.as_str(), "DELETE" | "GET" | "HEAD" | "OPTIONS" | "POST" | "PUT") { upper } else { method.to_string() }
}

/// Read the request payload and validate method, URL, and body presence.
fn request_parts(realm: &mut Realm, input: &Value, init: &Value) -> JsResult<RequestParts> {
    if !init.is_nullish() && !init.is_object() {
        return realm.type_error("Request init must be a dictionary");
    }
    let source = request_id(realm, input);
    let (mut url, mut method, mut headers, mut body) = match source {
        Some(o) => {
            let u = request_slot(realm, o, "url");
            let m = request_slot(realm, o, "method");
            let h = request_slot(realm, o, "headers");
            let list = h.as_object().and_then(|h| realm.host_data::<HeadersData>(h).map(|d| d.list.clone())).unwrap_or_default();
            let source_body = realm.host_data::<BodyData>(o).unwrap();
            let b = source_body.present.then(|| source_body.bytes.clone());
            (realm.to_rust_string(u)?, realm.to_rust_string(m)?, list, b)
        }
        None => {
            let u = match realm_url_of(realm, input) {
                Some(u) => u.to_string(),
                None => realm.to_rust_string(input.clone())?,
            };
            (u, "GET".to_string(), Vec::new(), None)
        }
    };
    let mut body_from_input = source.is_some() && body.is_some();
    if init.is_object() {
        let duplex = dict_value(realm, init, "duplex")?;
        if !duplex.is_undefined() && realm.to_rust_string(duplex)? != "half" {
            return realm.type_error("Invalid Request duplex");
        }
        let m = dict_value(realm, init, "method")?;
        if !m.is_undefined() {
            let m = to_byte_string(realm, m)?;
            if !rabbithole_net::mime::is_http_token(&m) || forbidden_method(&m) {
                return realm.type_error("Invalid or forbidden Request method");
            }
            method = normalize_http_method(&m);
        }
        let hv = dict_value(realm, init, "headers")?;
        if !hv.is_undefined() {
            headers = convert_headers_init(realm, &hv)?;
        }
        let bv = dict_value(realm, init, "body")?;
        if !bv.is_nullish() {
            let (b, ct) = body_bytes_from_value(realm, &bv)?;
            body = Some(b);
            body_from_input = false;
            if let Some(ct) = ct {
                if !headers.iter().any(|(k, _)| k == "content-type") {
                    headers.push(("content-type".into(), ct));
                }
            }
        }
        if bv.is_nullish() && source.is_some_and(|id| realm.host_data::<BodyData>(id).unwrap().used) {
            return realm.type_error("Request body is already used");
        }
    } else if source.is_some_and(|id| realm.host_data::<BodyData>(id).unwrap().used) {
        return realm.type_error("Request body is already used");
    }
    if body.is_some() && matches!(method.as_str(), "GET" | "HEAD") {
        return realm.type_error("GET and HEAD requests cannot have a body");
    }
    let Some(parsed) = resolve_url(&url) else {
        return realm.type_error("Invalid Request URL");
    };
    if source.is_none() && (!parsed.username.is_empty() || !parsed.password.is_empty()) {
        return realm.type_error("Request URLs cannot contain credentials");
    }
    url = parsed.to_string();
    Ok(RequestParts { url, method, headers, body, body_from_input })
}

fn request_init_member(realm: &mut Realm, init: &Value, input: &Value, name: &str) -> JsResult<Value> {
    let value = dict_value(realm, init, name)?;
    if value.is_undefined() {
        if let Some(o) = request_id(realm, input) {
            return Ok(request_slot(realm, o, name));
        }
    }
    Ok(value)
}

fn target_space_name(space: Option<AddressSpace>) -> &'static str {
    match space {
        Some(AddressSpace::Public) => "public",
        Some(AddressSpace::Local) => "local",
        Some(AddressSpace::Loopback) => "loopback",
        None => "unknown",
    }
}

fn request_target_space(realm: &mut Realm, init: &Value, input: &Value) -> JsResult<Option<AddressSpace>> {
    let mut value = dict_value(realm, init, "targetAddressSpace")?;
    if value.is_undefined() {
        let Some(id) = request_id(realm, input) else { return Ok(None) };
        value = request_slot(realm, id, "targetAddressSpace");
    }
    match realm.to_rust_string(value)?.as_str() {
        // The value of a request that named none; one passed as the init brings it.
        "unknown" => Ok(None),
        "public" => Ok(Some(AddressSpace::Public)),
        "local" => Ok(Some(AddressSpace::Local)),
        "loopback" => Ok(Some(AddressSpace::Loopback)),
        _ => realm.type_error("Invalid Request targetAddressSpace"),
    }
}

fn cache_mode_name(mode: rabbithole_net::cache::CacheMode) -> &'static str {
    use rabbithole_net::cache::CacheMode::*;
    match mode { Default => "default", NoStore => "no-store", Reload => "reload", NoCache => "no-cache", ForceCache => "force-cache", OnlyIfCached => "only-if-cached" }
}
fn request_cache_mode(mode: &str) -> Option<rabbithole_net::cache::CacheMode> {
    use rabbithole_net::cache::CacheMode::*;
    Some(match mode {
        "default" => Default,
        "no-store" => NoStore,
        "reload" => Reload,
        "no-cache" => NoCache,
        "force-cache" => ForceCache,
        "only-if-cached" => OnlyIfCached,
        _ => return None,
    })
}

fn validate_request_priority(realm: &mut Realm, init: &Value) -> JsResult<Option<rabbithole_net::Priority>> {
    let priority = dict_value(realm, init, "priority")?;
    if priority.is_undefined() {
        return Ok(None);
    }
    let priority = realm.to_rust_string(priority)?;
    match priority.as_str() {
        "auto" => Ok(None),
        "low" => Ok(Some(rabbithole_net::Priority::Low)),
        "high" => Ok(Some(rabbithole_net::Priority::High)),
        _ => realm.type_error("Invalid Request priority"),
    }
}

fn request_referrer_value(realm: &mut Realm, value: Value) -> JsResult<String> {
    let text = realm.to_rust_string(value)?;
    if text.is_empty() || text == "about:client" {
        return Ok(text);
    }
    let Some(url) = resolve_url(&text) else {
        return realm.type_error("Invalid Request referrer URL");
    };
    let document = with_env(|env| env.document_url());
    if url.origin() != document.origin() || url.origin() == "null" {
        return Ok("about:client".into());
    }
    Ok(url.to_string())
}

fn request_ctor(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    if realm.new_target().is_undefined() || args.is_empty() {
        return realm.type_error("Request requires new and a URL");
    }
    let input = arg(args, 0);
    let navigation = navigation_of(realm, &input)?;
    let (init, overridden) = navigation_init(realm, &navigation, arg(args, 1))?;
    let parts_input = navigation.as_ref().map(|request| make_navigation_request(realm, request)).unwrap_or_else(|| input.clone());
    realm.native_root(parts_input.clone());
    let RequestParts { url, method, headers, body, .. } = request_parts(realm, &parts_input, &init)?;
    let window = dict_value(realm, &init, "window")?;
    if !window.is_nullish() {
        return realm.type_error("Request init window must be null");
    }
    validate_request_priority(realm, &init)?;
    let target = request_target_space(realm, &init, &input)?;
    let request = if let Some(source) = navigation.as_ref().filter(|_| !overridden) { make_navigation_request(realm, source) } else { make_request(realm, &url, &method, headers, body) };
    realm.native_root(request.clone());
    let id = request.as_object().unwrap();
    set_slot(realm, id, "targetAddressSpace", Value::str(target_space_name(target)));
    let prototype = realm.proto_from_new_target(proto("Request"));
    realm.obj_mut(id).set_proto(Some(prototype));
    let mut signal = if init.as_object().is_some() { realm.get_str(init.clone(), "signal")? } else { Value::Undefined };
    if signal.is_undefined() { if let Some(o) = request_id(realm, &input) { signal = request_slot(realm, o, "signal"); } }
    if !signal.is_nullish() {
        let Some(source) = signal.as_object().filter(|id| realm.obj(*id).class_name() == Some("AbortSignal")) else {
            return realm.type_error("Request init signal must be an AbortSignal");
        };
        let signal = crate::misc::dependent_abort_signal(realm, &[source])?;
        set_slot(realm, id, "signal", Value::Object(signal));
    }
    for name in ["mode", "credentials", "redirect"] {
        let mut value = if init.as_object().is_some() { realm.get_str(init.clone(), name)? } else { Value::Undefined };
        let explicit = !value.is_undefined();
        if value.is_undefined() {
            if let Some(source) = &navigation {
                value = Value::str(match name { "mode" => if overridden { "same-origin" } else { "navigate" }, "credentials" => credentials_name(source.credentials), _ => redirect_name(source.redirect) });
            } else if let Some(o) = request_id(realm, &input) { value = request_slot(realm, o, name); }
        }
        if !value.is_undefined() {
            let text = realm.to_rust_string(value.clone())?;
            let valid = match name {
                "mode" => rabbithole_net::RequestMode::parse(&text).is_some() && (text != "navigate" || (!explicit && navigation.is_some() && !overridden)),
                "credentials" => rabbithole_net::CredentialsMode::parse(&text).is_some(),
                _ => rabbithole_net::RedirectMode::parse(&text).is_some(),
            };
            if !valid { return Err(realm.throw_type_error("Invalid Request policy")); }
            set_slot(realm, id, name, Value::str(&text));
        }
    }
    let mut policy = if init.is_object() { realm.get_str(init.clone(), "referrerPolicy")? } else { Value::Undefined };
    if policy.is_undefined() && navigation.is_some() && !overridden {
        policy = Value::str(navigation.as_ref().unwrap().referrer_policy.as_str());
    } else if let (true, true, Some(o)) = (policy.is_undefined(), navigation.is_none(), request_id(realm, &input)) {
        policy = request_slot(realm, o, "referrerPolicy");
    }
    if !policy.is_undefined() {
        let text = realm.to_rust_string(policy.clone())?;
        if !text.is_empty() && rabbithole_net::cors::ReferrerPolicy::parse(&text).filter(|policy| policy.as_str() == text).is_none() { return Err(realm.throw_type_error("Invalid Request referrer policy")); }
        set_slot(realm, id, "referrerPolicy", Value::str(&text));
    }
    let mode = realm.get_str(request.clone(), "mode")?;
    let mode = realm.to_rust_string(mode)?;
    let no_cors = mode == "no-cors";
    if no_cors && !rabbithole_net::cors::is_simple_method(&method) {
        return realm.type_error("Non-safelisted Request method in no-cors mode");
    }
    let cache = request_init_member(realm, &init, &input, "cache")?;
    if !cache.is_undefined() {
        let text = realm.to_rust_string(cache)?;
        if request_cache_mode(&text).is_none() || (text == "only-if-cached" && mode != "same-origin") {
            return realm.type_error("Invalid Request cache mode");
        }
        set_slot(realm, id, "cache", Value::str(&text));
    }
    let keepalive = request_init_member(realm, &init, &input, "keepalive")?;
    let keepalive = Value::Bool(realm.to_boolean(&keepalive));
    set_slot(realm, id, "keepalive", keepalive);
    let integrity = request_init_member(realm, &init, &input, "integrity")?;
    let integrity = if integrity.is_undefined() { String::new() } else { realm.to_rust_string(integrity)? };
    set_slot(realm, id, "integrity", Value::str(&integrity));
    if navigation.is_none() || overridden {
        let referrer = if overridden {
            dict_value(realm, &init, "referrer")?
        } else {
            request_init_member(realm, &init, &input, "referrer")?
        };
        if !referrer.is_undefined() {
            let referrer = request_referrer_value(realm, referrer)?;
            set_slot(realm, id, "referrer", Value::str(&referrer));
        }
    }
    if navigation.is_none() || overridden {
        let headers = realm.get_str(request.clone(), "headers")?;
        let headers = realm.host_data_mut::<HeadersData>(headers.as_object().unwrap()).unwrap();
        headers.list = request_headers(std::mem::take(&mut headers.list), no_cors);
        headers.guard = if no_cors { HeaderGuard::RequestNoCors } else { HeaderGuard::Request };
    }
    Ok(request)
}

fn request_clone(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    if request_id(realm, &this).is_none() {
        return realm.type_error("Illegal invocation");
    }
    if let Some(source) = navigation_of(realm, &this)? {
        let request = make_navigation_request(realm, &source);
        let signal = request_slot(realm, this.as_object().unwrap(), "signal");
        if let Some(source) = signal.as_object() {
            let signal = crate::misc::dependent_abort_signal(realm, &[source])?;
            set_slot(realm, request.as_object().unwrap(), "signal", Value::Object(signal));
        }
        return Ok(request);
    }
    let RequestParts { url, method, headers, body, .. } = request_parts(realm, &this, &Value::Undefined)?;
    let request = make_request(realm, &url, &method, headers, body);
    realm.native_root(request.clone());
    if let Some(o) = request.as_object() {
        for name in ["mode", "credentials", "redirect", "referrer", "referrerPolicy", "cache", "keepalive", "integrity", "targetAddressSpace"] {
            let value = request_slot(realm, this.as_object().unwrap(), name);
            if !value.is_undefined() { set_slot(realm, o, name, value); }
        }
        let signal = request_slot(realm, this.as_object().unwrap(), "signal");
        if let Some(source) = signal.as_object() {
            let signal = crate::misc::dependent_abort_signal(realm, &[source])?;
            set_slot(realm, o, "signal", Value::Object(signal));
        }
        let old_headers = request_slot(realm, this.as_object().unwrap(), "headers");
        if let Some(guard) = old_headers.as_object().and_then(|id| realm.host_data::<HeadersData>(id)).map(|d| d.guard) {
            set_owner_header_guard(realm, &request, guard)?;
        }
    }
    Ok(request)
}

/// Where the result of a background request goes.
pub(crate) enum FetchSink {
    /// `fetch()`: settle the promise (resolve, reject functions; rooted).
    Promise(Value, Value, String),
    /// Asynchronous `XMLHttpRequest` (rooted).
    Xhr(ObjectId, u64),
}

/// Owned bytes/metadata only: no Value or heap identity crosses worker realms.
pub(crate) struct FetchReply {
    pub response: rabbithole_net::Response,
    pub status_text: String,
    pub response_type: String,
    pub redirected: bool,
    pub intercepted: bool,
    /// A service worker's opaque answer: the URL it was loaded from, if known.
    pub opaque_url: Option<Url>,
    pub body: FetchReplyBody,
}

pub(crate) enum FetchReplyBody {
    Buffered,
    Network(Option<rabbithole_net::fetch::ApiBodyStream>),
    Opaque(rabbithole_net::fetch::ApiBodyStream),
}
impl From<rabbithole_net::Response> for FetchReply {
    fn from(response: rabbithole_net::Response) -> Self {
        let status_text = response.status_text.clone().unwrap_or_else(|| status_text(response.status).to_string());
        let response_type = if response.status == 0 { "opaque" } else { "basic" }.into();
        Self { response, status_text, response_type, redirected: false, intercepted: false, opaque_url: None, body: FetchReplyBody::Buffered }
    }
}

impl From<rabbithole_net::fetch::ApiStreamResponse> for FetchReply {
    fn from(streamed: rabbithole_net::fetch::ApiStreamResponse) -> Self {
        let response = streamed.head.response;
        Self {
            status_text: response.status_text.clone().unwrap_or_else(|| status_text(response.status).to_string()),
            response_type: streamed.head.kind.as_str().to_string(),
            redirected: streamed.head.redirected,
            intercepted: false,
            opaque_url: None,
            response,
            body: match streamed.opaque_transport {
                Some(transport) => FetchReplyBody::Opaque(transport),
                None => FetchReplyBody::Network(streamed.body),
            },
        }
    }
}
pub(crate) enum FetchReceiver {
    Network(std::sync::mpsc::Receiver<Result<rabbithole_net::Response, String>>),
    Stream(std::sync::mpsc::Receiver<Result<rabbithole_net::fetch::ApiStreamResponse, rabbithole_net::fetch::FetchError>>),
    Worker(std::sync::mpsc::Receiver<Result<FetchReply, String>>),
    Xhr(std::sync::mpsc::Receiver<(std::time::Instant, Result<rabbithole_net::Response, String>)>),
}
impl FetchReceiver {
    fn try_recv(&self) -> Result<(Option<std::time::Instant>, Result<FetchReply, String>), std::sync::mpsc::TryRecvError> {
        match self {
            Self::Network(rx) => rx.try_recv().map(|r| (None, r.map(FetchReply::from))),
            Self::Stream(rx) => rx.try_recv().map(|r| (None, r.map(FetchReply::from).map_err(|error| error.to_string()))),
            Self::Worker(rx) => rx.try_recv().map(|r| (None, r)),
            Self::Xhr(rx) => rx.try_recv().map(|(time, r)| (Some(time), r.map(FetchReply::from))),
        }
    }
}
pub(crate) struct PendingFetch {
    pub rx: FetchReceiver,
    pub sink: FetchSink,
    pub promise: Option<ObjectId>,
    pub cancellation: Option<std::rc::Rc<crate::service_worker::FetchCancellation>>,
    keepalive: Option<KeepaliveReservation>,
    /// The request's integrity metadata (empty when there is none).
    integrity: String,
    /// Redirect targets found in violation of a directive, to report.
    /// With the URL first requested, which violation reports name.
    csp_guard: Option<(crate::csp::RedirectGuard, Url, &'static str)>,
    /// Abandons the network request if this entry is dropped before its
    /// response head arrived (abort, document teardown).
    abort: AbortOnDrop,
    /// A keepalive request: it outlives the document that made it.
    pub(crate) survives_unload: bool,
}
impl PendingFetch {
    /// End the head wait even if another realm retains the detached state.
    /// A keepalive request loses its owner but keeps its transport.
    pub(crate) fn detach_for_unload(&mut self) {
        if let Some(token) = self.abort.0.take() {
            if !self.survives_unload { token.cancel(); }
        }
    }
}
/// Cancels a request that is still waiting for its response head when the
/// page stops caring about it.
pub(crate) struct AbortOnDrop(Option<rabbithole_net::CancelToken>);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        if let Some(token) = self.0.take() { token.cancel(); }
    }
}
fn reply_object(realm: &mut Realm, reply: FetchReply, keepalive: Option<KeepaliveReservation>) -> Value {
    let r = reply.response;
    let from = r.from;
    // An opaque redirect retains the URL of the redirect response.
    let opaque_url = (reply.response_type == "opaque").then(|| r.url.clone());
    let url = if opaque_url.is_some() { String::new() } else { r.url.to_string() };
    let (body, reader, completion) = match reply.body {
        FetchReplyBody::Buffered => (
            (r.status != 0 && !response_status_has_no_body(r.status)).then_some(r.body),
            None,
            None,
        ),
        FetchReplyBody::Network(reader) => (reader.as_ref().map(|_| Vec::new()), reader, None),
        FetchReplyBody::Opaque(transport) => {
            let completion = transport.read();
            (None, Some(transport), Some(completion))
        }
    };
    let value = make_response(realm, &url, r.status, &reply.status_text, r.headers, body, &reply.response_type);
    if let Some(o) = value.as_object() {
        let redirected = reply.response_type != "opaque" && reply.redirected;
        set_slot(realm, o, "redirected", Value::Bool(redirected));
        let opaque_completion = completion.map(|result| queue_fetch_read(realm, o, result));
        if let Some(promise) = opaque_completion {
            realm.heap.link(o, promise);
        }
        realm.host_data_mut::<BodyData>(o).unwrap().intercepted = reply.intercepted;
        realm.host_data_mut::<BodyData>(o).unwrap().opaque_url = opaque_url;
        realm.host_data_mut::<BodyData>(o).unwrap().from = from;
        realm.host_data_mut::<BodyData>(o).unwrap().network = reader.map(|reader| NetworkBody {
            reader: Some(reader),
            keepalive: keepalive.map(std::rc::Rc::new),
            opaque_completion,
        });
    }
    value
}
/// Called only in the owning realm by the AbortSignal wrapper.
pub(crate) fn cancel_fetch(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let id = arg(args, 0).as_object();
    let reason = if arg(args, 1).is_undefined() { None } else { Some(arg_str(realm, args, 1)?) };
    let pending = {
        let st = state(); let mut st = st.borrow_mut();
        let index = st.pending_fetches.iter().position(|p| p.promise.is_some() && p.promise == id);
        index.map(|i| st.pending_fetches.remove(i))
    };
    let Some(p) = pending else { return Ok(Value::Bool(false)); };
    if let Some(cancelled) = p.cancellation { cancelled.cancel(reason); }
    if let FetchSink::Promise(resolve, reject, _) = p.sink {
        crate::host::unroot_value(realm, &resolve);
        crate::host::unroot_value(realm, &reject);
    }
    Ok(Value::Bool(true))
}

fn byte_string_headers(fields: Vec<(String, String)>) -> Result<Vec<(String, RequestHeaderValue)>, String> {
    fields.into_iter().map(|(name, value)| {
        let value = RequestHeaderValue::from_byte_string(&value).ok_or("Cannot convert value to a header ByteString")?;
        Ok((name, value))
    }).collect()
}

/// Build the network request for a script-initiated fetch.
fn build_request(url: &str, method: &str, headers: Vec<(String, RequestHeaderValue)>, body: Option<&[u8]>) -> Result<Request, String> {
    let Some(url) = Url::parse_absolute(url) else {
        return Err(format!("Failed to fetch: invalid URL {url}"));
    };
    let mut request = Request::new(method, url);
    request.headers = headers;
    // A script body type (including a generated one) already lives in
    // Headers. Passing it through the native text-only body field would
    // serialize non-ASCII parameters with a second encoding.
    request.body = body.map(|body| Body { content_type: String::new(), data: body.to_vec() });
    let referer = with_env(|env| env.document_url());
    let policy = crate::window::request_referrer_policy();
    let referer = crate::window::referrer_source(referer);
    Ok(crate::window::with_client_origin(request.with_referer(referer).with_referrer_policy(policy).with_dest(rabbithole_net::Destination::Empty).with_mode(rabbithole_net::RequestMode::Cors, rabbithole_net::CredentialsMode::SameOrigin)))
}

/// When the first of `pending` reaches the `timeout` of its XMLHttpRequest.
pub(crate) fn first_xhr_deadline(realm: &Realm, pending: &[PendingFetch]) -> Option<std::time::Instant> {
    pending.iter().filter_map(|p| xhr_deadline(realm, &p.sink)).min()
}

fn xhr_deadline(realm: &Realm, sink: &FetchSink) -> Option<std::time::Instant> {
    match sink {
        FetchSink::Xhr(o, generation) => realm.host_data::<XhrData>(*o)
            .filter(|xhr| xhr.generation == *generation && xhr.timeout != 0)
            .map(|xhr| xhr.sent_at + std::time::Duration::from_millis(u64::from(xhr.timeout))),
        _ => None,
    }
}

/// `RH_DEBUG_FETCH`: log script `fetch()` requests and their outcome.
fn debug_fetch() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RH_DEBUG_FETCH").is_some())
}

/// Deliver finished background requests (called from the timer loop).
/// Returns whether any completed.
pub(crate) fn run_ready_fetches(realm: &mut Realm) -> bool {
    let signal = with_env(|env| env.network_signal());
    state().borrow_mut().looks.fetches.take(signal.as_ref());
    // The next completed fetch (in the order they were started), taken from
    // the queue only when it is about to be delivered: each completion is a
    // task of its own, and after about one time slice the rest wait for the
    // next tick (input, rendering and timers get a turn in between).
    let next_ready = |realm: &mut Realm| {
        let st = state();
        let mut st = st.borrow_mut();
        let mut i = 0;
        while i < st.pending_fetches.len() {
            let deadline = xhr_deadline(realm, &st.pending_fetches[i].sink);
            let (result, timed_out) = match st.pending_fetches[i].rx.try_recv() {
                Ok((time, _)) if time.zip(deadline).is_some_and(|(time, deadline)| time >= deadline) =>
                    (Err("request timed out".into()), true),
                Ok((_, result)) => (result, false),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => (Err("network error".into()), false),
                Err(std::sync::mpsc::TryRecvError::Empty) if deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline) =>
                    (Err("request timed out".into()), true),
                Err(std::sync::mpsc::TryRecvError::Empty) => { i += 1; continue; }
            };
            let request = st.pending_fetches.remove(i);
            return Some((request.sink, result, timed_out, request.keepalive, request.integrity, request.csp_guard));
        }
        None
    };
    let started = std::time::Instant::now();
    let mut any = false;
    while let Some((sink, r, timed_out, keepalive, integrity, csp_guard)) = next_ready(realm) {
        any = true;
        // Redirects a policy refused or reported are reported now.
        if let Some((guard, requested, directive)) = csp_guard {
            for target in guard.take() {
                crate::csp::blocks(realm, directive, &target, Some(&requested), None);
            }
        }
        let r = r.and_then(|reply| check_integrity(reply, &integrity));
        match sink {
            FetchSink::Promise(resolve, reject, url) => {
                if debug_fetch() {
                    match &r {
                        Ok(resp) => {
                            let r = &resp.response;
                            eprintln!("[fetch-js] < {} -> {} {} {}B", url.chars().take(160).collect::<String>(), r.status, r.content_type, r.body.len());
                            if r.status >= 400 && !r.body.is_empty() {
                                eprintln!("[fetch-js]   error body: {}", String::from_utf8_lossy(&r.body[..r.body.len().min(400)]).replace('\n', " "));
                            }
                        }
                        Err(e) => eprintln!("[fetch-js] < {} -> ERROR {e}", url.chars().take(160).collect::<String>()),
                    }
                }
                match r {
                    Ok(resp) => {
                        let resp_obj = reply_object(realm, resp, keepalive);
                        let _ = realm.call(resolve.clone(), Value::Undefined, &[resp_obj]);
                    }
                    Err(e) => {
                        drop(keepalive);
                        crate::host::log_network_failure(&url, &e);
                        let err = realm.new_error("TypeError", "Failed to fetch");
                        let _ = realm.call(reject.clone(), Value::Undefined, &[err]);
                    }
                }
                crate::host::unroot_value(realm, &resolve);
                crate::host::unroot_value(realm, &reject);
            }
            FetchSink::Xhr(o, generation) => {
                xhr_complete(realm, o, generation, r.and_then(|reply| reply.into_buffered()), if timed_out { "timeout" } else { "error" });
                crate::host::unroot_value(realm, &Value::Object(o));
            }
        }
        realm.run_jobs();
        if started.elapsed() >= crate::TICK_SLICE {
            state().borrow_mut().looks.fetches.again();
            break;
        }
    }
    run_fetch_read_jobs(realm, started) || any
}

/// The check of each redirect target against `directive`.
fn fetch_redirect_check(directive: &'static str) -> Option<(rabbithole_net::RedirectCheck, crate::csp::RedirectGuard)> {
    crate::csp::redirect_check(crate::csp::RedirectKind::Url(directive))
}

impl FetchReply {
    /// The whole response, reading a live network body to its end (callers without a streaming consumer).
    pub(crate) fn into_buffered(mut self) -> Result<rabbithole_net::Response, String> {
        match std::mem::replace(&mut self.body, FetchReplyBody::Buffered) {
            FetchReplyBody::Network(Some(reader)) => {
                let mut bytes = Vec::new();
                loop {
                    match reader.read().recv() {
                        Ok(Ok(chunk)) if chunk.is_empty() => break,
                        Ok(Ok(chunk)) => bytes.extend_from_slice(&chunk),
                        _ => return Err("the body could not be read".into()),
                    }
                }
                self.response.body = bytes;
            }
            FetchReplyBody::Opaque(transport) => transport.cancel(),
            _ => {}
        }
        Ok(self.response)
    }
}

/// Fetch's integrity check: with integrity metadata the whole body is read
/// and compared first; an opaque response, or a mismatch, is a network error.
fn check_integrity(mut reply: FetchReply, integrity: &str) -> Result<FetchReply, String> {
    if integrity.trim().is_empty() {
        return Ok(reply);
    }
    if reply.response_type == "opaque" || reply.response.status == 0 {
        if let FetchReplyBody::Opaque(transport) | FetchReplyBody::Network(Some(transport)) = reply.body {
            transport.cancel();
        }
        return Err("integrity check on an opaque response".into());
    }
    if let FetchReplyBody::Network(reader) = &mut reply.body {
        let mut bytes = Vec::new();
        if let Some(reader) = reader.take() {
            loop {
                match reader.read().recv() {
                    Ok(Ok(chunk)) if chunk.is_empty() => break,
                    Ok(Ok(chunk)) => bytes.extend_from_slice(&chunk),
                    _ => return Err("the body could not be read".into()),
                }
            }
        }
        reply.response.body = bytes;
        reply.body = FetchReplyBody::Buffered;
    }
    if crate::webcrypto::integrity_matches(integrity, &reply.response.body) { Ok(reply) } else { Err("integrity check failed".into()) }
}

/// Perform a request through the environment synchronously.
pub(crate) fn do_fetch(url: &str, method: &str, headers: &[(String, String)], body: &[u8]) -> Result<rabbithole_net::Response, String> {
    if url.starts_with("blob:") {
        return blob_url_request(url, method, headers);
    }
    // Fetch-standard semantics (CORS, credentials, opaque responses) are
    // applied by the network layer for requests with a mode.
    let headers = headers.iter().map(|(name, value)| (name.clone(), value.clone().into())).collect();
    let req = build_request(url, method, headers, (!body.is_empty()).then_some(body))?;
    if let Some(result) = crate::service_worker::intercept_blocking(&req) { return result.and_then(FetchReply::into_buffered); }
    with_env(|env| env.fetch(req))
}

/// HTML "fetch a classic worker-imported script" with an HTTP cache mode:
/// like a script element without `crossorigin`, a no-CORS load that needs no
/// permission of the other origin. The policies of the worker decide where
/// it may load from, the network layer checks the type of the answer (Opaque
/// Response Blocking), and [`rabbithole_net::Response::opaque`] tells the
/// caller that the script's errors are not the page's to see.
pub(crate) fn fetch_imported_script(realm: &mut Realm, href: &str, cache: Option<rabbithole_net::cache::CacheMode>) -> Result<rabbithole_net::Response, String> {
    const DIRECTIVE: &str = "script-src-elem";
    const REFUSED: &str = "refused by the Content Security Policy";
    let mut request = build_request(href, "GET", Vec::new(), None)?.with_dest(rabbithole_net::Destination::Script);
    let url = request.url.clone();
    if crate::csp::blocks(realm, DIRECTIVE, &url, None, None) {
        return Err(REFUSED.into());
    }
    if href.starts_with("blob:") {
        return blob_url_request::<&[u8]>(href, "GET", &[]);
    }
    if let Some(cache) = cache { request.cache = cache; }
    let mut guard = None;
    if let Some((check, found)) = crate::csp::redirect_check(crate::csp::RedirectKind::Url(DIRECTIVE)) {
        request.redirect_check = Some(check);
        guard = Some(found);
    }
    let mut offered = request.clone();
    offered.mode = Some(rabbithole_net::RequestMode::NoCors);
    // An element load has no mode of its own: `request` keeps its
    // credentials (`same-origin`).
    request.mode = None;
    let result = match crate::service_worker::intercept_blocking(&offered) {
        None => with_env(|env| env.fetch(request)),
        Some(Ok(reply)) if reply.response_type == "opaque" => {
            // The service worker answered with a response whose bytes no
            // script gets, so none were kept. Load that script again; its
            // errors stay muted wherever the load ends.
            let from = reply.opaque_url.clone().ok_or("the bytes of the service worker's answer are not available")?;
            drop(reply);
            if from.without_fragment() != url.without_fragment() && crate::csp::blocks(realm, DIRECTIVE, &from, Some(&url), None) {
                return Err(REFUSED.into());
            }
            request.url = from;
            with_env(|env| env.fetch(request)).map(|response| rabbithole_net::Response { opaque: true, ..response })
        }
        Some(reply) => reply.and_then(FetchReply::into_buffered),
    };
    // Redirects refused (or reported) by a policy, else the final URL.
    let targets = guard.map(|guard| guard.take()).unwrap_or_default();
    let mut blocked = false;
    for target in &targets {
        blocked |= crate::csp::blocks(realm, DIRECTIVE, target, Some(&url), None);
    }
    let response = result?;
    if blocked || (targets.is_empty() && response.url.without_fragment() != url.without_fragment() && crate::csp::blocks(realm, DIRECTIVE, &response.url, Some(&url), None)) {
        return Err(REFUSED.into());
    }
    Ok(response)
}

fn fetch_fn(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    fetch_under(realm, args, "connect-src")
}

/// `__rhNative.fetchFont(url)`: `fetch` for the source of a `FontFace`.
pub(crate) fn fetch_font_native(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    fetch_under(realm, args, "font-src")
}

/// `fetch`, a request of the policies' `directive`.
fn fetch_under(realm: &mut Realm, args: &[Value], directive: &'static str) -> JsResult<Value> {
    if args.is_empty() {
        return rejected(realm, "TypeError", "fetch requires a URL");
    }
    let input = arg(args, 0);
    let navigation = match navigation_of(realm, &input) {
        Ok(source) => source,
        Err(error) => { realm.native_root(error.clone()); let (promise, _, reject) = realm.new_promise(); realm.call(Value::Object(reject), Value::Undefined, &[error])?; return Ok(Value::Object(promise)); }
    };
    let (init, overridden) = match navigation_init(realm, &navigation, arg(args, 1)) {
        Ok(init) => init,
        Err(error) => { realm.native_root(error.clone()); let (promise, _, reject) = realm.new_promise(); realm.call(Value::Object(reject), Value::Undefined, &[error])?; return Ok(Value::Object(promise)); }
    };
    let parts_input = navigation.as_ref().map(|request| make_navigation_request(realm, request)).unwrap_or_else(|| input.clone());
    realm.native_root(parts_input.clone());
    let RequestParts { url, method, headers, body, body_from_input } = match request_parts(realm, &parts_input, &init) {
        Ok(p) => p,
        Err(e) => {
            realm.native_root(e.clone());
            let (p, _, reject) = realm.new_promise();
            realm.call(Value::Object(reject), Value::Undefined, &[e])?;
            return Ok(Value::Object(p));
        }
    };
    let (p, resolve, reject) = realm.new_promise();
    for id in [p, resolve, reject] { realm.native_root(Value::Object(id)); }
    let request = (|| -> JsResult<(Request, bool, String)> {
        let mut req = if let Some(source) = navigation.as_ref().filter(|_| !overridden) { source.clone() } else { build_request(&url, &method, Vec::new(), body.as_deref()).map_err(|e| realm.throw_type_error(&e))? };
        // Dangling markup mitigation: a network error.
        if let V::String(s) = input.v() {
            if req.url.is_http() && rabbithole_net::Url::potentially_dangling_markup(&s.to_rust_string()) {
                return Err(realm.throw_type_error("Failed to fetch"));
            }
        }
        if navigation.is_none() && crate::csp::blocks(realm, directive, &req.url, None, None) {
            return Err(realm.throw_type_error("Failed to fetch"));
        }
        let option = |realm: &mut Realm, name: &str| -> JsResult<Option<(String, bool)>> {
            let mut v = if init.as_object().is_some() { realm.get_str(init.clone(), name)? } else { Value::Undefined };
            let explicit = !v.is_undefined();
            if v.is_undefined() {
                if let Some(source) = &navigation { v = Value::str(match name { "mode" => if overridden { "same-origin" } else { "navigate" }, "credentials" => credentials_name(source.credentials), _ => redirect_name(source.redirect) }); }
                else if let Some(o) = request_id(realm, &input) { v = request_slot(realm, o, name); }
            }
            if v.is_undefined() { Ok(None) } else { Ok(Some((realm.to_rust_string(v)?, explicit))) }
        };
        if let Some((value, explicit)) = option(realm, "mode")? {
            req.mode = Some(rabbithole_net::RequestMode::parse(&value).filter(|mode| *mode != rabbithole_net::RequestMode::Navigate || (!explicit && navigation.is_some() && !overridden)).ok_or_else(|| realm.throw_type_error("Invalid fetch mode"))?);
        }
        if let Some((v, _)) = option(realm, "credentials")? { req.credentials = rabbithole_net::CredentialsMode::parse(&v).ok_or_else(|| realm.throw_type_error("Invalid fetch credentials"))?; }
        if let Some((v, _)) = option(realm, "redirect")? { req.redirect = rabbithole_net::RedirectMode::parse(&v).ok_or_else(|| realm.throw_type_error("Invalid fetch redirect"))?; }
        let cache = request_init_member(realm, &init, &input, "cache")?;
        if !cache.is_undefined() {
            let value = realm.to_rust_string(cache)?;
            req.cache = request_cache_mode(&value).ok_or_else(|| realm.throw_type_error("Invalid fetch cache mode"))?;
            if value == "only-if-cached" && req.mode != Some(rabbithole_net::RequestMode::SameOrigin) {
                return realm.type_error("only-if-cached requires same-origin mode");
            }
        }
        if !dict_value(realm, &init, "window")?.is_nullish() {
            return realm.type_error("fetch init window must be null");
        }
        if let Some(priority) = validate_request_priority(realm, &init)? {
            req.priority = Some(priority);
        }
        req.target_address_space = request_target_space(realm, &init, &input)?;
        let referrer_input = if overridden { Value::Undefined } else { input.clone() };
        let policy = request_init_member(realm, &init, &referrer_input, "referrerPolicy")?;
        if !policy.is_undefined() {
            let text = realm.to_rust_string(policy)?;
            if !text.is_empty() { req.referrer_policy = rabbithole_net::cors::ReferrerPolicy::parse(&text).filter(|policy| policy.as_str() == text).ok_or_else(|| realm.throw_type_error("Invalid fetch referrer policy"))?; }
        }
        if req.mode == Some(rabbithole_net::RequestMode::SameOrigin) && req.url.scheme != "data" && req.client().origin().is_some_and(|origin| origin != req.url.origin()) {
            return Err(realm.throw_type_error("Cross-origin fetch is forbidden in same-origin mode"));
        }
        let no_cors = req.mode == Some(rabbithole_net::RequestMode::NoCors);
        if no_cors {
            // Fetch §5.4 (Request constructor): a no-cors request needs a
            // CORS-safelisted method; its headers have the "request-no-cors"
            // guard, which silently drops the ones that are not safelisted.
            if !matches!(req.method.as_str(), "GET" | "HEAD" | "POST") {
                return Err(realm.throw_type_error("Unsafe request method is unsupported in no-cors mode"));
            }
        }
        if navigation.is_none() || overridden {
            req.headers = byte_string_headers(request_headers(headers, no_cors))
                .map_err(|error| realm.throw_type_error(&error))?;
            let referrer = request_init_member(realm, &init, &referrer_input, "referrer")?;
            if !referrer.is_undefined() {
                let referrer = request_referrer_value(realm, referrer)?;
                if referrer != "about:client" {
                    req.referer = Url::parse_absolute(&referrer);
                }
            }
        }
        let keepalive = request_init_member(realm, &init, &input, "keepalive")?;
        let integrity = request_init_member(realm, &init, &input, "integrity")?;
        let integrity = if integrity.is_undefined() { String::new() } else { realm.to_rust_string(integrity)? };
        Ok((req, realm.to_boolean(&keepalive), integrity))
    })();
    let (request, keepalive, integrity) = match request {
        Ok(req) => req,
        Err(e) => { realm.call(Value::Object(reject), Value::Undefined, &[e])?; return Ok(Value::Object(p)); }
    };
    if body_from_input {
        // Navigation validation may have used a temporary native Request with
        // the authority snapshot. Consume the original Request's body.
        if let Some(owner) = request_id(realm, &input) {
            realm.host_data_mut::<BodyData>(owner).unwrap().used = true;
        }
    }
    // Option/URL getters can synchronously abort while the wrapper is inside
    // this native call. Observe it again before queuing SW work or network I/O.
    let signal = arg(args, 2);
    if signal.as_object().is_some() {
        let aborted = realm.get_str(signal.clone(), "aborted")?;
        if realm.to_boolean(&aborted) {
            let reason = realm.get_str(signal, "reason")?;
            realm.call(Value::Object(reject), Value::Undefined, &[reason])?;
            return Ok(Value::Object(p));
        }
    }
    let survives_unload = keepalive;
    let keepalive = match reserve_keepalive(&request, keepalive) {
        Ok(reservation) => reservation,
        Err(()) => {
            let error = realm.new_error("TypeError", "The keepalive request body exceeds the group quota");
            realm.call(Value::Object(reject), Value::Undefined, &[error])?;
            return Ok(Value::Object(p));
        }
    };
    let mut csp_guard = None;
    if !url.starts_with("blob:") {
        // (Set before interception: a worker may leave the request to the network.)
        let mut request = request.clone();
        request.keepalive = survives_unload;
        if navigation.is_none() {
            if let Some((check, g)) = fetch_redirect_check(directive) {
                request.redirect_check = Some(check);
                csp_guard = Some((g, request.url.clone(), directive));
            }
        }
        // An intercepted fetch may fall through to the same network wait.
        let abort = rabbithole_net::CancelToken::new();
        request.cancel = Some(abort.clone());
        let (rx, cancellation) = if let Some((rx, token)) = crate::service_worker::intercept_fetch(&request) {
            (Some(FetchReceiver::Worker(rx)), Some(token))
        } else {
            let rx = with_env(|env| {
                env.fetch_background_stream(request.clone()).map(FetchReceiver::Stream)
                    .or_else(|| env.fetch_background(request.clone()).map(FetchReceiver::Network))
            });
            (rx, None)
        };
        if let Some(rx) = rx {
            let (resolve, reject) = (Value::Object(resolve), Value::Object(reject));
            crate::host::root_value(realm, &resolve);
            crate::host::root_value(realm, &reject);
            if debug_fetch() {
                eprintln!("[fetch-js] > {} {} body={}B headers=[{}]", request.method, url.chars().take(160).collect::<String>(), request.body.as_ref().map_or(0, |b| b.data.len()), request.headers.iter().map(|(n, v)| if n.eq_ignore_ascii_case("content-encoding") || n.eq_ignore_ascii_case("content-type") { format!("{n}={}", String::from_utf8_lossy(v.as_bytes())) } else { n.clone() }).collect::<Vec<_>>().join(","));
            }
            state().borrow_mut().pending_fetches.push(PendingFetch { rx, sink: FetchSink::Promise(resolve, reject, url.clone()), promise: Some(p), cancellation, keepalive, integrity, csp_guard, abort: AbortOnDrop(Some(abort)), survives_unload });
            return Ok(Value::Object(p));
        }
    }
    let result = if url.starts_with("blob:") { blob_url_request(&url, &request.method, &request.headers) } else { with_env(|env| env.fetch(request)) };
    if let Some((guard, requested, directive)) = csp_guard {
        for target in guard.take() {
            crate::csp::blocks(realm, directive, &target, Some(&requested), None);
        }
    }
    drop(keepalive);
    match result {
        Ok(resp) => {
            let value = reply_object(realm, resp.into(), None);
            realm.call(Value::Object(resolve), Value::Undefined, &[value])?;
        }
        Err(e) => {
            crate::host::log_network_failure(&url, &e);
            let err = realm.new_error("TypeError", "Failed to fetch");
            realm.call(Value::Object(reject), Value::Undefined, &[err])?;
        }
    }
    Ok(Value::Object(p))
}

// ------------------------------------------------------------ FormData

#[derive(Clone)]
enum FormValue {
    Text(String),
    File(ObjectId),
}

impl FormValue {
    fn as_value(&self) -> Value {
        match self {
            Self::Text(text) => Value::str(text),
            Self::File(id) => Value::Object(*id),
        }
    }
}

pub(crate) struct FormDataData {
    fields: Vec<(String, FormValue)>,
}

pub(crate) fn make_form_data(realm: &mut Realm, fields: Vec<(String, String)>) -> ObjectId {
    let fields = fields.into_iter().map(|(key, value)| (key, FormValue::Text(value))).collect();
    make_form_data_fields(realm, fields)
}

fn make_form_data_fields(realm: &mut Realm, fields: Vec<(String, FormValue)>) -> ObjectId {
    let p = proto("FormData");
    let o = realm.new_object_with_proto(Some(p));
    let has_file = fields.iter().any(|(_, value)| matches!(value, FormValue::File(_)));
    realm.set_host_data(o, Box::new(FormDataData { fields }), rabbithole_js::Holds::Kept);
    realm.set_class_name(o, "FormData");
    if has_file {
        let _root = realm.root_object(o);
        fd_file_roots(realm, o);
        fd_refresh_roots(realm, o);
    }
    o
}

/// Snapshot a FormData entry list while preserving its immutable File objects.
fn snapshot_form_value(realm: &mut Realm, value: Value) -> JsResult<Value> {
    if value.is_nullish() {
        return Ok(Value::Null);
    }
    if let Some(id) = value.as_object() {
        if let Some(data) = realm.host_data::<FormDataData>(id) {
            let fields = data.fields.clone();
            return Ok(Value::Object(make_form_data_fields(realm, fields)));
        }
        if realm.host_data::<BlobData>(id).is_some_and(|blob| blob.file.is_some()) {
            return Ok(value);
        }
    }
    Ok(Value::str(&realm.to_rust_string(value)?))
}

pub(crate) fn set_form_submission_value(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let Some(object) = host_obj(realm, &arg(args, 0)) else {
        return realm.type_error("Illegal invocation");
    };
    if !crate::shadow::instance_is_form_associated(realm, object) {
        return Err(crate::misc::dom_exception(realm, "NotSupportedError",
            "The target element is not a form-associated custom element."));
    }
    let value = snapshot_form_value(realm, arg(args, 1))?;
    let _value_root = realm.root(value.clone());
    let state = arg(args, 2);
    let state = if state.is_undefined() { value.clone() } else { snapshot_form_value(realm, state)? };

    // An adopted element keeps its wrapper. This edge traces the snapshot and
    // its File objects in that wrapper's agent for as long as it is needed.
    let key = crate::agent::table(realm).and_then(|table| table.form_submission_value_key);
    if value.is_nullish() && key.is_none() {
        return Ok(state);
    }
    let key = key.unwrap_or_else(|| {
        let key = realm.new_private_symbol(rabbithole_js::JsStr::new("CustomElement.submissionValue"));
        crate::agent::table_mut(realm).expect("script agent").form_submission_value_key = Some(key);
        key
    });
    realm.define_property(object, key, value, 0);
    Ok(state)
}

fn custom_form_value(realm: &mut Realm, element: NodeRef, key: rabbithole_js::SymbolId) -> Option<Value> {
    let wrapper = wrap(realm, element);
    let object = host_obj(realm, &wrapper)?;
    realm.get_own_property(object, &PropertyKey::Symbol(key)).map(|property| property.value)
        .filter(|value| !value.is_nullish())
}

pub(crate) fn has_custom_form_entries(realm: &mut Realm, form: NodeRef) -> bool {
    let Some(key) = crate::agent::table(realm).and_then(|table| table.form_submission_value_key) else {
        return false;
    };
    let controls: Vec<_> = with_doc(form.doc, |doc| {
        crate::misc::form_entry_controls(doc, form.node, true)
            .filter(|&node| crate::misc::custom_form_control(doc, node))
            .map(|node| (node, doc.attr(node, "name").is_some_and(|name| !name.is_empty())))
            .collect()
    });
    controls.into_iter().any(|(node, named)| {
        let Some(value) = custom_form_value(realm, NodeRef { doc: form.doc, node }, key) else { return false };
        match value.as_object().and_then(|id| realm.host_data::<FormDataData>(id)) {
            Some(data) => !data.fields.is_empty(),
            None => named,
        }
    })
}

fn form_data_ctor(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let form = arg(args, 0);
    if form.is_undefined() {
        return Ok(Value::Object(make_form_data(realm, Vec::new())));
    }
    let Some(form) = node_of(realm, &form).filter(|n| with_doc(n.doc, |doc| doc.is_form(n.node))) else {
        return realm.type_error("The first argument must be an HTMLFormElement.");
    };
    let submitter = crate::element::checked_submitter(realm, form, arg(args, 1))?;
    let data = construct_form_data(realm, form, submitter, "UTF-8")?;
    let _data_root = realm.root_object(data);

    // The listener's changes apply to the constructor result, which has its
    // own entry list. The event's FormData can be retained by script.
    let fields = realm.host_data::<FormDataData>(data).unwrap().fields.clone();
    Ok(Value::Object(make_form_data_fields(realm, fields)))
}

fn construct_form_data(realm: &mut Realm, form: NodeRef, submitter: Option<NodeId>, encoding: &str) -> JsResult<ObjectId> {
    let host = state();
    if !host.borrow_mut().constructing_form_data.insert(form) {
        return Err(crate::misc::dom_exception(realm, "InvalidStateError", "The form is already constructing its entry list."));
    }
    use crate::misc::FormEntry;
    use crate::FormSubmissionValue::{File, Text};

    let key = crate::agent::table(realm).and_then(|table| table.form_submission_value_key);
    let entries = with_doc(form.doc, |doc| crate::misc::forms_data_set(doc, form.node, submitter, encoding, key.is_some()));
    let mut fields = Vec::new();
    let mut file_roots = Vec::new();
    for (name, entry) in entries {
        let value = match entry {
            FormEntry::Native(Text(text)) => FormValue::Text(text),
            FormEntry::Native(File { filename, mime, bytes }) => {
                let info = FileInfo { name: filename, last_modified: rabbithole_js::builtins::date::now_ms() as i64 };
                let file = make_blob_object(realm, BlobData { bytes, mime, file: Some(info) }, proto("File"));
                let id = file.as_object().unwrap();
                file_roots.push(realm.root_object(id));
                FormValue::File(id)
            }
            FormEntry::Custom(node) => {
                let element = NodeRef { doc: form.doc, node };
                let Some(value) = key.and_then(|key| custom_form_value(realm, element, key)) else { continue };
                match value.v() {
                    V::Object(id) => {
                        if let Some(data) = realm.host_data::<FormDataData>(id) {
                            fields.extend(data.fields.iter().cloned());
                            file_roots.push(realm.root_object(id));
                            continue;
                        }
                        if name.is_empty() { continue; }
                        file_roots.push(realm.root_object(id));
                        FormValue::File(id)
                    }
                    V::String(text) if !name.is_empty() => FormValue::Text(text.to_rust_string()),
                    _ => continue,
                }
            }
        };
        fields.push((name, value));
    }
    let data = make_form_data_fields(realm, fields);
    let _data_root = realm.root_object(data);
    drop(file_roots);
    let event = crate::events::create_event(realm, "FormDataEvent", "formdata", &crate::EventInit::simple(true, false), true);
    let _event_root = realm.root_object(event);
    realm.define_property(event, "formData", Value::Object(data), ACC);
    crate::events::dispatch_object(realm, TargetKey::Node(form), event, None);
    host.borrow_mut().constructing_form_data.remove(&form);
    Ok(data)
}

pub(crate) fn submission_entries(realm: &mut Realm, form: NodeRef, submitter: Option<NodeId>) -> JsResult<Vec<(String, crate::FormSubmissionValue)>> {
    use crate::FormSubmissionValue;
    use rabbithole_net::encoding::Encoding;
    let encoding = with_doc(form.doc, |doc| {
        doc.attr(form.node, "accept-charset")
            .and_then(|v| v.split_ascii_whitespace().find_map(Encoding::for_label))
            .or_else(|| Encoding::for_label(&doc.character_set))
            .unwrap_or(Encoding::UTF_8)
            .output_encoding()
    });
    let data = construct_form_data(realm, form, submitter, encoding.name())?;
    let fields = &realm.host_data::<FormDataData>(data).unwrap().fields;
    Ok(fields.iter().map(|(name, value)| {
        let value = match value {
            FormValue::Text(text) => FormSubmissionValue::Text(text.clone()),
            FormValue::File(id) => {
                let blob = realm.host_data::<BlobData>(*id).unwrap();
                FormSubmissionValue::File {
                    filename: blob.file.as_ref().unwrap().name.clone(),
                    mime: blob.mime.clone(),
                    bytes: blob.bytes.clone(),
                }
            }
        };
        (name.clone(), value)
    }).collect())
}

fn fd_of(realm: &mut Realm, this: &Value) -> JsResult<ObjectId> {
    match this.v() {
        V::Object(o) if realm.host_data::<FormDataData>(o).is_some() => Ok(o),
        _ => Err(realm.throw_type_error("Illegal invocation")),
    }
}

// File identities in native data need a traced edge for as long as their
// entries exist. The private array stays writable when script freezes the form.
fn fd_file_roots(realm: &mut Realm, o: ObjectId) -> ObjectId {
    let slot = state().borrow().form_data_files;
    if let Some(array) = realm.obj(o).props.get(&PropertyKey::Symbol(slot)).and_then(|p| p.value.as_object()) {
        return array;
    }
    let array = realm.new_array(Vec::new());
    realm.define_property(o, slot, Value::Object(array), 0);
    array
}

fn fd_refresh_roots(realm: &mut Realm, o: ObjectId) {
    let slot = state().borrow().form_data_files;
    let Some(array) = realm.obj(o).props.get(&PropertyKey::Symbol(slot)).and_then(|p| p.value.as_object()) else { return };
    let files: Vec<_> = realm.host_data::<FormDataData>(o).unwrap().fields.iter().filter_map(|(_, v)| match v {
        FormValue::File(id) => Some(Value::Object(*id)),
        FormValue::Text(_) => None,
    }).collect();
    if let rabbithole_js::ObjectKind::Array { elements, length } = &mut realm.obj_mut(array).kind {
        *length = files.len() as u32;
        *elements = files;
    }
}

fn fd_entry(realm: &mut Realm, args: &[Value]) -> JsResult<(String, FormValue)> {
    if args.len() < 2 {
        return Err(realm.throw_type_error("FormData requires a name and value"));
    }
    let name = arg_str(realm, args, 0)?;
    let Some(id) = args[1].as_object().filter(|&id| realm.host_data::<BlobData>(id).is_some()) else {
        if args.len() > 2 {
            return Err(realm.throw_type_error("A filename requires a Blob"));
        }
        return Ok((name, FormValue::Text(arg_str(realm, args, 1)?)));
    };
    let filename = arg_str_opt(realm, args, 2)?;
    let blob = realm.host_data::<BlobData>(id).unwrap();
    if filename.is_none() && blob.file.is_some() {
        return Ok((name, FormValue::File(id)));
    }
    let file = FileInfo {
        name: filename.unwrap_or_else(|| "blob".into()),
        last_modified: blob.file.as_ref().map_or_else(|| rabbithole_js::builtins::date::now_ms() as i64, |f| f.last_modified),
    };
    let data = BlobData { bytes: blob.bytes.clone(), mime: blob.mime.clone(), file: Some(file) };
    let file = make_blob_object(realm, data, proto("File"));
    realm.native_root(file.clone());
    Ok((name, FormValue::File(file.as_object().unwrap())))
}

fn fd_append(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let o = fd_of(realm, &this)?;
    let entry = fd_entry(realm, args)?;
    if let FormValue::File(id) = entry.1 {
        let roots = fd_file_roots(realm, o);
        if let rabbithole_js::ObjectKind::Array { elements, length } = &mut realm.obj_mut(roots).kind {
            elements.push(Value::Object(id));
            *length = elements.len() as u32;
        }
    }
    realm.host_data_mut::<FormDataData>(o).unwrap().fields.push(entry);
    Ok(Value::Undefined)
}

fn fd_set(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let o = fd_of(realm, &this)?;
    let (key, value) = fd_entry(realm, args)?;
    if matches!(value, FormValue::File(_)) { fd_file_roots(realm, o); }
    let fields = &mut realm.host_data_mut::<FormDataData>(o).unwrap().fields;
    let mut replacement = Some(value);
    fields.retain_mut(|(name, old)| {
        if *name != key { return true }
        if let Some(new) = replacement.take() {
            *old = new;
            return true;
        }
        false
    });
    if let Some(value) = replacement { fields.push((key, value)); }
    fd_refresh_roots(realm, o);
    Ok(Value::Undefined)
}

fn fd_get(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let o = fd_of(realm, &this)?;
    if args.is_empty() {
        return realm.type_error("FormData: 1 argument required, but only 0 present.");
    }
    let k = arg_str(realm, args, 0)?;
    Ok(realm.host_data::<FormDataData>(o).unwrap().fields.iter().find(|(kk, _)| *kk == k).map(|(_, v)| v.as_value()).unwrap_or(Value::Null))
}

fn fd_get_all(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let o = fd_of(realm, &this)?;
    if args.is_empty() {
        return realm.type_error("FormData: 1 argument required, but only 0 present.");
    }
    let k = arg_str(realm, args, 0)?;
    let vals: Vec<Value> = realm.host_data::<FormDataData>(o).unwrap().fields.iter().filter(|(kk, _)| *kk == k).map(|(_, v)| v.as_value()).collect();
    Ok(realm.new_array_value(vals))
}

fn fd_has(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let o = fd_of(realm, &this)?;
    if args.is_empty() {
        return realm.type_error("FormData: 1 argument required, but only 0 present.");
    }
    let k = arg_str(realm, args, 0)?;
    Ok(Value::Bool(realm.host_data::<FormDataData>(o).unwrap().fields.iter().any(|(kk, _)| *kk == k)))
}

fn fd_delete(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let o = fd_of(realm, &this)?;
    if args.is_empty() {
        return realm.type_error("FormData: 1 argument required, but only 0 present.");
    }
    let k = arg_str(realm, args, 0)?;
    realm.host_data_mut::<FormDataData>(o).unwrap().fields.retain(|(kk, _)| *kk != k);
    fd_refresh_roots(realm, o);
    Ok(Value::Undefined)
}

fn fd_iter(realm: &mut Realm, this: Value, kind: u8) -> JsResult<Value> {
    let o = fd_of(realm, &this)?;
    Ok(PairList::Form.iterator(realm, o, kind))
}

fn fd_entries(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    fd_iter(realm, this, 2)
}

fn fd_keys(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    fd_iter(realm, this, 0)
}

fn fd_values(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    fd_iter(realm, this, 1)
}

fn fd_for_each(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let o = fd_of(realm, &this)?;
    let f = arg(args, 0);
    if !realm.is_callable(&f) {
        return Err(realm.throw_type_error("FormData.forEach requires a callable"));
    }
    let mut i = 0;
    while let Some((key, value)) = PairList::Form.at(realm, o, i) {
        realm.call(f.clone(), arg(args, 1), &[value, key, this.clone()])?;
        i += 1;
    }
    Ok(Value::Undefined)
}

// ---------------------------------------------------------------- Blob

fn normalize_blob_type(ty: &str) -> String {
    if ty.bytes().all(|b| (0x20..=0x7e).contains(&b)) { ty.to_ascii_lowercase() } else { String::new() }
}

pub(crate) fn make_blob(realm: &mut Realm, bytes: Vec<u8>, ty: &str) -> Value {
    make_blob_object(realm, BlobData { bytes, mime: ty.to_string(), file: None }, proto("Blob"))
}

fn make_blob_object(realm: &mut Realm, data: BlobData, prototype: ObjectId) -> Value {
    let class = if data.file.is_some() { "File" } else { "Blob" };
    let o = realm.new_object_with_proto(Some(prototype));
    realm.set_host_data(o, Box::new(data), rabbithole_js::Holds::Nothing);
    realm.set_class_name(o, class);
    Value::Object(o)
}

fn blob_data<'a>(realm: &'a mut Realm, this: &Value) -> JsResult<&'a BlobData> {
    let Some(id) = this.as_object().filter(|&id| realm.host_data::<BlobData>(id).is_some()) else {
        return Err(realm.throw_type_error("Illegal invocation"));
    };
    Ok(realm.host_data::<BlobData>(id).unwrap())
}

fn blob_size(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::Number(blob_data(realm, &this)?.bytes.len() as f64))
}

fn blob_type(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    Ok(Value::str(&blob_data(realm, &this)?.mime))
}

fn blob_ctor(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    construct_blob(realm, args, false)
}

fn file_ctor(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    if args.len() < 2 {
        return Err(realm.throw_type_error("File requires fileBits and fileName"));
    }
    construct_blob(realm, args, true)
}

fn construct_blob(realm: &mut Realm, args: &[Value], file: bool) -> JsResult<Value> {
    let class = if file { "File" } else { "Blob" };
    if realm.new_target().is_undefined() {
        return Err(realm.throw_type_error(&format!("{class} requires new")));
    }
    let parts = arg(args, 0);
    let opts = arg(args, if file { 2 } else { 1 });
    if !(parts.is_object() || (!file && parts.is_undefined())) {
        return Err(realm.throw_type_error("Failed to construct 'Blob': The provided value cannot be converted to a sequence."));
    }
    // Convert each part before advancing the iterator. Binary sources are
    // copied after conversion of the dictionary, whose getters can alter them.
    let mut converted = Vec::new();
    if parts.is_object() {
        let (it, next) = realm.get_iterator(parts)?;
        realm.native_root(it.clone());
        realm.native_root(next.clone());
        realm.for_each_step(it, next, |realm, part, index| {
            if index >= rabbithole_js::interop::MAX_LIST_LENGTH {
                return Err(realm.out_of_memory());
            }
            let binary = part.as_object().is_some_and(|o| realm.host_data::<BlobData>(o).is_some()
                || matches!(realm.obj(o).kind, rabbithole_js::ObjectKind::ArrayBuffer(_) | rabbithole_js::ObjectKind::TypedArray(_) | rabbithole_js::ObjectKind::DataView(_)));
            let value = if binary { part } else { Value::str(&realm.to_rust_string(part)?) };
            realm.native_root(value.clone());
            converted.push(value);
            Ok(())
        })?;
    }
    let name = if file { Some(arg_str(realm, args, 1)?) } else { None };
    if !(opts.is_undefined() || opts.is_null() || opts.is_object()) {
        return Err(realm.throw_type_error("Failed to construct 'Blob': The provided value is not of type 'BlobPropertyBag'."));
    }
    // The dictionary members, in order: endings, type.
    let native = match dict_str(realm, &opts, "endings")?.as_deref() {
        None | Some("transparent") => false,
        Some("native") => true,
        Some(other) => return Err(realm.throw_type_error(&format!("Failed to construct 'Blob': The provided value '{other}' is not a valid enum value of type EndingType."))),
    };
    let ty = dict_str(realm, &opts, "type")?.unwrap_or_default();
    let info = if let Some(name) = name {
        let modified = dict_value(realm, &opts, "lastModified")?;
        let last_modified = if modified.is_undefined() {
            rabbithole_js::builtins::date::now_ms() as i64
        } else {
            // Web IDL long long truncates and wraps modulo 2^64.
            let n = realm.to_number(modified)?.trunc() % 18446744073709551616.0;
            if n < 0.0 { ((-n) as u64).wrapping_neg() as i64 } else { n as u64 as i64 }
        };
        Some(FileInfo { name, last_modified })
    } else {
        None
    };
    let mut bytes = Vec::new();
    for p in converted {
        if native {
            if let V::String(s) = p.v() {
                // Line endings to the platform's (LF).
                let s = s.to_rust_string().replace("\r\n", "\n").replace('\r', "\n");
                bytes.extend(s.into_bytes());
                continue;
            }
        }
        let (b, _) = body_bytes_from_value(realm, &p)?;
        bytes.extend(b);
    }
    let prototype = realm.proto_from_new_target(proto(class));
    Ok(make_blob_object(realm, BlobData { bytes, mime: normalize_blob_type(&ty), file: info }, prototype))
}

/// Serialize the native payload without consulting any page-defined properties.
pub(crate) fn serialize_blob(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(blob) = args.first().and_then(Value::as_object).and_then(|o| realm.host_data::<BlobData>(o)) else {
        return Ok(Value::Null);
    };
    let bytes = Value::str(&base64_encode(&blob.bytes));
    let mime = Value::str(&blob.mime);
    let (name, modified) = match &blob.file {
        Some(f) => (Value::str(&f.name), Value::str(&f.last_modified.to_string())),
        None => (Value::Null, Value::Null),
    };
    Ok(realm.new_array_value(vec![bytes, mime, name, modified]))
}

pub(crate) fn deserialize_blob(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let [encoded, mime, name, modified] = args else { return Err(realm.throw_type_error("Invalid serialized Blob")); };
    let (V::String(encoded), V::String(mime)) = (encoded.v(), mime.v()) else { return Err(realm.throw_type_error("Invalid serialized Blob")); };
    let Some(bytes) = rabbithole_net::base64_decode(&encoded.to_rust_string()) else { return Err(realm.throw_type_error("Invalid serialized Blob bytes")); };
    let file = match (name.v(), modified.v()) {
        (V::Null, V::Null) => None,
        (V::String(name), V::String(modified)) => {
            let last_modified = modified.to_rust_string().parse().map_err(|_| realm.throw_type_error("Invalid serialized File timestamp"))?;
            Some(FileInfo { name: name.to_rust_string(), last_modified })
        }
        _ => return Err(realm.throw_type_error("Invalid serialized File metadata")),
    };
    let prototype = proto(if file.is_some() { "File" } else { "Blob" });
    Ok(make_blob_object(realm, BlobData { bytes, mime: mime.to_rust_string(), file }, prototype))
}

fn file_name(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    if let Some(info) = &blob_data(realm, &this)?.file {
        return Ok(Value::str(&info.name));
    }
    Err(realm.throw_type_error("Illegal invocation"))
}

fn file_last_modified(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    if let Some(info) = &blob_data(realm, &this)?.file {
        return Ok(Value::Number(info.last_modified as f64));
    }
    Err(realm.throw_type_error("Illegal invocation"))
}

/// A rejected promise for `e` (promise-returning operations never throw).
fn rejected_with(realm: &mut Realm, e: Value) -> JsResult<Value> {
    let (p, _, reject) = realm.new_promise();
    realm.call(Value::Object(reject), Value::Undefined, &[e])?;
    Ok(Value::Object(p))
}

fn blob_text(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let text = match blob_data(realm, &this) {
        Ok(d) => Value::str(&decode_utf8(&d.bytes)),
        Err(e) => return rejected_with(realm, e),
    };
    resolved(realm, text)
}

fn blob_array_buffer(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let bytes = match blob_data(realm, &this) {
        Ok(d) => d.bytes.clone(),
        Err(e) => return rejected_with(realm, e),
    };
    let ab = make_array_buffer(realm, bytes);
    resolved(realm, ab)
}

/// Blob.slice takes [Clamp] long long offsets, rounded to nearest-even.
fn blob_offset(realm: &mut Realm, value: Value, len: usize, default: usize) -> JsResult<usize> {
    if value.is_undefined() {
        return Ok(default);
    }
    let offset = realm.to_number(value)?.round_ties_even() as i64;
    Ok(if offset < 0 { len.saturating_sub(usize::try_from(offset.unsigned_abs()).unwrap_or(usize::MAX)) }
        else { len.min(usize::try_from(offset).unwrap_or(usize::MAX)) })
}

pub(crate) fn read_blob_buffer_sync(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let bytes = blob_data(realm, &arg(args, 0))?.bytes.clone();
    Ok(make_array_buffer(realm, bytes))
}

fn blob_slice(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let len = blob_data(realm, &this)?.bytes.len();
    let start = blob_offset(realm, arg(args, 0), len, 0)?;
    let end = blob_offset(realm, arg(args, 1), len, len)?;
    let ty = arg_str_opt(realm, args, 2)?.unwrap_or_default();
    let bytes = blob_data(realm, &this)?.bytes[start.min(end)..end].to_vec();
    Ok(make_blob(realm, bytes, &normalize_blob_type(&ty)))
}

/// `URL.createObjectURL(blob)`: `blob:<origin>/<uuid>` resolving to the
/// blob's bytes for fetch / XHR / workers until revoked.
fn url_create_object_url(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let v = arg(args, 0);
    let (bytes, ty) = match v.v() {
        V::Object(o) if realm.host_data::<BlobData>(o).is_some() => {
            let blob = blob_data(realm, &v)?;
            (blob.bytes.clone(), blob.mime.clone())
        }
        // MediaSource and other objects: an opaque URL.
        V::Object(_) => (Vec::new(), String::new()),
        _ => return Err(realm.throw_type_error("Failed to execute 'createObjectURL' on 'URL': Overload resolution failed.")),
    };
    let uuid = crate::webcrypto::random_uuid(realm)?;
    let (origin, identity) = with_env(|env| (env.security_origin(), env.origin_identity()));
    let url = format!("blob:{origin}/{uuid}");
    state().borrow_mut().blob_urls.insert(url.clone(), (bytes, ty, identity));
    Ok(Value::str(&url))
}

fn url_revoke_object_url(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let url = arg_str(realm, args, 0)?;
    state().borrow_mut().blob_urls.remove(&url);
    Ok(Value::Undefined)
}

/// The response for a `blob:` URL from the object URL store, for a
/// requester of the creator's origin.
pub(crate) fn blob_url_response(url: &str) -> Option<rabbithole_net::Response> {
    let requester = with_env(|env| env.origin_identity());
    blob_entry(url, &requester)
}

/// [`blob_url_response`] for a requester of origin `requester`.
pub(crate) fn blob_entry(url: &str, requester: &str) -> Option<rabbithole_net::Response> {
    let key = url.split('#').next().unwrap_or(url);
    let (bytes, ty) = state().borrow().blob_urls.get(key).filter(|entry| entry.2 == requester).map(|entry| (entry.0.clone(), entry.1.clone()))?;
    let ty = rabbithole_net::mime::from_content_type_headers(std::iter::once(ty.as_str()));
    let u = Url::parse_absolute(url).or_else(|| Url::parse_absolute("about:blank"))?;
    let (content_type, charset) = rabbithole_net::parse_content_type(&ty);
    Some(rabbithole_net::Response {
        from: None,
        url: u,
        opaque: false,
        status: 200,
        content_type,
        charset,
        headers: vec![("content-type".into(), ty), ("content-length".into(), bytes.len().to_string())],
        body: bytes,
        status_text: None,
    })
}

fn blob_url_request<T: AsRef<[u8]>>(url: &str, method: &str, headers: &[(String, T)]) -> Result<rabbithole_net::Response, String> {
    if method != "GET" {
        return Err("Only GET can read a blob URL".into());
    }
    let mut response = blob_url_response(url).ok_or("Unknown blob URL")?;
    let mut ranges = headers.iter().filter(|(name, _)| name.eq_ignore_ascii_case("range"));
    let Some((_, value)) = ranges.next() else { return Ok(response) };
    if ranges.next().is_some() {
        return Err("A blob URL accepts only one byte range".into());
    }
    let length = response.body.len();
    let value = std::str::from_utf8(value.as_ref()).map_err(|_| "Invalid blob byte range")?;
    let (start, end) = parse_blob_byte_range(value, length).ok_or("Invalid blob byte range")?;
    let range_length = end - start + 1;
    response.body.copy_within(start..=end, 0);
    response.body.truncate(range_length);
    response.status = 206;
    response.headers.retain(|(name, _)| name != "content-length");
    response.headers.push(("content-length".into(), range_length.to_string()));
    response.headers.push(("content-range".into(), format!("bytes {start}-{end}/{length}")));
    Ok(response)
}

fn parse_blob_byte_range(value: &str, length: usize) -> Option<(usize, usize)> {
    let (unit, numbers) = value.split_once('=')?;
    if length == 0 || unit.trim_matches([' ', '\t']) != "bytes" {
        return None;
    }
    let (first, last) = numbers.split_once('-')?;
    let position = |value: &str| -> Option<Option<usize>> {
        let value = value.trim_matches([' ', '\t']);
        if value.is_empty() {
            return Some(None);
        }
        value.bytes().try_fold(0usize, |number, digit| {
            digit.is_ascii_digit().then(|| number.saturating_mul(10).saturating_add(usize::from(digit - b'0')))
        }).map(Some)
    };
    let final_index = length - 1;
    match (position(first)?, position(last)?) {
        (Some(start), end) => {
            let end = end.unwrap_or(final_index).min(final_index);
            (start <= end).then_some((start, end))
        }
        (None, Some(suffix)) if suffix != 0 => Some((length.saturating_sub(suffix), final_index)),
        _ => None,
    }
}

// -------------------------------------------------------- TextEncoder/Decoder

fn text_encoder_ctor(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let p = realm.proto_from_new_target(proto("TextEncoder"));
    let o = realm.new_object_with_proto(Some(p));
    realm.set_host_data(o, Box::new(TextEncoderData), rabbithole_js::Holds::Nothing);
    realm.set_class_name(o, "TextEncoder");
    Ok(Value::Object(o))
}

pub(crate) struct TextEncoderData;

fn text_encoder_check(realm: &mut Realm, this: &Value) -> JsResult<()> {
    match this.v() {
        V::Object(o) if realm.host_data::<TextEncoderData>(o).is_some() => Ok(()),
        _ => Err(realm.throw_type_error("Illegal invocation")),
    }
}

fn text_encoder_encoding(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    text_encoder_check(realm, &this)?;
    Ok(Value::str("utf-8"))
}

fn new_uint8_array(realm: &mut Realm, bytes: Vec<u8>) -> JsResult<Value> {
    let ctor = realm.get_str(Value::Object(realm.global()), "Uint8Array")?;
    let ab = make_array_buffer(realm, bytes);
    realm.construct(ctor, &[ab], Value::Undefined)
}

fn text_encoder_encode(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    text_encoder_check(realm, &this)?;
    let s = match args.first().map(|v| v.v()) {
        None | Some(V::Undefined) => String::new(),
        Some(_) => arg_str(realm, args, 0)?,
    };
    new_uint8_array(realm, s.into_bytes())
}

fn text_encoder_encode_into(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    text_encoder_check(realm, &this)?;
    let s = arg_str(realm, args, 0)?;
    let dest = arg(args, 1);
    let target = match dest.v() {
        V::Object(o) => match &realm.obj(o).kind {
            rabbithole_js::ObjectKind::TypedArray(t) if t.kind == rabbithole_js::heap::TypedArrayKind::Uint8 => Some((t.buffer, t.byte_offset, rabbithole_js::builtins::typed_array::typed_array_length(realm, t))),
            _ => None,
        },
        _ => None,
    };
    let Some((buffer, offset, len)) = target else {
        return Err(realm.throw_type_error("Failed to execute 'encodeInto' on 'TextEncoder': parameter 2 is not of type 'Uint8Array'."));
    };
    let (mut read, mut written) = (0usize, 0usize);
    if let rabbithole_js::ObjectKind::ArrayBuffer(b) = &realm.obj(buffer).kind {
        let mut b = b.bytes.borrow_mut();
        let avail = len.min(b.len().saturating_sub(offset));
        let mut buf = [0u8; 4];
        for c in s.chars() {
            let enc = c.encode_utf8(&mut buf);
            if written + enc.len() > avail {
                break;
            }
            b[offset + written..offset + written + enc.len()].copy_from_slice(enc.as_bytes());
            written += enc.len();
            read += c.len_utf16();
        }
    }
    let o = realm.new_object();
    realm.set_str(Value::Object(o), "read", Value::Number(read as f64))?;
    realm.set_str(Value::Object(o), "written", Value::Number(written as f64))?;
    Ok(Value::Object(o))
}

pub(crate) struct TextDecoderData {
    enc: rabbithole_net::encoding::Encoding,
    decoder: rabbithole_net::encoding::Decoder,
    fatal: bool,
    ignore_bom: bool,
    bom_seen: bool,
    do_not_flush: bool,
}

fn text_decoder_ctor(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    if realm.new_target().is_undefined() {
        return Err(realm.throw_type_error("TextDecoder requires new"));
    }
    let label = match args.first().map(|v| v.v()) {
        None | Some(V::Undefined) => "utf-8".to_string(),
        Some(_) => arg_str(realm, args, 0)?,
    };
    let opts = arg(args, 1);
    if !matches!(opts.v(), V::Undefined | V::Null | V::Object(_)) {
        return Err(realm.throw_type_error("Failed to construct 'TextDecoder': The provided value is not of type 'TextDecoderOptions'."));
    }
    let fatal = dict_bool(realm, &opts, "fatal")?.unwrap_or(false);
    let ignore_bom = dict_bool(realm, &opts, "ignoreBOM")?.unwrap_or(false);
    let enc = match rabbithole_net::encoding::Encoding::for_label(&label) {
        Some(e) if e != rabbithole_net::encoding::Encoding::REPLACEMENT => e,
        _ => return Err(realm.throw_range_error(&format!("Failed to construct 'TextDecoder': The encoding label provided ('{label}') is invalid."))),
    };
    let p = realm.proto_from_new_target(proto("TextDecoder"));
    let o = realm.new_object_with_proto(Some(p));
    realm.set_host_data(o, Box::new(TextDecoderData { enc, decoder: enc.new_decoder(), fatal, ignore_bom, bom_seen: false, do_not_flush: false }), rabbithole_js::Holds::Nothing);
    realm.set_class_name(o, "TextDecoder");
    Ok(Value::Object(o))
}

fn text_decoder_field(realm: &mut Realm, this: &Value, f: fn(&TextDecoderData) -> Value) -> JsResult<Value> {
    match this.v() {
        V::Object(o) => match realm.host_data::<TextDecoderData>(o) {
            Some(d) => Ok(f(d)),
            None => Err(realm.throw_type_error("Illegal invocation")),
        },
        _ => Err(realm.throw_type_error("Illegal invocation")),
    }
}

fn text_decoder_encoding(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    text_decoder_field(realm, &this, |d| Value::str(&d.enc.name().to_ascii_lowercase()))
}

fn text_decoder_fatal(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    text_decoder_field(realm, &this, |d| Value::Bool(d.fatal))
}

fn text_decoder_ignore_bom(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    text_decoder_field(realm, &this, |d| Value::Bool(d.ignore_bom))
}

/// Bytes of an `AllowSharedBufferSource` (copied).
pub(crate) fn buffer_source_bytes(realm: &mut Realm, v: &Value, what: &str) -> JsResult<Vec<u8>> {
    let V::Object(o) = v.v() else {
        return Err(realm.throw_type_error(&format!("{what}: The provided value is not of type '(ArrayBuffer or ArrayBufferView)'.")));
    };
    let view = match &realm.obj(o).kind {
        rabbithole_js::ObjectKind::ArrayBuffer(buf) => return Ok(buf.bytes.borrow().clone()),
        rabbithole_js::ObjectKind::TypedArray(t) | rabbithole_js::ObjectKind::DataView(t) => Some((t.buffer, t.byte_offset, rabbithole_js::builtins::typed_array::typed_array_length(realm, t) * t.kind.element_size())),
        _ => None,
    };
    let Some((buffer, start, len)) = view else {
        return Err(realm.throw_type_error(&format!("{what}: The provided value is not of type '(ArrayBuffer or ArrayBufferView)'.")));
    };
    if let rabbithole_js::ObjectKind::ArrayBuffer(b) = &realm.obj(buffer).kind {
        let b = b.bytes.borrow();
        let s = start.min(b.len());
        let e = (start + len).min(b.len());
        return Ok(b[s..e].to_vec());
    }
    Ok(Vec::new())
}

fn text_decoder_decode(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let V::Object(o) = this.v() else { return Err(realm.throw_type_error("Illegal invocation")) };
    if realm.host_data::<TextDecoderData>(o).is_none() {
        return Err(realm.throw_type_error("Illegal invocation"));
    }
    let input = arg(args, 0);
    let bytes = if input.is_undefined() { Vec::new() } else { buffer_source_bytes(realm, &input, "Failed to execute 'decode' on 'TextDecoder'")? };
    let opts = arg(args, 1);
    let stream = dict_bool(realm, &opts, "stream")?.unwrap_or(false);
    let d = realm.host_data_mut::<TextDecoderData>(o).expect("decoder data");
    if !d.do_not_flush {
        d.decoder = d.enc.new_decoder();
        d.bom_seen = false;
    }
    d.do_not_flush = stream;
    let mut out = String::new();
    let fatal = d.fatal;
    let res = d.decoder.decode(&bytes, !stream, fatal, &mut out);
    if res.is_err() {
        d.decoder = d.enc.new_decoder();
        d.do_not_flush = false;
        d.bom_seen = false;
        return Err(realm.throw_type_error("Failed to execute 'decode' on 'TextDecoder': The encoded data was not valid."));
    }
    let unicode = matches!(d.enc.name(), "UTF-8" | "UTF-16BE" | "UTF-16LE");
    if unicode && !d.ignore_bom && !d.bom_seen && !out.is_empty() {
        d.bom_seen = true;
        if out.starts_with('\u{feff}') {
            out.remove(0);
        }
    }
    Ok(Value::str(&out))
}

/// Infra "forgiving-base64 decode": ASCII whitespace is ignored, one or
/// two '=' may pad a multiple-of-4 input, and anything else outside the
/// standard alphabet (including URL-safe '-' / '_' and '=' elsewhere) or a
/// length of 4n+1 is a failure.
pub(crate) fn forgiving_base64_decode(input: &str) -> Option<Vec<u8>> {
    let mut data: Vec<u8> = Vec::with_capacity(input.len());
    for c in input.chars() {
        match c {
            '\t' | '\n' | '\x0c' | '\r' | ' ' => {}
            c if c.is_ascii() => data.push(c as u8),
            _ => return None,
        }
    }
    if data.len() % 4 == 0 {
        for _ in 0..2 {
            if data.last() == Some(&b'=') {
                data.pop();
            }
        }
    }
    if data.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(data.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in data {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

fn atob(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let s = arg_str(realm, args, 0)?;
    match forgiving_base64_decode(&s) {
        Some(bytes) => Ok(Value::str(&bytes.iter().map(|b| *b as char).collect::<String>())),
        None => Err(crate::misc::dom_exception(realm, "InvalidCharacterError", "The string to be decoded is not correctly encoded.")),
    }
}

pub(crate) fn base64_encode(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len() * 4 / 3 + 4);
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

fn btoa(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let s = arg_str(realm, args, 0)?;
    let mut bytes = Vec::with_capacity(s.len());
    for c in s.chars() {
        if (c as u32) > 255 {
            return Err(crate::misc::dom_exception(realm, "InvalidCharacterError", "The string to be encoded contains characters outside of the Latin1 range."));
        }
        bytes.push(c as u8);
    }
    Ok(Value::str(&base64_encode(&bytes)))
}

// --------------------------------------------------------- XMLHttpRequest

pub(crate) struct XhrData {
    pub method: String,
    pub url: String,
    pub is_async: bool,
    pub headers: Vec<(String, String)>,
    pub response_headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub status: u16,
    pub status_text: String,
    pub response_url: String,
    pub ready_state: u8,
    pub sent: bool,
    /// Size of the request body of an asynchronous send whose upload has not
    /// completed yet (the upload events still owed).
    upload_total: Option<u64>,
    window_realm: Option<u16>,
    generation: u64,
    sent_at: std::time::Instant,
    timeout: u32,
    with_credentials: bool,
    response_type: String,
    override_mime: Option<String>,
}

fn xhr_of(realm: &mut Realm, this: &Value) -> JsResult<ObjectId> {
    match this.v() {
        V::Object(o) if realm.host_data::<XhrData>(o).is_some() => Ok(o),
        _ => Err(realm.throw_type_error("Illegal invocation")),
    }
}

fn xhr_ctor(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    if realm.new_target().is_undefined() {
        return realm.type_error("XMLHttpRequest requires new");
    }
    let p = realm.proto_from_new_target(proto("XMLHttpRequest"));
    let o = realm.new_object_with_proto(Some(p));
    let window_realm = state().borrow().worker_info.is_none().then_some(realm.current_realm);
    realm.set_host_data(
        o,
        Box::new(XhrData {
            method: "GET".into(),
            url: String::new(),
            is_async: true,
            headers: Vec::new(),
            response_headers: Vec::new(),
            body: Vec::new(),
            status: 0,
            status_text: String::new(),
            response_url: String::new(),
            ready_state: 0,
            sent: false,
            upload_total: None,
            window_realm,
            generation: 0,
            sent_at: std::time::Instant::now(),
            timeout: 0,
            with_credentials: false,
            response_type: String::new(),
            override_mime: None,
        }),
        rabbithole_js::Holds::Nothing,
    );
    realm.set_class_name(o, "XMLHttpRequest");
    let upload = realm.new_object_with_proto(Some(proto("XMLHttpRequestUpload")));
    set_slot(realm, o, "upload", Value::Object(upload));
    Ok(Value::Object(o))
}

fn byte_string(realm: &mut Realm, args: &[Value], index: usize) -> JsResult<String> {
    let Some(value) = args.get(index) else {
        return Err(realm.throw_type_error("Missing required argument"));
    };
    to_byte_string(realm, value.clone())
}

fn to_byte_string(realm: &mut Realm, value: Value) -> JsResult<String> {
    let text = realm.to_rust_string(value)?;
    if text.chars().any(|c| c > '\u{ff}') {
        return Err(realm.throw_type_error("Cannot convert value to ByteString"));
    }
    Ok(text)
}

fn forbidden_method(method: &str) -> bool {
    ["CONNECT", "TRACE", "TRACK"].iter().any(|m| method.eq_ignore_ascii_case(m))
}

fn xhr_open(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let o = xhr_of(realm, &this)?;
    if args.len() < 2 { return Err(realm.throw_type_error("open requires a method and URL")); }
    let method = byte_string(realm, args, 0)?;
    let url = arg_str(realm, args, 1)?;
    let window_realm = realm.host_data::<XhrData>(o).unwrap().window_realm;
    if window_realm.is_some_and(|owner| !crate::agent::realm_fully_active(realm, owner)) {
        return Err(crate::misc::dom_exception(realm, "InvalidStateError", "The XMLHttpRequest document is no longer fully active"));
    }
    if !rabbithole_net::mime::is_http_token(&method) {
        return Err(crate::misc::dom_exception(realm, "SyntaxError", "Invalid HTTP method"));
    }
    if forbidden_method(&method) {
        return Err(crate::misc::dom_exception(realm, "SecurityError", "Forbidden HTTP method"));
    }
    let method = normalize_http_method(&method);
    let mut parsed = match resolve_url(&url) {
        Some(u) => u,
        None => return Err(crate::misc::dom_exception(realm, "SyntaxError", &format!("Failed to execute 'open' on 'XMLHttpRequest': Invalid URL '{url}'"))),
    };
    let is_async = args.get(2).map(|v| realm.to_boolean(v)).unwrap_or(true);
    // The user and password arguments replace those of the URL.
    for (index, is_user) in [(3, true), (4, false)] {
        if let Some(value) = args.get(index).filter(|v| !v.is_nullish()) {
            let text = realm.to_rust_string(value.clone())?;
            if parsed.is_http() {
                if is_user { parsed.set_username(&text) } else { parsed.set_password(&text) }
            }
        }
    }
    let url = parsed.to_string();
    let window = state().borrow().worker_info.is_none();
    let changed = {
        let d = realm.host_data_mut::<XhrData>(o).unwrap();
        if !is_async && window && (d.timeout != 0 || !d.response_type.is_empty()) {
            return Err(crate::misc::dom_exception(realm, "InvalidAccessError", "Synchronous XMLHttpRequest cannot set a timeout or response type in a window"));
        }
        let changed = d.ready_state != 1;
        d.generation = d.generation.wrapping_add(1);
        d.method = method;
        d.url = url;
        d.is_async = is_async;
        d.headers.clear();
        d.sent = false;
        d.upload_total = None;
        d.ready_state = 1;
        changed
    };
    xhr_forget_pending(realm, o);
    xhr_clear_response(realm, o);
    if changed {
        fire_xhr_event(realm, o, "readystatechange");
    }
    Ok(Value::Undefined)
}

fn xhr_set_request_header(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let o = xhr_of(realm, &this)?;
    // The name keeps its case on the wire (lookups ignore case).
    let name = byte_string(realm, args, 0)?;
    let value = byte_string(realm, args, 1)?;
    let value = value.trim_matches([' ', '\t', '\r', '\n']);
    let d = realm.host_data_mut::<XhrData>(o).unwrap();
    if d.ready_state != 1 || d.sent {
        return Err(crate::misc::dom_exception(realm, "InvalidStateError", "Request headers require an open, unsent request"));
    }
    if !rabbithole_net::mime::is_http_token(&name) || value.contains(['\0', '\r', '\n']) {
        return Err(crate::misc::dom_exception(realm, "SyntaxError", "Invalid HTTP header"));
    }
    if forbidden_request_header(&name.to_ascii_lowercase(), value) {
        return Ok(Value::Undefined);
    }
    if let Some((_, current)) = d.headers.iter_mut().find(|(key, _)| key.eq_ignore_ascii_case(&name)) {
        current.push_str(", ");
        current.push_str(value);
    } else {
        d.headers.push((name, value.to_string()));
    }
    Ok(Value::Undefined)
}

fn fire_xhr_event(realm: &mut Realm, o: ObjectId, ty: &str) {
    crate::events::dispatch(realm, TargetKey::Object(o), ty, crate::EventInit::simple(false, false), true);
}

fn fire_xhr_progress(realm: &mut Realm, target: ObjectId, ty: &str, loaded: usize, total: Option<u64>) {
    let event = crate::events::create_event(realm, "ProgressEvent", ty, &crate::EventInit::simple(false, false), true);
    realm.define_property(event, "lengthComputable", Value::Bool(total.is_some()), ACC);
    realm.define_property(event, "loaded", Value::Number(loaded as f64), ACC);
    realm.define_property(event, "total", Value::Number(total.unwrap_or(0) as f64), ACC);
    crate::events::dispatch_object(realm, TargetKey::Object(target), event, None);
}

fn xhr_generation(realm: &Realm, o: ObjectId, generation: u64) -> bool {
    realm.host_data::<XhrData>(o).is_some_and(|xhr| xhr.generation == generation)
}

fn xhr_forget_pending(realm: &mut Realm, o: ObjectId) {
    let removed = {
        let st = state();
        let mut st = st.borrow_mut();
        let before = st.pending_fetches.len();
        st.pending_fetches.retain(|pending| !matches!(&pending.sink, FetchSink::Xhr(id, _) if *id == o));
        before - st.pending_fetches.len()
    };
    for _ in 0..removed {
        crate::host::unroot_value(realm, &Value::Object(o));
    }
}

fn xhr_clear_response(realm: &mut Realm, o: ObjectId) {
    let xhr = realm.host_data_mut::<XhrData>(o).unwrap();
    xhr.status = 0;
    xhr.status_text.clear();
    xhr.response_headers.clear();
    xhr.response_url.clear();
    xhr.body.clear();
    set_hidden(realm, o, "__responseDocument", Value::Undefined);
    set_hidden(realm, o, "__xhrResponse", Value::Undefined);
}

fn xhr_end(realm: &mut Realm, o: ObjectId, generation: u64, event: &str, loaded: usize, total: Option<u64>) {
    let xhr = realm.host_data_mut::<XhrData>(o).unwrap();
    xhr.ready_state = 4;
    xhr.sent = false;
    // An upload that never completed ends with the request's own outcome.
    let unfinished_upload = xhr.upload_total.take().filter(|_| event != "load");
    fire_xhr_event(realm, o, "readystatechange");
    if unfinished_upload.is_some() {
        if xhr_generation(realm, o, generation) {
            let upload = realm.obj(o).props.get(&slot_key("upload")).and_then(|property| property.value.as_object());
            if let Some(upload) = upload {
                realm.native_root(Value::Object(upload));
                fire_xhr_progress(realm, upload, event, 0, None);
                if xhr_generation(realm, o, generation) {
                    fire_xhr_progress(realm, upload, "loadend", 0, None);
                }
            }
        }
    }
    if xhr_generation(realm, o, generation) {
        fire_xhr_progress(realm, o, event, loaded, total);
    }
    if xhr_generation(realm, o, generation) {
        fire_xhr_progress(realm, o, "loadend", loaded, total);
    }
}

fn xhr_complete(realm: &mut Realm, o: ObjectId, generation: u64, result: Result<rabbithole_net::Response, String>, failure: &str) {
    if !xhr_generation(realm, o, generation) || !realm.host_data::<XhrData>(o).unwrap().sent {
        return;
    }
    let Ok(mut response) = result else {
        xhr_clear_response(realm, o);
        xhr_end(realm, o, generation, failure, 0, None);
        return;
    };
    let xhr = realm.host_data_mut::<XhrData>(o).unwrap();
    let is_async = xhr.is_async;
    let total = response.header("content-length").and_then(|length| length.parse::<u64>().ok()).filter(|length| *length != 0);
    xhr.status = response.status;
    xhr.status_text = response.status_text.clone().unwrap_or_else(|| status_text(response.status).to_string());
    response.url.fragment = None;
    xhr.response_url = response.url.to_string();
    response.headers.retain(|(name, _)| !is_response_cookie(name));
    xhr.response_headers = response.headers;
    if xhr.method == "HEAD" {
        response.body.clear();
    }
    if is_async {
        if let Some(upload_total) = xhr.upload_total.take() {
            let upload = realm.obj(o).props.get(&slot_key("upload")).and_then(|property| property.value.as_object());
            if let Some(upload) = upload {
                realm.native_root(Value::Object(upload));
                for event in ["progress", "load", "loadend"] {
                    fire_xhr_progress(realm, upload, event, upload_total as usize, Some(upload_total));
                    if !xhr_generation(realm, o, generation) {
                        return;
                    }
                }
            }
        }
        let xhr = realm.host_data_mut::<XhrData>(o).unwrap();
        xhr.ready_state = 2;
        fire_xhr_event(realm, o, "readystatechange");
        if !xhr_generation(realm, o, generation) {
            return;
        }
    }
    let loaded = response.body.len();
    let xhr = realm.host_data_mut::<XhrData>(o).unwrap();
    xhr.body = response.body;
    if is_async && loaded != 0 {
        xhr.ready_state = 3;
        fire_xhr_event(realm, o, "readystatechange");
        if !xhr_generation(realm, o, generation) {
            return;
        }
        fire_xhr_progress(realm, o, "progress", loaded, total);
        if !xhr_generation(realm, o, generation) {
            return;
        }
    }
    xhr_end(realm, o, generation, "load", loaded, total);
}

fn xhr_request(realm: &Realm, o: ObjectId, body: Option<&[u8]>) -> Result<Request, String> {
    let xhr = realm.host_data::<XhrData>(o).unwrap();
    let mut request = build_request(&xhr.url, &xhr.method, byte_string_headers(xhr.headers.clone())?, body)?;
    if xhr.with_credentials {
        request.credentials = rabbithole_net::CredentialsMode::Include;
    }
    Ok(request)
}

fn xhr_perform(request: Request) -> Result<rabbithole_net::Response, String> {
    if request.url.scheme == "blob" {
        return blob_url_request(&request.url.to_string(), &request.method, &request.headers);
    }
    if let Some(result) = crate::service_worker::intercept_blocking(&request) { return result.and_then(FetchReply::into_buffered); }
    with_env(|env| env.fetch(request))
}

struct XhrFallback {
    request: Result<Request, String>,
    generation: u64,
}

fn xhr_deliver(realm: &mut Realm, _: Value, _: &[Value]) -> JsResult<Value> {
    let Some(task) = native_data::<XhrFallback>(realm) else { return Ok(Value::Undefined) };
    let Some(target) = native_captures(realm).first().and_then(Value::as_object) else { return Ok(Value::Undefined) };
    if xhr_generation(realm, target, task.generation) {
        let response = task.request.clone().and_then(xhr_perform);
        xhr_complete(realm, target, task.generation, response, "error");
    }
    Ok(Value::Undefined)
}

fn xhr_send(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let o = xhr_of(realm, &this)?;
    let value = arg(args, 0);
    let document = crate::host::node_of(realm, &value).filter(|n| crate::node::node_type(*n) == crate::node::DOCUMENT_NODE);
    let (mut body, mut ct) = if value.is_nullish() {
        (None, None)
    } else if let Some(doc) = document {
        // XHR: a Document is serialized without requiring well-formedness
        // (HTML serialization for HTML documents) and sent as UTF-8.
        let html = with_doc(doc.doc, |d| d.is_html);
        let markup = if html { crate::serialization::fragment(realm, doc, false, None) } else { crate::serialization::xml(realm, doc, false) };
        let markup = markup.unwrap_or_default();
        (Some(markup.into_bytes()), Some(if html { "text/html;charset=UTF-8" } else { "application/xml;charset=UTF-8" }.to_string()))
    } else {
        let (bytes, ct) = body_bytes_from_value(realm, &value)?;
        (Some(bytes), ct)
    };
    let utf8_body = document.is_some() || value.is_string();
    let started = std::time::Instant::now();
    // Upload events fire only when the upload object has listeners at send().
    let upload_listened = realm.obj(o).props.get(&slot_key("upload")).and_then(|property| property.value.as_object()).is_some_and(crate::events::has_any_listener);
    let (is_async, generation) = {
        let d = realm.host_data_mut::<XhrData>(o).unwrap();
        if d.ready_state != 1 || d.sent {
            return Err(crate::misc::dom_exception(realm, "InvalidStateError", "The object's state must be OPENED."));
        }
        if matches!(d.method.as_str(), "GET" | "HEAD") {
            body = None;
            ct = None;
        }
        if let Some(ct) = ct {
            match d.headers.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
                // An author type of a text body names UTF-8 as its charset.
                Some((_, author)) if utf8_body => {
                    if let Some(fixed) = rabbithole_net::mime::with_utf8_charset(author) { *author = fixed; }
                }
                Some(_) => {}
                None => d.headers.push(("content-type".into(), ct)),
            }
        }
        d.sent = true;
        d.upload_total = body.as_ref().filter(|_| d.is_async && upload_listened).map(|b| b.len() as u64);
        d.sent_at = started;
        (d.is_async, d.generation)
    };
    let mut request = xhr_request(realm, o, body.as_deref());
    if let Ok(r) = &request {
        let url = r.url.clone();
        if crate::csp::blocks(realm, "connect-src", &url, None, None) {
            request = Err(format!("Refused to connect to '{url}' because it violates the Content Security Policy"));
        }
    }
    if is_async {
        fire_xhr_progress(realm, o, "loadstart", 0, None);
        if !xhr_generation(realm, o, generation) {
            return Ok(Value::Undefined);
        }
        if let Some(total) = realm.host_data::<XhrData>(o).and_then(|d| d.upload_total) {
            let upload = realm.obj(o).props.get(&slot_key("upload")).and_then(|property| property.value.as_object());
            if let Some(upload) = upload {
                realm.native_root(Value::Object(upload));
                fire_xhr_progress(realm, upload, "loadstart", 0, Some(total));
                if !xhr_generation(realm, o, generation) {
                    return Ok(Value::Undefined);
                }
            }
        }
        if let Ok(request) = &request {
            let token = rabbithole_net::CancelToken::new();
            let mut request = request.clone();
            request.cancel = Some(token.clone());
            let mut xhr_guard = None;
            if let Some((check, g)) = fetch_redirect_check("connect-src") {
                request.redirect_check = Some(check);
                xhr_guard = Some((g, request.url.clone(), "connect-src"));
            }
            let request = &request;
            let (background, cancellation) = match crate::service_worker::intercept_fetch(request) {
                Some((rx, cancellation)) => (Some(FetchReceiver::Worker(rx)), Some(cancellation)),
                None => (with_env(|env| {
                    env.fetch_background_xhr(request.clone()).map(FetchReceiver::Xhr)
                        .or_else(|| env.fetch_background(request.clone()).map(FetchReceiver::Network))
                }), None),
            };
            if let Some(rx) = background {
                crate::host::root_value(realm, &Value::Object(o));
                state().borrow_mut().pending_fetches.push(PendingFetch { rx, sink: FetchSink::Xhr(o, generation), promise: None, cancellation, keepalive: None, integrity: String::new(), csp_guard: xhr_guard, abort: AbortOnDrop(Some(token)), survives_unload: false });
                return Ok(Value::Undefined);
            }
        }
        let task = std::rc::Rc::new(XhrFallback { request, generation });
        let callback = realm.new_native_function_full("xhrDeliver", 0, xhr_deliver, Some(task), vec![Value::Object(o)], false);
        crate::window::add_timer(realm, Value::Object(callback), 0.0, Vec::new(), false);
        return Ok(Value::Undefined);
    }
    let mut sync_guard = None;
    let request = request.map(|mut request| {
        if let Some((check, g)) = fetch_redirect_check("connect-src") {
            request.redirect_check = Some(check);
            sync_guard = Some((g, request.url.clone()));
        }
        request
    });
    let response = request.and_then(xhr_perform);
    if let Some((guard, requested)) = sync_guard {
        for target in guard.take() {
            crate::csp::blocks(realm, "connect-src", &target, Some(&requested), None);
        }
    }
    let failed = response.is_err();
    xhr_complete(realm, o, generation, response, "error");
    if failed {
        return Err(crate::misc::dom_exception(realm, "NetworkError", "XMLHttpRequest did not receive a response"));
    }
    Ok(Value::Undefined)
}

fn xhr_abort(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let o = xhr_of(realm, &this)?;
    let (active, generation, was_done) = {
        let d = realm.host_data_mut::<XhrData>(o).unwrap();
        let active = d.sent && matches!(d.ready_state, 1..=3);
        let done = d.ready_state == 4;
        if active || done {
            d.generation = d.generation.wrapping_add(1);
        }
        (active, d.generation, done)
    };
    xhr_forget_pending(realm, o);
    if active || was_done {
        xhr_clear_response(realm, o);
    }
    if active {
        xhr_end(realm, o, generation, "abort", 0, None);
    }
    if (active || was_done) && xhr_generation(realm, o, generation) {
        realm.host_data_mut::<XhrData>(o).unwrap().ready_state = 0;
    }
    Ok(Value::Undefined)
}

fn xhr_get_response_header(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let o = xhr_of(realm, &this)?;
    let k = byte_string(realm, args, 0)?.to_ascii_lowercase();
    let vals: Vec<String> = realm.host_data::<XhrData>(o).unwrap().response_headers.iter().filter(|(kk, _)| *kk == k).map(|(_, v)| v.clone()).collect();
    Ok(if vals.is_empty() { Value::Null } else { Value::str(&vals.join(", ")) })
}

fn xhr_get_all_response_headers(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let o = xhr_of(realm, &this)?;
    let list = &realm.host_data::<XhrData>(o).unwrap().response_headers;
    let s: String = combined_headers(list).into_iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect();
    Ok(Value::str(&s))
}

fn xhr_override_mime(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let o = xhr_of(realm, &this)?;
    let mime = arg_str(realm, args, 0)?;
    let xhr = realm.host_data_mut::<XhrData>(o).unwrap();
    if xhr.ready_state >= 3 {
        return Err(crate::misc::dom_exception(realm, "InvalidStateError", "The response body is already loading"));
    }
    xhr.override_mime = Some(rabbithole_net::mime::parse_and_serialize(&mime)
        .unwrap_or_else(|| "application/octet-stream".into()));
    Ok(Value::Undefined)
}

fn xhr_response_mime(xhr: &XhrData) -> String {
    let mime = rabbithole_net::mime::from_content_type_headers(xhr.response_headers.iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        .map(|(_, value)| value.as_str()));
    if mime.is_empty() { "text/xml".into() } else { mime }
}

fn xhr_final_mime(xhr: &XhrData) -> String {
    xhr.override_mime.clone().unwrap_or_else(|| xhr_response_mime(xhr))
}

fn xhr_final_charset(xhr: &XhrData) -> Option<String> {
    xhr.override_mime.as_deref().and_then(rabbithole_net::mime::charset)
        .or_else(|| rabbithole_net::mime::charset(&xhr_response_mime(xhr)))
}

fn xhr_xml_mime(essence: &str) -> bool {
    matches!(essence, "text/xml" | "application/xml") || essence.ends_with("+xml")
}

fn xhr_xml_encoding(bytes: &[u8]) -> Option<rabbithole_net::encoding::Encoding> {
    use rabbithole_net::encoding::Encoding;
    if bytes.starts_with(b"<\0?\0") {
        return Some(Encoding::UTF_16LE);
    }
    if bytes.starts_with(b"\0<\0?") {
        return Some(Encoding::UTF_16BE);
    }
    let declaration = bytes.strip_prefix(b"<?xml")?;
    if !declaration.first().is_some_and(|&byte| matches!(byte, b' ' | b'\t' | b'\r' | b'\n')) {
        return None;
    }
    let end = declaration.windows(2).position(|bytes| bytes == b"?>")?;
    let mut attributes = std::str::from_utf8(&declaration[..end]).ok()?.trim_ascii_start();
    while !attributes.is_empty() {
        let (name, value) = attributes.split_once('=')?;
        let value = value.trim_ascii_start();
        let quote = value.chars().next().filter(|&ch| matches!(ch, '\'' | '\"'))?;
        let (value, rest) = value[1..].split_once(quote)?;
        if name.trim_ascii_end() == "encoding" {
            return Encoding::for_label(value);
        }
        attributes = rest.trim_ascii_start();
    }
    None
}

fn xhr_text_encoding(xhr: &XhrData, sniff_xml: bool) -> rabbithole_net::encoding::Encoding {
    use rabbithole_net::encoding::Encoding;
    xhr_final_charset(xhr).as_deref().and_then(Encoding::for_label)
        .or_else(|| if sniff_xml { xhr_xml_encoding(&xhr.body) } else { None })
        .unwrap_or(Encoding::UTF_8)
}

/// The XHR response as a document (`responseXML`, `response` with
/// responseType "document"): XML MIME types parse as XML, HTML only for
/// responseType "document"; otherwise null. The same document is returned
/// on every access.
fn xhr_document(realm: &mut Realm, this: &Value, html_allowed: bool) -> JsResult<Value> {
    let o = xhr_of(realm, this)?;
    if state().borrow().worker_info.is_some() {
        return Ok(Value::Null);
    }
    let cached = get_hidden(realm, o, "__responseDocument");
    if cached.is_object() {
        return Ok(cached);
    }
    let xhr = realm.host_data::<XhrData>(o).unwrap();
    if xhr.ready_state != 4 || xhr.status == 0 || xhr.body.is_empty() {
        return Ok(Value::Null);
    }
    let mime = xhr_final_mime(xhr);
    let essence = mime.split(';').next().unwrap_or("");
    let mut doc = if xhr_xml_mime(essence) {
        let encoding = xhr_text_encoding(xhr, true);
        let text = rabbithole_net::encoding::decode_with_bom(&xhr.body, encoding);
        let Ok(doc) = rabbithole_html::xml::try_parse_xml(&text) else { return Ok(Value::Null) };
        doc
    } else if html_allowed && essence == "text/html" {
        let text = rabbithole_net::decode_text(&xhr.body, xhr_final_charset(xhr).as_deref());
        rabbithole_html::parse_with_options(&text, false, false)
    } else {
        return Ok(Value::Null);
    };
    doc.content_type = essence.to_owned();
    doc.url = Some(xhr.response_url.clone());
    let v = crate::document::new_aux_document_from(realm, doc);
    set_hidden(realm, o, "__responseDocument", v.clone());
    Ok(v)
}

macro_rules! xhr_getter {
    ($name:ident, $body:expr) => {
        fn $name(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
            let o = xhr_of(realm, &this)?;
            let d = realm.host_data::<XhrData>(o).unwrap();
            #[allow(clippy::redundant_closure_call)]
            Ok(($body)(d))
        }
    };
}
xhr_getter!(xhr_ready_state, |d: &XhrData| Value::Number(d.ready_state as f64));
xhr_getter!(xhr_status, |d: &XhrData| Value::Number(d.status as f64));
xhr_getter!(xhr_status_text, |d: &XhrData| Value::str(&d.status_text));
xhr_getter!(xhr_response_url, |d: &XhrData| Value::str(&d.response_url));
xhr_getter!(xhr_timeout, |d: &XhrData| Value::Number(d.timeout as f64));
xhr_getter!(xhr_with_credentials, |d: &XhrData| Value::Bool(d.with_credentials));
xhr_getter!(xhr_response_type, |d: &XhrData| Value::str(&d.response_type));

fn xhr_set_timeout(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let o = xhr_of(realm, &this)?;
    let timeout = realm.to_uint32(arg(args, 0))?;
    let window = state().borrow().worker_info.is_none();
    let xhr = realm.host_data_mut::<XhrData>(o).unwrap();
    if window && !xhr.is_async {
        return Err(crate::misc::dom_exception(realm, "InvalidAccessError", "Synchronous XMLHttpRequest cannot set a timeout in a window"));
    }
    xhr.timeout = timeout;
    Ok(Value::Undefined)
}

fn xhr_set_with_credentials(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let o = xhr_of(realm, &this)?;
    let value = realm.to_boolean(&arg(args, 0));
    let xhr = realm.host_data_mut::<XhrData>(o).unwrap();
    if xhr.ready_state > 1 || xhr.sent {
        return Err(crate::misc::dom_exception(realm, "InvalidStateError", "withCredentials requires an unsent XMLHttpRequest"));
    }
    xhr.with_credentials = value;
    Ok(Value::Undefined)
}

fn xhr_set_response_type(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let o = xhr_of(realm, &this)?;
    let response_type = arg_str(realm, args, 0)?;
    let window = state().borrow().worker_info.is_none();
    if !matches!(response_type.as_str(), "" | "text" | "arraybuffer" | "blob" | "document" | "json")
        || (!window && response_type == "document")
    {
        return Ok(Value::Undefined);
    }
    let xhr = realm.host_data_mut::<XhrData>(o).unwrap();
    if xhr.ready_state >= 3 {
        return Err(crate::misc::dom_exception(realm, "InvalidStateError", "The response body is already loading"));
    }
    if window && !xhr.is_async {
        return Err(crate::misc::dom_exception(realm, "InvalidAccessError", "Synchronous XMLHttpRequest cannot set a response type in a window"));
    }
    xhr.response_type = response_type;
    Ok(Value::Undefined)
}

fn xhr_response_text(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let o = xhr_of(realm, &this)?;
    let xhr = realm.host_data::<XhrData>(o).unwrap();
    if !matches!(xhr.response_type.as_str(), "" | "text") {
        return Err(crate::misc::dom_exception(realm, "InvalidStateError", "responseText requires a text response"));
    }
    if xhr.ready_state < 3 {
        return Ok(Value::str(""));
    }
    let mime = xhr_final_mime(xhr);
    let essence = mime.split(';').next().unwrap_or("");
    let encoding = xhr_text_encoding(xhr, xhr.response_type.is_empty() && xhr_xml_mime(essence));
    Ok(Value::str(&rabbithole_net::encoding::decode_with_bom(&xhr.body, encoding)))
}

fn xhr_response(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let o = xhr_of(realm, &this)?;
    let xhr = realm.host_data::<XhrData>(o).unwrap();
    let rt = xhr.response_type.clone();
    if matches!(rt.as_str(), "" | "text") {
        return xhr_response_text(realm, this, &[]);
    }
    if xhr.ready_state != 4 || xhr.status == 0 {
        return Ok(Value::Null);
    }
    let body = xhr.body.clone();
    let cached = get_hidden(realm, o, "__xhrResponse");
    if !cached.is_undefined() {
        return Ok(cached);
    }
    let value = match rt.as_str() {
        "json" => {
            let s = String::from_utf8_lossy(&body).into_owned();
            let json = realm.get_str(Value::Object(realm.global()), "JSON")?;
            let parse = realm.get_str(json.clone(), "parse")?;
            realm.call(parse, json, &[Value::str(&s)]).unwrap_or(Value::Null)
        }
        "arraybuffer" => make_array_buffer(realm, body),
        "blob" => {
            let mime = xhr_final_mime(xhr);
            make_blob(realm, body, &mime)
        }
        "document" => xhr_document(realm, &this, true)?,
        _ => Value::Null,
    };
    set_hidden(realm, o, "__xhrResponse", value.clone());
    Ok(value)
}

fn xhr_response_xml(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    xhr_of(realm, &this)?;
    let rt = realm.get_str(this.clone(), "responseType")?;
    let rt = realm.to_rust_string(rt)?;
    if !rt.is_empty() && rt != "document" {
        return Err(crate::misc::dom_exception(realm, "InvalidStateError", "Failed to read the 'responseXML' property from 'XMLHttpRequest': The value is only accessible if the object's 'responseType' is '' or 'document'."));
    }
    xhr_document(realm, &this, rt == "document")
}

// ---------------------------------------------------------------- install

pub(crate) fn install(realm: &mut Realm) {
    // URL
    let url = define_class(realm, "URL", None, url_ctor);
    for comp in ["href", "origin", "protocol", "username", "password", "host", "hostname", "port", "pathname", "search", "hash"] {
        let data: std::rc::Rc<dyn std::any::Any> = std::rc::Rc::new(comp.to_string());
        let g = realm.new_native_function_full(&format!("get {comp}"), 0, url_get, Some(data.clone()), vec![], false);
        let s = if comp == "origin" { None } else { Some(Value::Object(realm.new_native_function_full(&format!("set {comp}"), 1, url_set, Some(data), vec![], false))) };
        realm.define_accessor_values(url, comp, Some(Value::Object(g)), s, ACC);
    }
    realm.define_accessor(url, "searchParams", Some(url_search_params), None, ACC);
    realm.define_method(url, "toString", 0, url_to_string);
    realm.define_method(url, "toJSON", 0, url_to_string);
    let url_ctor_v = realm.obj(url).props.get(&PropertyKey::str("constructor")).map(|p| p.value.clone()).unwrap_or(Value::Undefined);
    if let V::Object(c) = url_ctor_v.v() {
        // constructor(USVString url, optional USVString base).
        realm.define_property(c, "length", Value::Number(1.0), rabbithole_js::CONFIGURABLE);
        realm.define_method(c, "canParse", 1, url_can_parse);
        realm.define_method(c, "parse", 1, url_parse_static);
        realm.define_method(c, "createObjectURL", 1, url_create_object_url);
        realm.define_method(c, "revokeObjectURL", 1, url_revoke_object_url);
    }
    let url_global = realm.get_str(Value::Object(realm.global()), "URL").unwrap_or(Value::Undefined);
    realm.define_global("webkitURL", url_global);
    // URLSearchParams
    let usp = define_class(realm, "URLSearchParams", None, params_ctor);
    realm.define_method(usp, "get", 1, params_get);
    realm.define_method(usp, "getAll", 1, params_get_all);
    realm.define_method(usp, "has", 1, params_has);
    realm.define_method(usp, "set", 2, params_set);
    realm.define_method(usp, "append", 2, params_append);
    realm.define_method(usp, "delete", 1, params_delete);
    realm.define_method(usp, "sort", 0, params_sort);
    realm.define_method(usp, "toString", 0, params_to_string);
    realm.define_method(usp, "forEach", 1, params_for_each);
    realm.define_method(usp, "entries", 0, params_entries);
    realm.define_method(usp, "keys", 0, params_keys);
    realm.define_method(usp, "values", 0, params_values);
    // @@iterator is the same function as entries (WebIDL pair iterator).
    let entries = realm.obj(usp).props.get(&PropertyKey::str("entries")).map(|p| p.value.clone()).unwrap_or(Value::Undefined);
    realm.define_property(usp, PropertyKey::Symbol(rabbithole_js::realm::SYM_ITERATOR), entries, rabbithole_js::CONFIGURABLE | rabbithole_js::WRITABLE);
    realm.define_accessor(usp, "size", Some(params_size), None, ACC);
    // Headers
    let h = define_class(realm, "Headers", None, headers_ctor);
    realm.define_method(h, "get", 1, headers_get);
    realm.define_method(h, "has", 1, headers_has);
    realm.define_method(h, "set", 2, headers_set);
    realm.define_method(h, "append", 2, headers_append);
    realm.define_method(h, "delete", 1, headers_delete);
    realm.define_method(h, "forEach", 1, headers_for_each);
    let entries = realm.define_method(h, "entries", 0, headers_entries);
    realm.define_method(h, "keys", 0, headers_keys);
    realm.define_method(h, "values", 0, headers_values);
    realm.define_method(h, "getSetCookie", 0, headers_get_set_cookie);
    realm.define_property(h, rabbithole_js::realm::SYM_ITERATOR, Value::Object(entries), HIDDEN);
    // Response / Request
    let resp = define_class(realm, "Response", None, response_ctor);
    for (name, f) in [("text", body_text as rabbithole_js::NativeFn), ("json", body_json), ("arrayBuffer", body_array_buffer), ("blob", body_blob), ("formData", body_form_data), ("bytes", body_array_buffer)] {
        realm.define_method(resp, name, 0, f);
    }
    realm.define_method(resp, "clone", 0, response_clone);
    for (name, getter) in [("type", response_type as rabbithole_js::NativeFn), ("url", response_url), ("redirected", response_redirected), ("status", response_status),
        ("ok", response_ok), ("statusText", response_status_text), ("headers", response_headers)] {
        realm.define_accessor(resp, name, Some(getter), None, ACC);
    }
    realm.define_property(resp, "body", Value::Null, HIDDEN);
    let resp_ctor = realm.obj(resp).props.get(&PropertyKey::str("constructor")).map(|p| p.value.clone()).unwrap_or(Value::Undefined);
    if let V::Object(c) = resp_ctor.v() {
        realm.define_method(c, "error", 0, response_error);
        realm.define_method(c, "json", 1, response_json_static);
        realm.define_method(c, "redirect", 1, response_redirect);
    }
    let req = define_class(realm, "Request", None, request_ctor);
    for (name, f) in [("text", body_text as rabbithole_js::NativeFn), ("json", body_json), ("arrayBuffer", body_array_buffer), ("blob", body_blob), ("formData", body_form_data), ("bytes", body_array_buffer)] {
        realm.define_method(req, name, 0, f);
    }
    realm.define_method(req, "clone", 0, request_clone);
    for (name, getter) in [("method", request_method as rabbithole_js::NativeFn), ("url", request_url), ("headers", get_request_headers), ("destination", request_destination),
        ("referrer", request_referrer), ("referrerPolicy", request_referrer_policy), ("mode", request_mode), ("credentials", request_credentials), ("cache", request_cache),
        ("redirect", request_redirect), ("integrity", request_integrity), ("keepalive", request_keepalive), ("signal", request_signal),
        ("targetAddressSpace", request_target_address_space)] {
        realm.define_accessor(req, name, Some(getter), None, ACC);
    }
    let g = realm.global();
    realm.define_method(g, "fetch", 1, fetch_fn);
    // FormData
    let fd = define_class(realm, "FormData", None, form_data_ctor);
    realm.define_method(fd, "append", 2, fd_append);
    realm.define_method(fd, "set", 2, fd_set);
    realm.define_method(fd, "get", 1, fd_get);
    realm.define_method(fd, "getAll", 1, fd_get_all);
    realm.define_method(fd, "has", 1, fd_has);
    realm.define_method(fd, "delete", 1, fd_delete);
    let entries = realm.define_method(fd, "entries", 0, fd_entries);
    realm.define_method(fd, "keys", 0, fd_keys);
    realm.define_method(fd, "values", 0, fd_values);
    realm.define_method(fd, "forEach", 1, fd_for_each);
    // @@iterator is the same function as entries (WebIDL pair iterator).
    realm.define_property(fd, rabbithole_js::realm::SYM_ITERATOR, Value::Object(entries), HIDDEN);
    // Blob / File
    let blob = define_class(realm, "Blob", None, blob_ctor);
    realm.define_accessor(blob, "size", Some(blob_size), None, ACC);
    realm.define_accessor(blob, "type", Some(blob_type), None, ACC);
    realm.define_method(blob, "text", 0, blob_text);
    realm.define_method(blob, "arrayBuffer", 0, blob_array_buffer);
    realm.define_method(blob, "slice", 0, blob_slice);
    realm.define_method(blob, "stream", 0, blob_text);
    let file = define_class(realm, "File", Some("Blob"), file_ctor);
    realm.define_accessor(file, "name", Some(file_name), None, ACC);
    realm.define_accessor(file, "lastModified", Some(file_last_modified), None, ACC);
    define_class(realm, "FileReader", Some("EventTarget"), file_reader_ctor);
    // TextEncoder / TextDecoder
    let te = define_class(realm, "TextEncoder", None, text_encoder_ctor);
    realm.define_accessor(te, "encoding", Some(text_encoder_encoding), None, ACC);
    realm.define_method(te, "encode", 0, text_encoder_encode);
    realm.define_method(te, "encodeInto", 2, text_encoder_encode_into);
    let td = define_class(realm, "TextDecoder", None, text_decoder_ctor);
    realm.define_accessor(td, "encoding", Some(text_decoder_encoding), None, ACC);
    realm.define_accessor(td, "fatal", Some(text_decoder_fatal), None, ACC);
    realm.define_accessor(td, "ignoreBOM", Some(text_decoder_ignore_bom), None, ACC);
    realm.define_method(td, "decode", 0, text_decoder_decode);
    realm.define_method(g, "atob", 1, atob);
    realm.define_method(g, "btoa", 1, btoa);
    // XMLHttpRequest
    let xhr = define_class(realm, "XMLHttpRequest", Some("EventTarget"), xhr_ctor);
    realm.define_method(xhr, "open", 2, xhr_open);
    realm.define_method(xhr, "send", 1, xhr_send);
    realm.define_method(xhr, "abort", 0, xhr_abort);
    realm.define_method(xhr, "setRequestHeader", 2, xhr_set_request_header);
    realm.define_method(xhr, "getResponseHeader", 1, xhr_get_response_header);
    realm.define_method(xhr, "getAllResponseHeaders", 0, xhr_get_all_response_headers);
    realm.define_method(xhr, "overrideMimeType", 1, xhr_override_mime);
    realm.define_accessor(xhr, "readyState", Some(xhr_ready_state), None, ACC);
    realm.define_accessor(xhr, "status", Some(xhr_status), None, ACC);
    realm.define_accessor(xhr, "statusText", Some(xhr_status_text), None, ACC);
    realm.define_accessor(xhr, "responseURL", Some(xhr_response_url), None, ACC);
    realm.define_accessor(xhr, "responseText", Some(xhr_response_text), None, ACC);
    realm.define_accessor(xhr, "response", Some(xhr_response), None, ACC);
    realm.define_accessor(xhr, "responseXML", Some(xhr_response_xml), None, ACC);
    realm.define_accessor(xhr, "timeout", Some(xhr_timeout), Some(xhr_set_timeout), ACC);
    realm.define_accessor(xhr, "withCredentials", Some(xhr_with_credentials), Some(xhr_set_with_credentials), ACC);
    realm.define_accessor(xhr, "responseType", Some(xhr_response_type), Some(xhr_set_response_type), ACC);
    realm.define_accessor(xhr, "upload", Some(xhr_upload), None, ACC);
    for (k, v) in [("UNSENT", 0.0), ("OPENED", 1.0), ("HEADERS_RECEIVED", 2.0), ("LOADING", 3.0), ("DONE", 4.0)] {
        realm.define_property(xhr, k, Value::Number(v), 0);
    }
    crate::events::install_handler_props(realm, xhr, &["readystatechange", "load", "error", "abort", "loadend", "loadstart", "progress", "timeout"]);
    define_class(realm, "XMLHttpRequestUpload", Some("EventTarget"), illegal_ctor);
}

fn file_reader_ctor(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let p = realm.proto_from_new_target(proto("FileReader"));
    let o = realm.new_object_with_proto(Some(p));
    realm.define_property(o, "result", Value::Null, ALL);
    realm.define_property(o, "readyState", Value::Number(0.0), ALL);
    realm.define_property(o, "error", Value::Null, ALL);
    realm.define_method(o, "readAsText", 1, file_reader_read);
    realm.define_method(o, "readAsDataURL", 1, file_reader_read_data_url);
    realm.define_method(o, "readAsArrayBuffer", 1, file_reader_read_ab);
    realm.define_method(o, "abort", 0, xhr_override_mime);
    Ok(Value::Object(o))
}

fn file_reader_finish(realm: &mut Realm, this: Value, result: Value) -> JsResult<Value> {
    if let V::Object(o) = this.v() {
        realm.define_property(o, "result", result, ALL);
        realm.define_property(o, "readyState", Value::Number(2.0), ALL);
        let f = realm.new_native_function_full("frDeliver", 0, file_reader_deliver, None, vec![this.clone()], false);
        realm.enqueue_callback(Value::Object(f), Value::Undefined, vec![]);
    }
    Ok(Value::Undefined)
}

fn file_reader_deliver(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let caps = native_captures(realm);
    if let Some(V::Object(o)) = caps.first().map(Value::v) {
        fire_xhr_event(realm, o, "load");
        fire_xhr_event(realm, o, "loadend");
    }
    Ok(Value::Undefined)
}

fn file_reader_read(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let (bytes, _) = body_bytes_from_value(realm, &arg(args, 0))?;
    file_reader_finish(realm, this, Value::str(&String::from_utf8_lossy(&bytes)))
}

fn file_reader_read_data_url(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let (bytes, _) = body_bytes_from_value(realm, &arg(args, 0))?;
    let ty = realm.get_str(arg(args, 0), "type").ok().map(|t| realm.to_rust_string(t).unwrap_or_default()).unwrap_or_default();
    let url = format!("data:{};base64,{}", if ty.is_empty() { "application/octet-stream".into() } else { ty }, base64_encode(&bytes));
    file_reader_finish(realm, this, Value::str(&url))
}

fn file_reader_read_ab(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let (bytes, _) = body_bytes_from_value(realm, &arg(args, 0))?;
    let ab = make_array_buffer(realm, bytes);
    file_reader_finish(realm, this, ab)
}
