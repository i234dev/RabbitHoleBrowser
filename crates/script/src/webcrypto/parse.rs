//! Operations over key material that is being imported: the importers in
//! crypto_impl.js read the structure of an encoding through these, so the key
//! itself stays in handles.
use super::keys::{handle, material};
use crate::host::arg;
use crate::misc::dom_exception;
use rabbithole_js::{JsResult, ObjectId, Realm, Value};

fn index(realm: &mut Realm, args: &[Value], i: usize) -> JsResult<usize> {
    Ok(realm.to_number(arg(args, i))?.max(0.0) as usize)
}

/// keyByte(handle, index): one byte of the encoding, or undefined.
fn byte(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let bytes = material(realm, &arg(args, 0))?;
    let at = index(realm, args, 1)?;
    Ok(bytes.get(at).map_or(Value::Undefined, |&b| Value::Number(b.into())))
}

/// keySlice(handle, start, end)
fn slice(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let bytes = material(realm, &arg(args, 0))?;
    let end = index(realm, args, 2)?.min(bytes.len());
    let start = index(realm, args, 1)?.min(end);
    Ok(handle(realm, bytes[start..end].to_vec()))
}

/// keyConcat(...parts): handles and BufferSources, in order.
fn concat(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let mut out = Vec::new();
    for part in args {
        out.extend(material(realm, part)?);
    }
    Ok(handle(realm, out))
}

/// The bytes of base64url text; `canonical` requires the unused bits of the
/// last character to be zero.
fn base64url(text: &[u8], canonical: bool) -> Option<Vec<u8>> {
    if text.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut bits, mut count) = (0u32, 0);
    for &c in text {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        };
        bits = ((bits << 6) | u32::from(value)) & 0xffff;
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
        }
    }
    if canonical && bits & ((1 << count) - 1) != 0 {
        return None;
    }
    Some(out)
}

/// keyUnbase64(handle, canonical): the decoded handle, or null.
fn unbase64(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let text = material(realm, &arg(args, 0))?;
    let canonical = realm.to_boolean(&arg(args, 1));
    Ok(base64url(&text, canonical).map_or(Value::Null, |bytes| handle(realm, bytes)))
}

/// The JsonWebKey members that hold private material.
const SECRET: [&str; 8] = ["k", "d", "p", "q", "dp", "dq", "qi", "priv"];

/// keyJwk(handle): parses an unwrapped JsonWebKey here. Returns the JSON text
/// of its public members and, per private member, a handle over its text;
/// null when it is not a JSON object.
fn jwk(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let bytes = material(realm, &arg(args, 0))?;
    let text = String::from_utf8_lossy(&bytes);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let Ok(serde_json::Value::Object(mut members)) = serde_json::from_str(text) else {
        return Ok(Value::Null);
    };
    let result = realm.new_object_with_proto(None);
    let secrets: ObjectId = realm.new_object_with_proto(None);
    for name in SECRET {
        let Some(value) = members.remove(name) else { continue };
        let serde_json::Value::String(value) = value else {
            return Err(dom_exception(realm, "DataError", "The key data is invalid"));
        };
        let value = handle(realm, value.into_bytes());
        realm.define_property(secrets, name, value, rabbithole_js::ENUMERABLE);
    }
    // The other primes of a multi-prime key are only ever refused.
    if let Some(other) = members.get_mut("oth") {
        *other = serde_json::Value::Array(Vec::new());
    }
    let public = serde_json::Value::Object(members).to_string();
    realm.define_property(result, "public", Value::str(&public), rabbithole_js::ENUMERABLE);
    realm.define_property(result, "secret", Value::Object(secrets), rabbithole_js::ENUMERABLE);
    Ok(Value::Object(result))
}

pub(super) fn install(realm: &mut Realm, internals: ObjectId) {
    realm.define_method(internals, "keyByte", 2, byte);
    realm.define_method(internals, "keySlice", 3, slice);
    realm.define_method(internals, "keyConcat", 2, concat);
    realm.define_method(internals, "keyUnbase64", 2, unbase64);
    realm.define_method(internals, "keyJwk", 1, jwk);
}
