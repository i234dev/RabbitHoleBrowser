//! The native side of a CryptoKey: its secret bytes, its extractability and
//! its usages. A script only holds opaque handles, so nothing it replaces can
//! read a key that is not extractable or widen what a key may do.
use super::{algorithms, ecdh, fill_random, rsa};
use crate::fetch::{buffer_source_bytes, make_array_buffer};
use crate::host::{arg, arg_str};
use crate::misc::dom_exception;
use aes::cipher::{generic_array::GenericArray, BlockDecrypt, BlockEncrypt, KeyInit};
use rabbithole_js::builtins::json::SecretBytes;
use rabbithole_js::{JsResult, ObjectId, Realm, Value};
use ring::hmac;

struct KeyState {
    extractable: bool,
    usages: Vec<String>,
    algorithm: String,
}

/// What a sealed key may be used for.
pub(super) struct Binding {
    pub(super) algorithm: String,
    pub(super) usages: Vec<String>,
}

pub(super) fn permitted(realm: &mut Realm, algorithm: &str, usages: &[&str], bound: &str, granted: &[String]) -> JsResult<()> {
    if algorithm != bound {
        return Err(dom_exception(realm, "InvalidAccessError", "The requested operation is not valid for the provided key"));
    }
    if !usages.iter().any(|usage| granted.iter().any(|g| g == usage)) {
        return Err(dom_exception(realm, "InvalidAccessError", "The key does not allow this operation"));
    }
    Ok(())
}

/// The bytes of a key argument: a handle, which if it belongs to a key must be
/// one of `algorithm` with one of `usages`, or a BufferSource.
pub(super) fn secret(realm: &mut Realm, value: &Value, algorithm: &str, usages: &[&str]) -> JsResult<Vec<u8>> {
    let Some(data) = value.as_object().and_then(|id| realm.host_data::<SecretBytes>(id)) else {
        return buffer_source_bytes(realm, value, "WebCrypto");
    };
    let bytes = data.bytes.clone();
    if data.sealed {
        let (bound, granted) = (data.algorithm.clone(), data.usages.clone());
        permitted(realm, algorithm, usages, &bound, &granted)?;
    }
    Ok(bytes)
}

/// The bytes of material that is not yet part of a key (being imported or
/// derived), or of a BufferSource.
pub(super) fn material(realm: &mut Realm, value: &Value) -> JsResult<Vec<u8>> {
    secret(realm, value, "", &[])
}

pub(super) fn handle(realm: &mut Realm, bytes: Vec<u8>) -> Value {
    let id = realm.new_object_with_proto(None);
    realm.set_host_data(id, Box::new(SecretBytes { bytes, extractable: false, sealed: false, algorithm: String::new(), usages: Vec::new() }), rabbithole_js::Holds::Nothing);
    Value::Object(id)
}

/// The result of an operation: a handle when the bytes are key material.
pub(super) fn output(realm: &mut Realm, bytes: Vec<u8>, secret: bool) -> Value {
    if secret { handle(realm, bytes) } else { make_array_buffer(realm, bytes) }
}

fn object(realm: &mut Realm, args: &[Value]) -> JsResult<ObjectId> {
    arg(args, 0).as_object().ok_or_else(|| realm.throw_type_error("Expected a key handle"))
}

fn is_handle(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    Ok(Value::Bool(arg(args, 0).as_object().is_some_and(|id| realm.host_data::<SecretBytes>(id).is_some())))
}

fn strings(realm: &mut Realm, list: Value) -> JsResult<Vec<String>> {
    let length = realm.get_str(list.clone(), "length")?;
    let length = realm.to_length(length)?.min(64);
    let mut out = Vec::with_capacity(length);
    for index in 0..length {
        let item = realm.get_str(list.clone(), &index.to_string())?;
        out.push(realm.to_rust_string(item)?);
    }
    Ok(out)
}

/// keySecret(bytes): a handle over a copy of `bytes`, which is a BufferSource,
/// a handle not yet part of a key or a decoded list of numbers.
fn copy(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let value = arg(args, 0);
    let list = value.as_object().filter(|id| realm.obj(*id).is_array());
    let bytes = match list {
        Some(_) => {
            let length = realm.get_str(value.clone(), "length")?;
            let length = realm.to_length(length)?;
            let mut bytes = Vec::with_capacity(length.min(1 << 20));
            for index in 0..length {
                let item = realm.get_str(value.clone(), &index.to_string())?;
                bytes.push(realm.to_number(item)? as u8);
            }
            bytes
        }
        None => material(realm, &value)?,
    };
    Ok(handle(realm, bytes))
}

/// keyRandom(length, bits): a handle over random bytes; bits past `bits` are
/// cleared.
fn random(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let length = realm.to_number(arg(args, 0))?;
    if !(0.0..=65_536.0).contains(&length) {
        return Err(dom_exception(realm, "OperationError", "Invalid key length"));
    }
    let mut bytes = vec![0; length as usize];
    fill_random(realm, &mut bytes)?;
    let bits = if arg(args, 1).is_undefined() { 0 } else { realm.to_number(arg(args, 1))? as usize };
    clear_past(&mut bytes, bits);
    Ok(handle(realm, bytes))
}

fn clear_past(bytes: &mut [u8], bits: usize) {
    if bits % 8 != 0 {
        if let Some(last) = bytes.last_mut() {
            *last &= 0xffu8 << (8 - bits % 8);
        }
    }
}

/// keySeal(handle, extractable, algorithm, usages): makes the material that of
/// a key, once.
fn seal(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let Some(id) = arg(args, 0).as_object() else { return Ok(Value::Undefined) };
    let extractable = realm.to_boolean(&arg(args, 1));
    let algorithm = arg_str(realm, args, 2)?;
    let usages = strings(realm, arg(args, 3))?;
    if let Some(data) = realm.host_data_mut::<SecretBytes>(id) {
        if !data.sealed {
            data.extractable = extractable;
            data.algorithm = algorithm;
            data.usages = usages;
            data.sealed = true;
        }
    } else {
        rsa::seal(realm, id, extractable, Binding { algorithm: algorithm.clone(), usages: usages.clone() });
        ecdh::seal(realm, id, extractable, Binding { algorithm, usages });
    }
    Ok(Value::Undefined)
}

/// keyBytes(handle): the bytes of an extractable key.
fn export(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let id = object(realm, args)?;
    match realm.host_data::<SecretBytes>(id) {
        Some(data) if data.extractable => {
            let bytes = data.bytes.clone();
            Ok(make_array_buffer(realm, bytes))
        }
        Some(_) => Err(dom_exception(realm, "InvalidAccessError", "key is not extractable")),
        None => Err(realm.throw_type_error("Expected a key handle")),
    }
}

/// keyReveal(handle): derived bits the page asked for, or an unwrapped public
/// key. Refused once the material belongs to a key.
fn reveal(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let value = arg(args, 0);
    let bytes = material(realm, &value)?;
    Ok(make_array_buffer(realm, bytes))
}

fn length(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let id = object(realm, args)?;
    match realm.host_data::<SecretBytes>(id) {
        Some(data) => Ok(Value::Number(data.bytes.len() as f64)),
        None => Err(realm.throw_type_error("Expected a key handle")),
    }
}

/// keyTruncate(handle, bits): the first `bits` of a shared secret.
fn truncate(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let value = arg(args, 0);
    let mut bytes = material(realm, &value)?;
    let bits = realm.to_number(arg(args, 1))?;
    if bits > (bytes.len() * 8) as f64 {
        return Err(dom_exception(realm, "OperationError", "Requested length exceeds the shared secret"));
    }
    let bits = bits as usize;
    bytes.truncate(bits.div_ceil(8));
    clear_past(&mut bytes, bits);
    Ok(handle(realm, bytes))
}

fn is_zero(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let value = arg(args, 0);
    let bytes = material(realm, &value)?;
    Ok(Value::Bool(bytes.iter().all(|&b| b == 0)))
}

/// keyCarry(handle, private): an RSA or EC private key as a handle that only
/// the message encoder can read, whatever its extractability.
fn carry(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let id = object(realm, args)?;
    let private = realm.to_boolean(&arg(args, 1));
    let bytes = match ecdh::pkcs8(realm, id).or_else(|| rsa::der(realm, id, private)) {
        Some(bytes) => bytes,
        None => return Err(dom_exception(realm, "OperationError", "Could not encode the key")),
    };
    let value = handle(realm, bytes);
    if let Some(data) = value.as_object().and_then(|id| realm.host_data_mut::<SecretBytes>(id)) {
        data.sealed = true;
    }
    Ok(value)
}

/// keyState(extractable, usages, algorithmName)
fn state(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let extractable = realm.to_boolean(&arg(args, 0));
    let usages = strings(realm, arg(args, 1))?;
    let algorithm = arg_str(realm, args, 2)?;
    let id = realm.new_object_with_proto(None);
    realm.set_host_data(id, Box::new(KeyState { extractable, usages, algorithm }), rabbithole_js::Holds::Nothing);
    Ok(Value::Object(id))
}

/// keyName(state): the name of the key's algorithm.
fn name(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let id = object(realm, args)?;
    let name = realm.host_data::<KeyState>(id).map(|k| k.algorithm.clone()).unwrap_or_default();
    Ok(Value::str(&name))
}

/// keyUsages(state): a new list of the usages of a key.
fn usages(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let id = object(realm, args)?;
    let list = realm.host_data::<KeyState>(id).map(|k| k.usages.clone()).unwrap_or_default();
    let values = list.iter().map(|u| Value::str(u)).collect();
    Ok(Value::Object(realm.new_array(values)))
}

fn extractable(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let id = object(realm, args)?;
    Ok(Value::Bool(realm.host_data::<KeyState>(id).is_some_and(|k| k.extractable)))
}

fn allows(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let id = object(realm, args)?;
    let usage = arg_str(realm, args, 1)?;
    Ok(Value::Bool(realm.host_data::<KeyState>(id).is_some_and(|k| k.usages.contains(&usage))))
}

/// hkdf(hash, key, salt, info, length): HKDF (RFC 5869) from the key handle
/// to a new handle; the pseudorandom key stays here.
fn hkdf(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let (_, algorithm) = algorithms(realm, args)?;
    let ikm = secret(realm, &arg(args, 1), "HKDF", &["deriveBits", "deriveKey"])?;
    let salt = buffer_source_bytes(realm, &arg(args, 2), "HKDF salt")?;
    let info = buffer_source_bytes(realm, &arg(args, 3), "HKDF info")?;
    let length = realm.to_number(arg(args, 4))? as usize;
    let size = algorithm.digest_algorithm().output_len();
    if length > 255 * size {
        return Err(dom_exception(realm, "OperationError", "HKDF output exceeds 255 blocks."));
    }
    let salt = if salt.is_empty() { vec![0; size] } else { salt };
    let prk = hmac::Key::new(algorithm, hmac::sign(&hmac::Key::new(algorithm, &salt), &ikm).as_ref());
    let mut out = Vec::with_capacity(length + size);
    let mut block: Vec<u8> = Vec::new();
    let mut counter = 1u8;
    while out.len() < length {
        let mut context = hmac::Context::with_key(&prk);
        context.update(&block);
        context.update(&info);
        context.update(&[counter]);
        block = context.sign().as_ref().to_vec();
        out.extend_from_slice(&block);
        counter = counter.wrapping_add(1);
    }
    out.truncate(length);
    Ok(handle(realm, out))
}

// ------------------------------------------------------------------- AES
// The block modes WebCrypto takes from the key handle, so that key bytes and
// round keys never exist as script values.

enum Aes {
    A128(aes::Aes128),
    A192(aes::Aes192),
    A256(aes::Aes256),
}

impl Aes {
    fn new(key: &[u8]) -> Option<Self> {
        Some(match key.len() {
            16 => Aes::A128(aes::Aes128::new_from_slice(key).ok()?),
            24 => Aes::A192(aes::Aes192::new_from_slice(key).ok()?),
            32 => Aes::A256(aes::Aes256::new_from_slice(key).ok()?),
            _ => return None,
        })
    }
    fn encrypt(&self, block: &mut [u8; 16]) {
        let block = GenericArray::from_mut_slice(block);
        match self {
            Aes::A128(c) => c.encrypt_block(block),
            Aes::A192(c) => c.encrypt_block(block),
            Aes::A256(c) => c.encrypt_block(block),
        }
    }
    fn decrypt(&self, block: &mut [u8; 16]) {
        let block = GenericArray::from_mut_slice(block);
        match self {
            Aes::A128(c) => c.decrypt_block(block),
            Aes::A192(c) => c.decrypt_block(block),
            Aes::A256(c) => c.decrypt_block(block),
        }
    }
}

/// The cipher over a key argument of `algorithm`; `wrapping` tells wrapKey and
/// unwrapKey from encrypt and decrypt.
fn cipher(realm: &mut Realm, args: &[Value], algorithm: &str, decrypt: bool, wrapping: bool) -> JsResult<Aes> {
    let usage = usage(decrypt, wrapping);
    let key = secret(realm, &arg(args, 0), algorithm, &[usage])?;
    Aes::new(&key).ok_or_else(|| dom_exception(realm, "OperationError", "Invalid AES key length"))
}

pub(super) fn usage(decrypt: bool, wrapping: bool) -> &'static str {
    match (decrypt, wrapping) {
        (false, false) => "encrypt",
        (false, true) => "wrapKey",
        (true, false) => "decrypt",
        (true, true) => "unwrapKey",
    }
}

/// aesCbc(key, iv, data, decrypt, wrapping), with PKCS #7 padding.
fn cbc(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let decrypt = realm.to_boolean(&arg(args, 3));
    let wrapping = realm.to_boolean(&arg(args, 4));
    let aes = cipher(realm, args, "AES-CBC", decrypt, wrapping)?;
    let iv = buffer_source_bytes(realm, &arg(args, 1), "AES-CBC IV")?;
    let mut data = buffer_source_bytes(realm, &arg(args, 2), "AES-CBC data")?;
    let Ok(mut previous) = <[u8; 16]>::try_from(iv.as_slice()) else {
        return Err(dom_exception(realm, "OperationError", "The provided IV is not 16 bytes long."));
    };
    if !decrypt {
        let pad = 16 - data.len() % 16;
        data.resize(data.len() + pad, pad as u8);
    } else if data.len() % 16 != 0 || data.is_empty() {
        return Err(dom_exception(realm, "OperationError", "The provided data is not a multiple of the block size."));
    }
    for chunk in data.chunks_exact_mut(16) {
        let mut block = [0u8; 16];
        block.copy_from_slice(chunk);
        if decrypt {
            let cipher_text = block;
            aes.decrypt(&mut block);
            block.iter_mut().zip(previous).for_each(|(b, p)| *b ^= p);
            previous = cipher_text;
        } else {
            block.iter_mut().zip(previous).for_each(|(b, p)| *b ^= p);
            aes.encrypt(&mut block);
            previous = block;
        }
        chunk.copy_from_slice(&block);
    }
    if decrypt {
        let pad = usize::from(data[data.len() - 1]);
        if !(1..=16).contains(&pad) || data[data.len() - pad..].iter().any(|&b| usize::from(b) != pad) {
            return Err(dom_exception(realm, "OperationError", "The decryption failed (bad padding)."));
        }
        data.truncate(data.len() - pad);
    }
    Ok(output(realm, data, decrypt && wrapping))
}

/// aesCtr(key, counter, data, counterBits, decrypt, wrapping)
fn ctr(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let decrypt = realm.to_boolean(&arg(args, 4));
    let wrapping = realm.to_boolean(&arg(args, 5));
    let aes = cipher(realm, args, "AES-CTR", decrypt, wrapping)?;
    let counter = buffer_source_bytes(realm, &arg(args, 1), "AES-CTR counter")?;
    let mut data = buffer_source_bytes(realm, &arg(args, 2), "AES-CTR data")?;
    let bits = realm.to_number(arg(args, 3))?;
    let Ok(counter) = <[u8; 16]>::try_from(counter.as_slice()) else {
        return Err(dom_exception(realm, "OperationError", "The counter must be 16 bytes long."));
    };
    if !(1.0..=128.0).contains(&bits) {
        return Err(dom_exception(realm, "OperationError", "Invalid AES-CTR counter length."));
    }
    let bits = bits as u32;
    if bits < 53 && data.len().div_ceil(16) as u64 > 1u64 << bits {
        return Err(dom_exception(realm, "OperationError", "AES-CTR counter would repeat"));
    }
    let mask = if bits == 128 { u128::MAX } else { (1u128 << bits) - 1 };
    let mut counter = u128::from_be_bytes(counter);
    for chunk in data.chunks_mut(16) {
        let mut block = counter.to_be_bytes();
        aes.encrypt(&mut block);
        chunk.iter_mut().zip(block).for_each(|(d, k)| *d ^= k);
        counter = (counter & !mask) | (counter.wrapping_add(1) & mask);
    }
    Ok(output(realm, data, decrypt && wrapping))
}

/// aesKw(key, data, unwrap): the key wrap of RFC 3394.
fn key_wrap(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let unwrap = realm.to_boolean(&arg(args, 2));
    let aes = cipher(realm, args, "AES-KW", unwrap, true)?;
    let data = buffer_source_bytes(realm, &arg(args, 1), "AES-KW data")?;
    if data.len() % 8 != 0 || data.len() < if unwrap { 24 } else { 16 } {
        return Err(dom_exception(realm, "OperationError", "AES-KW data must be a multiple of 8 bytes."));
    }
    const IV: [u8; 8] = [0xa6; 8];
    let mut blocks: Vec<[u8; 8]> = data.chunks_exact(8).map(|c| c.try_into().expect("eight bytes")).collect();
    let mut a = if unwrap { blocks.remove(0) } else { IV };
    let n = blocks.len();
    for step in 0..6 * n {
        let step = if unwrap { 6 * n - 1 - step } else { step };
        let (i, t) = (step % n, (step + 1) as u64);
        if unwrap {
            a.iter_mut().zip(t.to_be_bytes()).for_each(|(a, t)| *a ^= t);
        }
        let mut block = [0u8; 16];
        block[..8].copy_from_slice(&a);
        block[8..].copy_from_slice(&blocks[i]);
        if unwrap { aes.decrypt(&mut block) } else { aes.encrypt(&mut block) }
        a.copy_from_slice(&block[..8]);
        blocks[i].copy_from_slice(&block[8..]);
        if !unwrap {
            a.iter_mut().zip(t.to_be_bytes()).for_each(|(a, t)| *a ^= t);
        }
    }
    let mut out = Vec::with_capacity(data.len() + 8);
    if unwrap {
        if a != IV {
            return Err(dom_exception(realm, "OperationError", "AES-KW integrity check failed."));
        }
    } else {
        out.extend_from_slice(&a);
    }
    blocks.iter().for_each(|b| out.extend_from_slice(b));
    Ok(output(realm, out, unwrap))
}

pub(super) fn install(realm: &mut Realm, internals: ObjectId) {
    realm.define_method(internals, "isKeyHandle", 1, is_handle);
    realm.define_method(internals, "keySecret", 1, copy);
    realm.define_method(internals, "keyRandom", 2, random);
    realm.define_method(internals, "keySeal", 4, seal);
    realm.define_method(internals, "keyBytes", 1, export);
    realm.define_method(internals, "keyReveal", 1, reveal);
    realm.define_method(internals, "keyLength", 1, length);
    realm.define_method(internals, "keyTruncate", 2, truncate);
    realm.define_method(internals, "keyIsZero", 1, is_zero);
    realm.define_method(internals, "keyCarry", 2, carry);
    realm.define_method(internals, "keyState", 3, state);
    realm.define_method(internals, "keyName", 1, name);
    realm.define_method(internals, "keyUsages", 1, usages);
    realm.define_method(internals, "keyExtractable", 1, extractable);
    realm.define_method(internals, "keyAllows", 2, allows);
    realm.define_method(internals, "hkdf", 5, hkdf);
    realm.define_method(internals, "aesCbc", 5, cbc);
    realm.define_method(internals, "aesCtr", 6, ctr);
    realm.define_method(internals, "aesKw", 3, key_wrap);
    super::parse::install(realm, internals);
}
