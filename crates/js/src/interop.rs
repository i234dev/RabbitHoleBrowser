//! Abstract operations: property access with prototype chains, accessors
//! and proxies, type conversions, equality, iteration helpers.

use crate::heap::*;
use crate::value::V;
use crate::realm::*;
use crate::value::*;
use std::rc::Rc;

/// Longest list built from an array-like (`apply`, `Reflect.construct`,
/// typed array sources...): past it a RangeError instead of exhausting
/// memory (V8 likewise rejects such argument lists).
pub const MAX_LIST_LENGTH: usize = 1 << 27;
/// Longest argument list `apply` / `Reflect.apply` build from an
/// array-like that is not a dense array (longer: RangeError, as in other
/// engines, instead of reserving gigabytes for `{length: 2 ** 32 - 1}`).
const MAX_ARGUMENTS: usize = 1 << 22;

pub type JsResult<T> = Result<T, Value>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hint {
    Default,
    Number,
    String,
}


rabbithole_tls::thread_local! {
    /// Some realm of this thread has an [[IsHTMLDDA]] object.
    static HTMLDDA_EXISTS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// See [`Realm::array_iteration`].
#[derive(Clone, Copy)]
pub(crate) struct ArrayIteration {
    /// The prototype epoch it holds for (0: nothing known).
    epoch: u32,
    /// The `Array.prototype` (its id) of the realm it was found in.
    array_proto: u32,
    values_slot: u32,
    values: ObjectId,
    next_slot: u32,
    next: ObjectId,
    /// No `return` on the prototypes of an array iterator.
    no_return: bool,
}

impl Default for ArrayIteration {
    fn default() -> ArrayIteration {
        ArrayIteration { epoch: 0, array_proto: 0, values_slot: 0, values: ObjectId(0), next_slot: 0, next: ObjectId(0), no_return: false }
    }
}

impl Realm {
    // ------------------------------------------------------- property get

    /// Own property, synthesising array elements, string indices, etc.
    pub fn get_own_property(&self, id: ObjectId, key: &PropertyKey) -> Option<Property> {
        let obj = self.obj(id);
        match &obj.kind {
            ObjectKind::Array { elements, length } => {
                if let Some(i) = key.as_array_index() {
                    if (i as usize) < elements.len() {
                        let v = &elements[i as usize];
                        if !v.is_empty() {
                            return Some(Property::data(v.clone(), ALL));
                        }
                        return obj.props.get(key).cloned();
                    }
                } else if let PropertyKey::String(s) = key {
                    if s.eq_str("length") {
                        let frozen = obj.props.get(&crate::value::names::length()).map(|p| p.flags).unwrap_or(WRITABLE);
                        return Some(Property::data(Value::Number(*length as f64), frozen & WRITABLE));
                    }
                }
            }
            ObjectKind::String(s) => {
                if let Some(i) = key.as_array_index() {
                    if (i as usize) < s.len() {
                        return Some(Property::data(Value::String(s.slice(i as usize, i as usize + 1)), ENUMERABLE));
                    }
                } else if let PropertyKey::String(k) = key {
                    if k.eq_str("length") {
                        return Some(Property::data(Value::Number(s.len() as f64), 0));
                    }
                }
            }
            ObjectKind::TypedArray(t) => {
                // Integer-indexed exotic object: every canonical numeric key
                // is an element access; out-of-range ones have no property.
                if let Some(n) = crate::builtins::typed_array::canonical_numeric_index(key) {
                    let i = crate::builtins::typed_array::ta_valid_index(self, t, n)?;
                    let flags = if crate::builtins::typed_array::ta_immutable(self, t) { ENUMERABLE } else { WRITABLE | ENUMERABLE | CONFIGURABLE };
                    return crate::builtins::typed_array_get(self, t, i).map(|v| Property::data(v, flags));
                }
            }
            ObjectKind::MappedArguments(_) => {
                if let Some(m) = self.mapped_arg(id, key) {
                    let mut p = obj.props.get(key).cloned()?;
                    p.value = self.mapped_arg_read(m);
                    return Some(p);
                }
            }
            ObjectKind::Host(_) if obj.indexed() => {
                // Index keys are never stored: in range, the item.
                if let Some(i) = key.as_array_index() {
                    return obj.indexed_item(i).map(|v| Property::data(v, ENUMERABLE | CONFIGURABLE));
                }
            }
            _ => {}
        }
        obj.props.get(key).cloned()
    }

    pub fn has_own_property(&self, id: ObjectId, key: &PropertyKey) -> bool {
        self.get_own_property(id, key).is_some()
    }

    pub fn get_prototype_of(&mut self, id: ObjectId) -> JsResult<Option<ObjectId>> {
        if let ObjectKind::Proxy { .. } = &self.obj(id).kind {
            return self.proxy_get_prototype_of(id);
        }
        Ok(self.obj(id).proto)
    }

    /// `[[Get]]` on any value (primitives use their wrapper prototype).
    pub fn get(&mut self, target: Value, key: PropertyKey) -> JsResult<Value> {
        match target.v() {
            V::Object(id) => self.get_from_object(id, &key, target.clone()),
            V::String(s) => {
                if let Some(i) = key.as_array_index() {
                    if (i as usize) < s.len() {
                        return Ok(Value::String(s.slice(i as usize, i as usize + 1)));
                    }
                    return Ok(Value::Undefined);
                }
                if let PropertyKey::String(k) = &key {
                    if k.eq_str("length") {
                        return Ok(Value::Number(s.len() as f64));
                    }
                }
                let proto = self.intrinsics.string_proto;
                self.get_from_object(proto, &key, target.clone())
            }
            V::Number(_) => {
                let p = self.intrinsics.number_proto;
                self.get_from_object(p, &key, target.clone())
            }
            V::Bool(_) => {
                let p = self.intrinsics.boolean_proto;
                self.get_from_object(p, &key, target.clone())
            }
            V::Symbol(_) => {
                let p = self.intrinsics.symbol_proto;
                self.get_from_object(p, &key, target.clone())
            }
            V::BigInt(_) => {
                let p = self.intrinsics.bigint_proto;
                self.get_from_object(p, &key, target.clone())
            }
            V::Undefined | V::Null | V::Empty => {
                let what = if target.is_null() { "null" } else { "undefined" };
                let k = self.key_display(&key);
                self.type_error(&format!("Cannot read properties of {} (reading '{}')", what, k))
            }
        }
    }

    pub fn key_display(&self, key: &PropertyKey) -> String {
        match key {
            PropertyKey::String(s) => s.to_rust_string(),
            PropertyKey::Symbol(s) => format!("Symbol({})", self.symbol_description(*s)),
        }
    }

    pub fn get_str(&mut self, target: Value, key: &str) -> JsResult<Value> {
        self.get(target, PropertyKey::str(key))
    }

    /// Walk the prototype chain starting at `id`, with `receiver` as `this` for getters.
    pub fn get_from_object(&mut self, id: ObjectId, key: &PropertyKey, receiver: Value) -> JsResult<Value> {
        if matches!(self.obj(id).kind, ObjectKind::Function(_)) {
            if let Some(v) = self.legacy_function_property(id, key) {
                return Ok(v);
            }
        }
        let mut cur = id;
        let mut depth = 0;
        loop {
            let obj = self.obj(cur);
            match &obj.kind {
                ObjectKind::Proxy { .. } => return self.proxy_get(cur, key, receiver),
                ObjectKind::ModuleNamespace(Some(_)) => {
                    return self.namespace_get_own(cur, key).map(|property| property.map_or(Value::Undefined, |p| p.value));
                }
                ObjectKind::Array { .. } | ObjectKind::String(_) | ObjectKind::TypedArray(_) | ObjectKind::MappedArguments(_) => {
                    // A typed array answers every canonical numeric key itself.
                    if let ObjectKind::TypedArray(t) = &obj.kind {
                        if let Some(n) = crate::builtins::typed_array::canonical_numeric_index(key) {
                            return Ok(crate::builtins::typed_array::ta_valid_index(self, t, n).and_then(|i| crate::builtins::typed_array_get(self, t, i)).unwrap_or(Value::Undefined));
                        }
                    }
                    // Exotic own properties (elements, length).
                    if let Some(p) = self.get_own_property(cur, key) {
                        if p.is_accessor() {
                            return match p.getter_cloned() {
                                Some(g) => self.call(g, receiver, &[]),
                                None => Ok(Value::Undefined),
                            };
                        }
                        return Ok(p.value);
                    }
                }
                _ => {
                    if obj.props.is_lazy_fn() && crate::shape::is_prototype_key(key) {
                        self.materialize_prototype(cur);
                        continue;
                    }
                    // Ordinary storage: no Property clone on the common path.
                    if let Some(p) = obj.props.get(key) {
                        if p.flags & ACCESSOR == 0 {
                            return Ok(p.value.clone());
                        }
                        return match p.getter_cloned() {
                            Some(g) => self.call(g, receiver, &[]),
                            None => Ok(Value::Undefined),
                        };
                    }
                    if obj.indexed() {
                        if let Some(v) = key.as_array_index().and_then(|i| obj.indexed_item(i)) {
                            return Ok(v);
                        }
                    }
                }
            }
            match self.obj(cur).proto {
                Some(p) => cur = p,
                None => return Ok(Value::Undefined),
            }
            depth += 1;
            if depth > 10_000 {
                return self.type_error("Prototype chain too deep");
            }
        }
    }

    pub fn get_method(&mut self, target: Value, key: PropertyKey) -> JsResult<Option<Value>> {
        let v = self.get(target, key.clone())?;
        if v.is_nullish() {
            return Ok(None);
        }
        if !self.is_callable(&v) {
            let k = self.key_display(&key);
            return self.type_error(&format!("{} is not a function", k));
        }
        Ok(Some(v))
    }

    // ------------------------------------------------------- property set

    /// `[[Set]]`; returns false when the assignment silently fails (sloppy mode).
    pub fn set(&mut self, target: Value, key: PropertyKey, value: Value) -> JsResult<bool> {
        match target.v() {
            V::Object(id) => self.set_on_object(id, key, value, target.clone()),
            V::Undefined | V::Null | V::Empty => {
                let what = if target.is_null() { "null" } else { "undefined" };
                let k = self.key_display(&key);
                self.type_error(&format!("Cannot set properties of {} (setting '{}')", what, k))
            }
            _ => {
                // Primitives: OrdinarySet through the prototype chain with
                // the primitive as receiver (a setter or a proxy's `set`
                // trap runs; a data property cannot be created on it).
                if let V::String(s) = target.v() {
                    // The wrapper's own index / length properties are read-only.
                    if key.as_array_index().is_some_and(|i| (i as usize) < s.len()) || matches!(&key, PropertyKey::String(k) if k.eq_str("length")) {
                        return Ok(false);
                    }
                }
                let proto = match target.v() {
                    V::String(_) => self.intrinsics.string_proto,
                    V::Number(_) => self.intrinsics.number_proto,
                    V::Bool(_) => self.intrinsics.boolean_proto,
                    V::Symbol(_) => self.intrinsics.symbol_proto,
                    _ => self.intrinsics.bigint_proto,
                };
                self.set_on_object(proto, key, value, target)
            }
        }
    }

    pub fn set_str(&mut self, target: Value, key: &str, value: Value) -> JsResult<bool> {
        self.set(target, PropertyKey::str(key), value)
    }

    pub fn set_on_object(&mut self, id: ObjectId, key: PropertyKey, value: Value, receiver: Value) -> JsResult<bool> {
        // A store into a function settles its key set first.
        self.unlazy(id);
        if receiver.as_object() == Some(id) {
            if let Some(m) = self.mapped_arg(id, &key) {
                self.mapped_arg_write(m, value.clone());
            }
        }
        if let ObjectKind::TypedArray(t) = &self.obj(id).kind {
            if let Some(n) = crate::builtins::typed_array::canonical_numeric_index(&key) {
                let t = **t;
                if receiver.as_object() == Some(id) {
                    if crate::builtins::typed_array::ta_immutable(self, &t) {
                        return Ok(false);
                    }
                    // TypedArraySetElement: conversion happens even for
                    // out-of-range indices (it may throw).
                    crate::builtins::typed_array::ta_set_element(self, &t, n, value)?;
                    return Ok(true);
                }
                if crate::builtins::typed_array::ta_valid_index(self, &t, n).is_none() {
                    return Ok(true);
                }
            }
        }
        // Fast path: own writable data property on an ordinary object / array element.
        // Appends only when the prototype is Array.prototype (an exotic
        // prototype, e.g. a typed array, decides the [[Set]] otherwise).
        let array_proto = Some(self.intrinsics.array_proto);
        let own_receiver = receiver.as_object() == Some(id);
        // Appends skip the prototype chain only while it has no indexed
        // properties (an inherited setter / read-only element decides).
        let protos_free = if own_receiver && matches!(self.obj(id).kind, ObjectKind::Array { .. }) && key.as_array_index().is_some() {
            match self.obj(id).proto {
                p if p == array_proto => self.array_protos_index_free(),
                Some(p) => self.no_index_properties(p),
                None => true,
            }
        } else {
            true
        };
        let array_proto = if protos_free { array_proto } else { None };
        {
            let obj = self.obj_mut(id);
            match &mut obj.kind {
                ObjectKind::ModuleNamespace(_) => return Ok(false),
                ObjectKind::Array { elements, length } if own_receiver => {
                    if let Some(i) = key.as_array_index() {
                        let i = i as usize;
                        if i < elements.len() {
                            if !elements[i].is_empty() || (protos_free && !obj.props.contains(&key)) {
                                if obj.props.extensible() || !elements[i].is_empty() {
                                    elements[i] = value;
                                    return Ok(true);
                                }
                            }
                        } else if i == elements.len() && obj.props.extensible() && obj.proto == array_proto && i < (1 << 28) && (*length as usize) <= i && (obj.props.is_empty() || !obj.props.contains(&key)) {
                            let frozen_len = obj.props.get(&crate::value::names::length()).map(|p| p.flags & WRITABLE == 0).unwrap_or(false);
                            if !frozen_len {
                                elements.push(value);
                                *length = (i + 1) as u32;
                                return Ok(true);
                            }
                        } else if i > elements.len() && i - elements.len() <= 4096 && obj.props.extensible() && obj.proto == array_proto && i < (1 << 28) && !obj.props.iter().any(|(k, _)| k.as_array_index().is_some_and(|j| j as usize >= elements.len())) {
                            let frozen_len = obj.props.get(&crate::value::names::length()).map(|p| p.flags & WRITABLE == 0).unwrap_or(false);
                            if !frozen_len {
                                // Fill holes (only if no sparse props exist in between).
                                elements.resize(i, Value::Empty);
                                elements.push(value);
                                if (*length as usize) < i + 1 {
                                    *length = (i + 1) as u32;
                                }
                                return Ok(true);
                            }
                        }
                    } else if let PropertyKey::String(s) = &key {
                        if s.eq_str("length") {
                            return self.set_array_length(id, value);
                        }
                    }
                }
                ObjectKind::Proxy { .. } => {
                    return self.proxy_set(id, key, value, receiver);
                }
                _ => {}
            }
            if let Some(p) = obj.props.get_mut(&key) {
                if !p.is_accessor() {
                    if p.writable() {
                        if receiver.as_object() == Some(id) {
                            p.value = value;
                            return Ok(true);
                        }
                    } else {
                        return Ok(false);
                    }
                }
            }
        }
        // Slow path: walk the prototype chain looking for setters / non-writable.
        let mut cur = Some(id);
        while let Some(c) = cur {
            match &self.obj(c).kind {
                ObjectKind::ModuleNamespace(_) => return Ok(false),
                ObjectKind::Proxy { .. } if c != id => return self.proxy_set(c, key, value, receiver),
                _ => {}
            }
            if c != id {
                if let ObjectKind::TypedArray(_) = &self.obj(c).kind {
                    if crate::builtins::typed_array::canonical_numeric_index(&key).is_some() {
                        // A typed array on the chain: its [[Set]] decides.
                        return self.set_on_object(c, key, value, receiver);
                    }
                }
            }
            self.unlazy_for(c, &key);
            if let Some(p) = self.get_own_property(c, &key) {
                if p.is_accessor() {
                    return match p.setter_cloned() {
                        Some(s) => {
                            self.call(s, receiver, &[value])?;
                            Ok(true)
                        }
                        None => Ok(false),
                    };
                }
                if !p.writable() {
                    return Ok(false);
                }
                break;
            }
            cur = self.obj(c).proto;
        }
        // Define on receiver.
        let rid = match receiver.v() {
            V::Object(r) => r,
            _ => return Ok(false),
        };
        // A proxy receiver (Reflect.set(target, k, v, proxy) in a set trap,
        // as Vue's reactive() does): its [[GetOwnProperty]] and
        // [[DefineOwnProperty]] go through the traps / its target.
        if !matches!(self.obj(rid).kind, ObjectKind::Ordinary | ObjectKind::Function(_) | ObjectKind::Native(_) | ObjectKind::Error) {
            // Exotic receivers (proxies, arrays, typed arrays...): their own
            // [[GetOwnProperty]] and [[DefineOwnProperty]].
            return match self.get_own_property_any(rid, &key)? {
                Some(existing) if existing.is_accessor() || !existing.writable() => Ok(false),
                Some(_) => self.define_own_desc(rid, key, crate::descriptor::PropDesc::value_only(value)),
                None => self.define_own_desc(rid, key, crate::descriptor::PropDesc::from_property(&Property::data(value, ALL))),
            };
        }
        self.unlazy(rid);
        if let Some(existing) = self.get_own_property(rid, &key) {
            if existing.is_accessor() || !existing.writable() {
                return Ok(false);
            }
            self.obj_mut(rid).props.insert(key, Property::data(value, existing.flags));
            return Ok(true);
        }
        if !self.obj(rid).extensible() {
            return Ok(false);
        }
        if let ObjectKind::Array { length, .. } = &mut self.obj_mut(rid).kind {
            if let Some(i) = key.as_array_index() {
                if i >= *length {
                    *length = i + 1;
                }
            }
        }
        self.obj_mut(rid).props.insert(key, Property::data(value, ALL));
        Ok(true)
    }

    /// `array.length = value` ([[Set]] fails on a non-writable length
    /// before any conversion).
    pub fn set_array_length(&mut self, id: ObjectId, value: Value) -> JsResult<bool> {
        if !self.array_length_state(id).1 {
            return Ok(false);
        }
        self.array_set_length(id, crate::descriptor::PropDesc::value_only(value))
    }

    /// Create or replace an own property; returns false if not allowed.
    pub fn define_own(&mut self, id: ObjectId, key: PropertyKey, prop: Property) -> JsResult<bool> {
        self.unlazy(id);
        if self.obj(id).indexed() && key.as_array_index().is_some() {
            // No indexed setter: index keys cannot be defined.
            return Ok(false);
        }
        match &self.obj(id).kind {
            ObjectKind::Proxy { .. } | ObjectKind::Array { .. } | ObjectKind::TypedArray(_) | ObjectKind::MappedArguments(_) | ObjectKind::ModuleNamespace(_) => {
                return self.define_own_desc(id, key, crate::descriptor::PropDesc::from_property(&prop));
            }
            _ => {}
        }
        let existing = self.get_own_property(id, &key);
        if let Some(ex) = &existing {
            if !ex.configurable() {
                // Only allowed: same accessor/data kind, writable→non-writable, same value.
                if prop.is_accessor() != ex.is_accessor() {
                    return Ok(false);
                }
                if prop.configurable() || (prop.enumerable() != ex.enumerable()) {
                    return Ok(false);
                }
                if ex.is_accessor() {
                    let same = |a: Option<Value>, b: Option<Value>| match (a, b) {
                        (None, None) => true,
                        (Some(x), Some(y)) => self.same_value(&x, &y),
                        _ => false,
                    };
                    if !same(prop.getter_cloned(), ex.getter_cloned()) || !same(prop.setter(), ex.setter()) {
                        return Ok(false);
                    }
                }
                if !ex.is_accessor() && !ex.writable() {
                    if prop.writable() {
                        return Ok(false);
                    }
                    if !self.same_value(&prop.value, &ex.value) {
                        return Ok(false);
                    }
                }
            }
        } else if !self.obj(id).extensible() {
            return Ok(false);
        }
        self.obj_mut(id).props.insert(key, prop);
        Ok(true)
    }

    pub fn delete_property(&mut self, id: ObjectId, key: &PropertyKey) -> JsResult<bool> {
        if matches!(self.obj(id).kind, ObjectKind::ModuleNamespace(Some(_))) {
            self.namespace_ensure_evaluated(id, Some(key))?;
        }
        if let ObjectKind::Proxy { .. } = &self.obj(id).kind {
            return self.proxy_delete(id, key);
        }
        if let ObjectKind::TypedArray(t) = &self.obj(id).kind {
            if let Some(n) = crate::builtins::typed_array::canonical_numeric_index(key) {
                return Ok(crate::builtins::typed_array::ta_valid_index(self, t, n).is_none());
            }
        }
        if self.obj(id).indexed() {
            if let Some(i) = key.as_array_index() {
                return Ok(self.obj(id).indexed_item(i).is_none());
            }
        }
        self.unlazy(id);
        let obj = self.obj_mut(id);
        if let ObjectKind::Array { elements, .. } = &mut obj.kind {
            if let Some(i) = key.as_array_index() {
                if (i as usize) < elements.len() && !elements[i as usize].is_empty() {
                    if i as usize == elements.len() - 1 {
                        elements.pop();
                    } else {
                        elements[i as usize] = Value::Empty;
                    }
                    obj.props.remove(key);
                    return Ok(true);
                }
            } else if let PropertyKey::String(s) = key {
                if s.eq_str("length") {
                    return Ok(false);
                }
            }
        }
        if let ObjectKind::String(s) = &obj.kind {
            if let Some(i) = key.as_array_index() {
                if (i as usize) < s.len() {
                    return Ok(false);
                }
            }
            if let PropertyKey::String(k) = key {
                if k.eq_str("length") {
                    return Ok(false);
                }
            }
        }
        match obj.props.get(key) {
            Some(p) if !p.configurable() => Ok(false),
            Some(_) => {
                obj.props.remove(key);
                if let ObjectKind::MappedArguments(_) = &obj.kind {
                    self.unmap_arg(id, key);
                }
                Ok(true)
            }
            None => Ok(true),
        }
    }

    pub fn has_property(&mut self, id: ObjectId, key: &PropertyKey) -> JsResult<bool> {
        let mut cur = Some(id);
        while let Some(c) = cur {
            if matches!(self.obj(c).kind, ObjectKind::ModuleNamespace(Some(_))) {
                self.namespace_ensure_evaluated(c, Some(key))?;
            }
            if let ObjectKind::Proxy { .. } = &self.obj(c).kind {
                return self.proxy_has(c, key);
            }
            if let ObjectKind::TypedArray(t) = &self.obj(c).kind {
                if let Some(n) = crate::builtins::typed_array::canonical_numeric_index(key) {
                    return Ok(crate::builtins::typed_array::ta_valid_index(self, t, n).is_some());
                }
            }
            self.unlazy_for(c, key);
            if self.has_own_property(c, key) {
                return Ok(true);
            }
            cur = self.obj(c).proto;
        }
        Ok(false)
    }

    /// Own property keys in spec order (indices, strings, symbols).
    pub fn own_keys(&mut self, id: ObjectId) -> JsResult<Vec<PropertyKey>> {
        if matches!(self.obj(id).kind, ObjectKind::ModuleNamespace(Some(_))) {
            self.namespace_ensure_evaluated(id, None)?;
        }
        if let ObjectKind::Proxy { .. } = &self.obj(id).kind {
            return self.proxy_own_keys(id);
        }
        self.unlazy(id);
        let obj = self.obj(id);
        let mut out = Vec::new();
        match &obj.kind {
            ObjectKind::Array { elements, .. } => {
                for (i, v) in elements.iter().enumerate() {
                    if !v.is_empty() {
                        out.push(PropertyKey::index(i as u32));
                    }
                }
            }
            ObjectKind::String(s) => {
                for i in 0..s.len() {
                    out.push(PropertyKey::index(i as u32));
                }
            }
            ObjectKind::TypedArray(t) => {
                for i in 0..crate::builtins::typed_array::typed_array_length(self, t) {
                    out.push(PropertyKey::index(i as u32));
                }
            }
            ObjectKind::Host(_) if obj.indexed() => {
                for i in 0..obj.indexed_len() {
                    out.push(PropertyKey::index(i));
                }
            }
            _ => {}
        }
        let mut rest = obj.props.keys();
        if matches!(obj.kind, ObjectKind::ModuleNamespace(_)) {
            rest.sort_by(|left, right| match (left, right) {
                (PropertyKey::String(left), PropertyKey::String(right)) => left.as_units().cmp(right.as_units()),
                (PropertyKey::String(_), PropertyKey::Symbol(_)) => std::cmp::Ordering::Less,
                (PropertyKey::Symbol(_), PropertyKey::String(_)) => std::cmp::Ordering::Greater,
                _ => std::cmp::Ordering::Equal,
            });
            return Ok(rest);
        }
        if !out.is_empty() {
            // merge indices from props (sparse) in order
            let (sparse_idx, others): (Vec<PropertyKey>, Vec<PropertyKey>) = rest.into_iter().partition(|k| k.as_array_index().is_some());
            let mut all_idx: Vec<u32> = out.iter().chain(sparse_idx.iter()).filter_map(|k| k.as_array_index()).collect();
            all_idx.sort_unstable();
            all_idx.dedup();
            out = all_idx.into_iter().map(PropertyKey::index).collect();
            rest = others;
        }
        if matches!(obj.kind, ObjectKind::Array { .. }) {
            out.push(crate::value::names::length());
            rest.retain(|k| !matches!(k, PropertyKey::String(s) if s.eq_str("length")));
        }
        if matches!(obj.kind, ObjectKind::String(_)) {
            out.push(crate::value::names::length());
        }
        // private symbols are hidden
        rest.retain(|k| !matches!(k, PropertyKey::Symbol(s) if self.is_private_symbol(*s)));
        if out.is_empty() {
            return Ok(rest);
        }
        out.append(&mut rest);
        Ok(out)
    }

    /// Own enumerable string keys (for `Object.keys`, for-in, spread).
    pub fn own_enumerable_string_keys(&mut self, id: ObjectId) -> JsResult<Vec<PropertyKey>> {
        let keys = self.own_keys(id)?;
        let mut out = Vec::new();
        for k in keys {
            if k.is_symbol() {
                continue;
            }
            let enumerable = if let ObjectKind::Proxy { .. } | ObjectKind::ModuleNamespace(_) = &self.obj(id).kind {
                match self.get_own_property_any(id, &k)? {
                    Some(p) => p.enumerable(),
                    None => false,
                }
            } else {
                self.get_own_property(id, &k).map(|p| p.enumerable()).unwrap_or(false)
            };
            if enumerable {
                out.push(k);
            }
        }
        Ok(out)
    }

    // ---------------------------------------------------------- proxies
    // (the Proxy internal methods live in descriptor.rs)

    /// Resolve the own property of any object kind including proxies.
    pub fn get_own_property_any(&mut self, id: ObjectId, key: &PropertyKey) -> JsResult<Option<Property>> {
        match &self.obj(id).kind {
            ObjectKind::Proxy { .. } => return self.proxy_get_own_property(id, key),
            ObjectKind::ModuleNamespace(_) => return self.namespace_get_own(id, key),
            _ => {}
        }
        self.unlazy_for(id, key);
        Ok(self.get_own_property(id, key))
    }

    // ------------------------------------------------------ descriptors

    pub fn to_property_descriptor(&mut self, v: Value) -> JsResult<Property> {
        let id = match v.v() {
            V::Object(id) => id,
            _ => return self.type_error("Property description must be an object"),
        };
        let has = |r: &mut Realm, k: &str| r.has_property(id, &PropertyKey::str(k));
        let mut flags = 0u8;
        if has(self, "enumerable")? && self.get_str(Value::Object(id), "enumerable").map(|v| self.to_boolean(&v))? {
            flags |= ENUMERABLE;
        }
        if has(self, "configurable")? && self.get_str(Value::Object(id), "configurable").map(|v| self.to_boolean(&v))? {
            flags |= CONFIGURABLE;
        }
        let has_get = has(self, "get")?;
        let has_set = has(self, "set")?;
        if has_get || has_set {
            if has(self, "value")? || has(self, "writable")? {
                return self.type_error("Invalid property descriptor. Cannot both specify accessors and a value or writable attribute");
            }
            let g = if has_get { self.get_str(Value::Object(id), "get")? } else { Value::Undefined };
            let s = if has_set { self.get_str(Value::Object(id), "set")? } else { Value::Undefined };
            if !g.is_undefined() && !self.is_callable(&g) {
                return self.type_error("Getter must be a function");
            }
            if !s.is_undefined() && !self.is_callable(&s) {
                return self.type_error("Setter must be a function");
            }
            let g = if g.is_undefined() { None } else { Some(g) };
            let s = if s.is_undefined() { None } else { Some(s) };
            return Ok(Property::accessor(g, s, flags));
        }
        if has(self, "writable")? && self.get_str(Value::Object(id), "writable").map(|v| self.to_boolean(&v))? {
            flags |= WRITABLE;
        }
        let value = if has(self, "value")? { self.get_str(Value::Object(id), "value")? } else { Value::Undefined };
        Ok(Property::data(value, flags))
    }

    /// Like `to_property_descriptor` but merges with an existing property
    /// for fields the descriptor leaves out (defineProperty semantics).
    pub fn to_property_descriptor_merged(&mut self, v: Value, existing: Option<&Property>) -> JsResult<Property> {
        let id = match v.v() {
            V::Object(id) => id,
            _ => return self.type_error("Property description must be an object"),
        };
        let has_enum = self.has_property(id, &PropertyKey::str("enumerable"))?;
        let has_conf = self.has_property(id, &PropertyKey::str("configurable"))?;
        let has_writ = self.has_property(id, &PropertyKey::str("writable"))?;
        let has_value = self.has_property(id, &PropertyKey::str("value"))?;
        let has_get = self.has_property(id, &PropertyKey::str("get"))?;
        let has_set = self.has_property(id, &PropertyKey::str("set"))?;
        let mut p = self.to_property_descriptor(v)?;
        if let Some(ex) = existing {
            if !has_enum && ex.enumerable() {
                p.flags |= ENUMERABLE;
            }
            if !has_conf && ex.configurable() {
                p.flags |= CONFIGURABLE;
            }
            if !(has_get || has_set) {
                if ex.is_accessor() && !has_value && !has_writ {
                    p.flags |= ACCESSOR;
                    p.flags &= !WRITABLE;
                    p.set_getter(ex.getter_cloned());
                    p.set_setter(ex.setter_cloned());
                } else {
                    if !has_writ && ex.writable() && !ex.is_accessor() {
                        p.flags |= WRITABLE;
                    }
                    if !has_value && !ex.is_accessor() {
                        p.value = ex.value.clone();
                    }
                }
            } else {
                if !has_get && ex.is_accessor() {
                    p.set_getter(ex.getter_cloned());
                }
                if !has_set && ex.is_accessor() {
                    p.set_setter(ex.setter_cloned());
                }
            }
        }
        Ok(p)
    }

    pub fn from_property_descriptor(&mut self, p: &Property) -> Value {
        let o = self.new_object();
        if p.is_accessor() {
            self.define_property(o, "get", p.getter_cloned().unwrap_or(Value::Undefined), ALL);
            self.define_property(o, "set", p.setter_cloned().unwrap_or(Value::Undefined), ALL);
        } else {
            self.define_property(o, "value", p.value.clone(), ALL);
            self.define_property(o, "writable", Value::Bool(p.writable()), ALL);
        }
        self.define_property(o, "enumerable", Value::Bool(p.enumerable()), ALL);
        self.define_property(o, "configurable", Value::Bool(p.configurable()), ALL);
        Value::Object(o)
    }

    // ------------------------------------------------------- conversions

    pub fn to_primitive(&mut self, v: Value, hint: Hint) -> JsResult<Value> {
        match v.v() {
            V::Object(id) => self.holding([&v], |r| r.object_to_primitive(id, hint)),
            other => Ok(other.to_value()),
        }
    }

    fn object_to_primitive(&mut self, id: ObjectId, hint: Hint) -> JsResult<Value> {
        if let Some(exotic) = self.get_method(Value::Object(id), PropertyKey::Symbol(SYM_TO_PRIMITIVE))? {
            let h = match hint {
                Hint::Default => "default",
                Hint::Number => "number",
                Hint::String => "string",
            };
            let r = self.call(exotic, Value::Object(id), &[Value::str(h)])?;
            if r.is_object() {
                return self.type_error("Cannot convert object to primitive value");
            }
            return Ok(r);
        }
        let order: [&str; 2] = if hint == Hint::String { ["toString", "valueOf"] } else { ["valueOf", "toString"] };
        for name in order {
            let m = self.get_str(Value::Object(id), name)?;
            if self.is_callable(&m) {
                let r = self.call(m, Value::Object(id), &[])?;
                if !r.is_object() {
                    return Ok(r);
                }
            }
        }
        self.type_error("Cannot convert object to primitive value")
    }

    pub fn to_number(&mut self, v: Value) -> JsResult<f64> {
        Ok(match v.v() {
            V::Undefined | V::Empty => f64::NAN,
            V::Null => 0.0,
            V::Bool(b) => {
                if b {
                    1.0
                } else {
                    0.0
                }
            }
            V::Number(n) => n,
            V::String(s) => string_to_number(&s),
            V::Symbol(_) => return self.type_error("Cannot convert a Symbol value to a number"),
            V::BigInt(_) => return self.type_error("Cannot convert a BigInt value to a number"),
            V::Object(_) => {
                let p = self.to_primitive(v, Hint::Number)?;
                return self.to_number(p);
            }
        })
    }

    /// ToNumeric: Number or BigInt.
    pub fn to_numeric(&mut self, v: Value) -> JsResult<Value> {
        let p = self.to_primitive(v, Hint::Number)?;
        if let V::BigInt(_) = p.v() {
            return Ok(p);
        }
        Ok(Value::Number(self.to_number(p)?))
    }

    pub fn to_string(&mut self, v: Value) -> JsResult<JsStr> {
        Ok(match v.v() {
            V::Undefined | V::Empty => JsStr::new("undefined"),
            V::Null => JsStr::new("null"),
            V::Bool(b) => JsStr::new(if b { "true" } else { "false" }),
            V::Number(n) if n >= 0.0 && n < 65536.0 && n == (n as u32) as f64 && !(n == 0.0 && n.is_sign_negative()) => JsStr::from_index(n as u32),
            V::Number(n) => JsStr::new(&number_to_string(n)),
            V::String(s) => s.clone(),
            V::Symbol(_) => return self.type_error("Cannot convert a Symbol value to a string"),
            V::BigInt(b) => JsStr::new(&b.to_string_radix(10)),
            V::Object(_) => {
                let p = self.to_primitive(v, Hint::String)?;
                return self.to_string(p);
            }
        })
    }

    pub fn to_rust_string(&mut self, v: Value) -> JsResult<String> {
        Ok(self.to_string(v)?.to_rust_string())
    }

    pub fn to_boolean(&self, v: &Value) -> bool {
        v.truthy() && !self.is_htmldda(v)
    }

    /// Mark `id` as an [[IsHTMLDDA]] object (Annex B: `document.all`).
    pub fn make_htmldda(&mut self, id: ObjectId) {
        self.obj_mut(id).set_htmldda(true);
        HTMLDDA_EXISTS.with(|e| e.set(true));
    }

    /// `v` is an [[IsHTMLDDA]] object (cheap when the thread has none).
    #[inline]
    pub fn is_htmldda(&self, v: &Value) -> bool {
        match v.as_object() {
            Some(o) if HTMLDDA_EXISTS.with(|e| e.get()) => self.heap.try_get(o).map(|x| x.htmldda()).unwrap_or(false),
            _ => false,
        }
    }

    pub fn to_object(&mut self, v: Value) -> JsResult<ObjectId> {
        Ok(match v.v() {
            V::Object(id) => id,
            V::Undefined | V::Null | V::Empty => return self.type_error("Cannot convert undefined or null to object"),
            V::Bool(b) => {
                let p = self.intrinsics.boolean_proto;
                self.alloc(Object::new(Some(p), ObjectKind::Boolean(b)))
            }
            V::Number(n) => {
                let p = self.intrinsics.number_proto;
                self.alloc(Object::new(Some(p), ObjectKind::Number(n)))
            }
            V::String(s) => {
                let p = self.intrinsics.string_proto;
                self.alloc(Object::new(Some(p), ObjectKind::String(s.clone())))
            }
            V::Symbol(s) => {
                let p = self.intrinsics.symbol_proto;
                self.alloc(Object::new(Some(p), ObjectKind::Symbol(s)))
            }
            V::BigInt(b) => {
                let p = self.intrinsics.bigint_proto;
                self.alloc(Object::new(Some(p), ObjectKind::BigInt(Rc::new(b.clone()))))
            }
        })
    }

    pub fn to_property_key(&mut self, v: Value) -> JsResult<PropertyKey> {
        Ok(match v.v() {
            V::String(s) => PropertyKey::String(s.clone()),
            V::Symbol(s) => PropertyKey::Symbol(s),
            V::Number(n) => {
                if n >= 0.0 && n < 4294967295.0 && n.fract() == 0.0 {
                    PropertyKey::index(n as u32)
                } else {
                    PropertyKey::String(JsStr::new(&number_to_string(n)))
                }
            }
            V::Object(_) => {
                let p = self.to_primitive(v, Hint::String)?;
                return self.to_property_key(p);
            }
            other => PropertyKey::String(self.to_string(other.to_value())?),
        })
    }

    pub fn to_length(&mut self, v: Value) -> JsResult<usize> {
        let n = to_integer(self.to_number(v)?);
        if n <= 0.0 {
            return Ok(0);
        }
        Ok(n.min(9007199254740991.0) as usize)
    }

    pub fn to_integer_or_infinity(&mut self, v: Value) -> JsResult<f64> {
        Ok(to_integer(self.to_number(v)?))
    }

    pub fn to_index(&mut self, v: Value) -> JsResult<usize> {
        if v.is_undefined() {
            return Ok(0);
        }
        let n = to_integer(self.to_number(v)?);
        if n < 0.0 || n > 9007199254740991.0 {
            return self.range_error("Invalid index");
        }
        Ok(n as usize)
    }

    pub fn to_int32(&mut self, v: Value) -> JsResult<i32> {
        Ok(to_int32(self.to_number(v)?))
    }

    pub fn to_uint32(&mut self, v: Value) -> JsResult<u32> {
        Ok(to_uint32(self.to_number(v)?))
    }

    /// Relative index helper used by slice/splice/at: resolves negative
    /// indices against `len`, clamping to `[0, len]`.
    pub fn relative_index(&mut self, v: Value, len: usize, default: usize) -> JsResult<usize> {
        if v.is_undefined() {
            return Ok(default);
        }
        let n = to_integer(self.to_number(v)?);
        Ok(if n < 0.0 { (len as f64 + n).max(0.0) as usize } else { n.min(len as f64) as usize })
    }

    // ---------------------------------------------------------- equality

    pub fn strict_equals(&self, a: &Value, b: &Value) -> bool {
        match (a.v(), b.v()) {
            (V::Undefined, V::Undefined) | (V::Null, V::Null) => true,
            (V::Empty, V::Empty) | (V::Empty, V::Undefined) | (V::Undefined, V::Empty) => true,
            (V::Bool(x), V::Bool(y)) => x == y,
            (V::Number(x), V::Number(y)) => x == y,
            (V::String(x), V::String(y)) => x == y,
            (V::Symbol(x), V::Symbol(y)) => x == y,
            (V::BigInt(x), V::BigInt(y)) => x == y,
            (V::Object(x), V::Object(y)) => x == y,
            _ => false,
        }
    }

    pub fn same_value(&self, a: &Value, b: &Value) -> bool {
        match (a.v(), b.v()) {
            (V::Number(x), V::Number(y)) => {
                if x.is_nan() && y.is_nan() {
                    return true;
                }
                if x == 0.0 && y == 0.0 {
                    return x.is_sign_negative() == y.is_sign_negative();
                }
                x == y
            }
            _ => self.strict_equals(a, b),
        }
    }

    pub fn same_value_zero(&self, a: &Value, b: &Value) -> bool {
        match (a.v(), b.v()) {
            (V::Number(x), V::Number(y)) if x.is_nan() && y.is_nan() => true,
            _ => self.strict_equals(a, b),
        }
    }

    pub fn loose_equals(&mut self, a: Value, b: Value) -> JsResult<bool> {
        match (a.v(), b.v()) {
            (V::Undefined | V::Null | V::Empty, V::Undefined | V::Null | V::Empty) => Ok(true),
            (V::Undefined | V::Null | V::Empty, V::Object(_)) => Ok(self.is_htmldda(&b)),
            (V::Object(_), V::Undefined | V::Null | V::Empty) => Ok(self.is_htmldda(&a)),
            (V::Undefined | V::Null | V::Empty, _) | (_, V::Undefined | V::Null | V::Empty) => Ok(false),
            (V::Number(_), V::String(s)) => {
                let n = string_to_number(s);
                Ok(a.as_number() == Some(n))
            }
            (V::String(s), V::Number(_)) => {
                let n = string_to_number(s);
                Ok(b.as_number() == Some(n))
            }
            (V::BigInt(x), V::Number(y)) | (V::Number(y), V::BigInt(x)) => Ok(x.eq_f64(y)),
            (V::BigInt(x), V::String(s)) | (V::String(s), V::BigInt(x)) => Ok(BigInt::parse(&s.to_rust_string()).map(|b| b == *x).unwrap_or(false)),
            (V::Bool(x), _) => {
                let n = if x { 1.0 } else { 0.0 };
                self.loose_equals(Value::Number(n), b)
            }
            (_, V::Bool(y)) => {
                let n = if y { 1.0 } else { 0.0 };
                self.loose_equals(a, Value::Number(n))
            }
            (V::Object(_), V::Object(_)) => Ok(self.strict_equals(&a, &b)),
            (V::Object(_), _) => {
                let p = self.to_primitive(a, Hint::Default)?;
                self.loose_equals(p, b)
            }
            (_, V::Object(_)) => {
                let p = self.to_primitive(b, Hint::Default)?;
                self.loose_equals(a, p)
            }
            _ => Ok(self.strict_equals(&a, &b)),
        }
    }

    pub fn instance_of(&mut self, v: Value, target: Value) -> JsResult<bool> {
        if !target.is_object() {
            return self.type_error("Right-hand side of 'instanceof' is not an object");
        }
        if let Some(h) = self.holding([&v, &target], |r| r.get_method(target.clone(), PropertyKey::Symbol(SYM_HAS_INSTANCE)))? {
            // %Function.prototype[@@hasInstance]% of this realm (the usual
            // case): its steps without the native call.
            if let Some(ObjectKind::Native(n)) = h.as_object().and_then(|id| self.heap.try_get(id)).map(|o| &o.kind) {
                if n.func as usize == crate::builtins::function::has_instance as usize && n.realm == self.current_realm {
                    return self.ordinary_has_instance(target, v);
                }
            }
            let r = self.call(h, target, &[v])?;
            return Ok(self.to_boolean(&r));
        }
        if !self.is_callable(&target) {
            return self.type_error("Right-hand side of 'instanceof' is not callable");
        }
        self.ordinary_has_instance(target, v)
    }

    pub fn ordinary_has_instance(&mut self, c: Value, v: Value) -> JsResult<bool> {
        if !self.is_callable(&c) {
            return Ok(false);
        }
        let cid = c.as_object().unwrap();
        if let ObjectKind::Bound(b) = &self.obj(cid).kind {
            let t = Value::Object(b.target);
            return self.instance_of(v, t);
        }
        let mut o = match v.v() {
            V::Object(o) => o,
            _ => return Ok(false),
        };
        let proto = self.holding([&v], |r| r.get_str(c, "prototype"))?;
        let proto = match proto.v() {
            V::Object(p) => p,
            _ => return self.type_error("Function has non-object prototype in instanceof check"),
        };
        loop {
            let next = match &self.obj(o).kind {
                ObjectKind::Proxy { .. } => self.holding([&Value::Object(proto)], |r| r.proxy_get_prototype_of(o))?,
                _ => self.obj(o).proto,
            };
            match next {
                None => return Ok(false),
                Some(p) => {
                    if p == proto {
                        return Ok(true);
                    }
                    o = p;
                }
            }
        }
    }

    pub fn type_of(&self, v: &Value) -> &'static str {
        match v.v() {
            V::Object(_) if self.is_htmldda(v) => "undefined",
            V::Object(o) => {
                if self.is_callable(v) {
                    "function"
                } else {
                    let _ = o;
                    "object"
                }
            }
            other => other.type_of(),
        }
    }

    // ---------------------------------------------------------- iteration

    /// GetIterator: returns (iterator, next method).
    pub fn get_iterator(&mut self, v: Value) -> JsResult<(Value, Value)> {
        let method = self.holding([&v], |r| r.get_method(v.clone(), PropertyKey::Symbol(SYM_ITERATOR)))?;
        let method = match method {
            Some(m) => m,
            None => {
                let d = self.describe_for_error(&v);
                return self.type_error(&format!("{} is not iterable", d));
            }
        };
        self.get_iterator_from_method(v, method)
    }

    /// GetIteratorFromMethod: (iterator, next method).
    pub fn get_iterator_from_method(&mut self, v: Value, method: Value) -> JsResult<(Value, Value)> {
        let it = self.call(method, v, &[])?;
        if !it.is_object() {
            return self.type_error("Result of the Symbol.iterator method is not an object");
        }
        // `next` can be a getter that runs script: the iterator is held here only.
        let mark = self.native_roots.len();
        self.native_roots.push(it.clone());
        let next = self.get_str(it.clone(), "next");
        self.native_roots.truncate(mark);
        Ok((it, next?))
    }

    pub fn get_async_iterator(&mut self, v: Value) -> JsResult<(Value, Value)> {
        let method = self.holding([&v], |r| r.get_method(v.clone(), PropertyKey::Symbol(SYM_ASYNC_ITERATOR)))?;
        match method {
            Some(m) => {
                let it = self.call(m, v, &[])?;
                if !it.is_object() {
                    return self.type_error("Result of the Symbol.asyncIterator method is not an object");
                }
                let next = self.holding([&it], |r| r.get_str(it.clone(), "next"))?;
                Ok((it, next))
            }
            None => {
                // Wrap a sync iterator.
                let (it, next) = self.get_iterator(v)?;
                let wrapped = crate::builtins::iterator::create_async_from_sync_iterator(self, it, next);
                let next = self.get_str(wrapped.clone(), "next")?;
                Ok((wrapped, next))
            }
        }
    }

    /// IteratorStep: Some(value) or None when done.
    pub fn iterator_step(&mut self, it: &Value, next: &Value) -> JsResult<Option<Value>> {
        if let Some(r) = crate::builtins::iterator::fast_step(self, it, next) {
            return r;
        }
        let r = self.call(next.clone(), it.clone(), &[])?;
        if !r.is_object() {
            return self.type_error("Iterator result is not an object");
        }
        // `done` and `value` can be getters that run script (and collect, when the caller is `gc_safe`):
        // the result object is held here only.
        let mark = self.native_roots.len();
        self.native_roots.push(r.clone());
        let step = (|| {
            let done = self.get_str(r.clone(), "done").map(|v| self.to_boolean(&v))?;
            if done {
                return Ok(None);
            }
            Ok(Some(self.get_str(r.clone(), "value")?))
        })();
        self.native_roots.truncate(mark);
        step
    }

    pub fn iterator_close(&mut self, it: &Value) -> JsResult<()> {
        let ret = self.holding([it], |r| r.get_method(it.clone(), PropertyKey::str("return")))?;
        if let Some(r) = ret {
            let v = self.call(r, it.clone(), &[])?;
            if !v.is_object() {
                return self.type_error("Iterator result is not an object");
            }
        }
        Ok(())
    }

    /// Step through an iterable, calling `f` with each value and its
    /// index. When `f` fails the iterator is closed (IfAbruptCloseIterator:
    /// errors from `return` are dropped) and `f`'s error is returned.
    pub fn for_each_iterated(&mut self, iterable: Value, f: impl FnMut(&mut Realm, Value, usize) -> JsResult<()>) -> JsResult<()> {
        let (it, next) = self.get_iterator(iterable)?;
        self.for_each_step(it, next, f)
    }

    /// [`Self::for_each_iterated`] over an iterator already obtained.
    pub fn for_each_step(&mut self, it: Value, next: Value, mut f: impl FnMut(&mut Realm, Value, usize) -> JsResult<()>) -> JsResult<()> {
        let mut i = 0;
        while let Some(v) = self.iterator_step(&it, &next)? {
            if let Err(e) = f(self, v, i) {
                if !self.terminating {
                    // Closing the iterator runs script (a generator's `finally`, a user `return()`) while the
                    // error is held here only.
                    let mark = self.native_roots.len();
                    self.native_roots.push(e.clone());
                    #[cfg(test)]
                    self.test_collect_here(7);
                    let _ = self.iterator_close(&it);
                    self.native_roots.truncate(mark);
                }
                return Err(e);
            }
            i += 1;
        }
        Ok(())
    }

    /// Collect an iterable into a Vec (fast path for plain arrays).
    pub fn iterate_to_vec(&mut self, v: Value) -> JsResult<Vec<Value>> {
        if let V::Object(id) = v.v() {
            if let ObjectKind::Array { elements, length } = &self.obj(id).kind {
                // Only when the array iterator is untouched.
                let proto_ok = self.obj(id).proto == Some(self.intrinsics.array_proto) && !self.obj(id).props.contains(&PropertyKey::Symbol(SYM_ITERATOR));
                if proto_ok && self.array_iterator_pristine() && *length as usize == elements.len() {
                    return Ok(elements.iter().map(|e| if e.is_empty() { Value::Undefined } else { e.clone() }).collect());
                }
            }
        }
        let (it, next) = self.get_iterator(v)?;
        self.holding([&it, &next], |r| r.collect_iterator(&it, &next))
    }

    /// The remaining values of an iterator. They are GC roots while the
    /// iterator runs (its `next` may be JavaScript that collects).
    pub fn collect_iterator(&mut self, it: &Value, next: &Value) -> JsResult<Vec<Value>> {
        let mark = self.native_roots.len();
        let r = (|| {
            while let Some(x) = self.iterator_step(it, next)? {
                if self.native_roots.len() - mark >= MAX_LIST_LENGTH {
                    return Err(self.out_of_memory());
                }
                self.native_roots.push(x);
            }
            Ok(())
        })();
        let out = self.native_roots.split_off(mark);
        r.map(|_| out)
    }

    /// Where `Array.prototype[Symbol.iterator]` and
    /// `%ArrayIteratorPrototype%.next` are, for the running realm, while no
    /// prototype involved changes its keys.
    fn array_iteration(&mut self) -> Option<ArrayIteration> {
        let (ap, epoch) = (self.intrinsics.array_proto, crate::shape::proto_epoch());
        let c = self.array_iteration;
        if c.epoch == epoch && c.array_proto == ap.0 && epoch != 0 {
            return Some(c);
        }
        self.find_array_iteration()
    }

    #[inline(never)]
    fn find_array_iteration(&mut self) -> Option<ArrayIteration> {
        let ap = self.intrinsics.array_proto;
        let aip = self.intrinsics.array_iterator_proto;
        let values = *self.intrinsics.others.get("ArrayProtoValues")?;
        let next = *self.intrinsics.others.get("ArrayIteratorProtoNext")?;
        // First: from here on, a change of their keys moves the epoch.
        self.obj(ap).props.mark_in_chain();
        let mut no_return = true;
        let mut cur = Some(aip);
        while let Some(c) = cur {
            let o = self.obj(c);
            o.props.mark_in_chain();
            no_return &= matches!(o.kind, ObjectKind::Ordinary) && !o.props.contains(&PropertyKey::str("return"));
            cur = o.proto;
        }
        let epoch = crate::shape::cacheable_epoch()?;
        let c = ArrayIteration {
            epoch,
            array_proto: ap.0,
            values_slot: self.obj(ap).props.find_slot(&PropertyKey::Symbol(SYM_ITERATOR))?,
            values,
            next_slot: self.obj(aip).props.find_slot(&PropertyKey::str("next"))?,
            next,
            no_return,
        };
        self.array_iteration = c;
        Some(c)
    }

    /// Is `v` an array that iterates the built-in way, so that stepping an
    /// index over it cannot be told from making and stepping its iterator?
    /// (The `next` method is read once, when the iteration starts; the
    /// `return` of the iterator only when it is closed.)
    pub(crate) fn iterates_by_index(&mut self, v: &Value) -> bool {
        let Some(id) = v.as_object() else { return false };
        let o = self.obj(id);
        if !matches!(o.kind, ObjectKind::Array { .. }) || o.proto != Some(self.intrinsics.array_proto) {
            return false;
        }
        if !o.props.is_empty() && o.props.contains(&PropertyKey::Symbol(SYM_ITERATOR)) {
            return false;
        }
        let Some(c) = self.array_iteration() else { return false };
        let is = |r: &Realm, o: ObjectId, slot: u32, f: ObjectId| r.obj(o).props.slot(slot).is_some_and(|p| !p.is_accessor() && p.value.as_object() == Some(f));
        is(self, self.intrinsics.array_proto, c.values_slot, c.values) && is(self, self.intrinsics.array_iterator_proto, c.next_slot, c.next)
    }

    /// One step at `index` of an array iterated by index.
    pub(crate) fn index_step(&mut self, array: &Value, index: f64) -> JsResult<Option<Value>> {
        let i = index as u32;
        if let Some(ObjectKind::Array { elements, length }) = array.as_object().map(|id| &self.obj(id).kind) {
            if i >= *length {
                return Ok(None);
            }
            if let Some(v) = elements.get(i as usize) {
                if !v.is_empty() {
                    return Ok(Some(v.clone()));
                }
            }
        }
        self.get(array.clone(), PropertyKey::index(i)).map(Some)
    }

    /// [`Realm::iterator_step`] of what `Op::GetIteratorReg` gave; `next`
    /// moves on when it is an index.
    pub(crate) fn step_reg(&mut self, it: &Value, next: &Value) -> JsResult<Option<(Value, Option<Value>)>> {
        if let Some(i) = next.as_number() {
            return Ok(self.index_step(it, i)?.map(|v| (v, Some(Value::Number(i + 1.0)))));
        }
        Ok(self.iterator_step(it, next)?.map(|v| (v, None)))
    }

    /// [`Realm::collect_iterator`] of what `Op::GetIteratorReg` gave.
    pub(crate) fn collect_reg(&mut self, it: &Value, next: &Value) -> JsResult<Vec<Value>> {
        let Some(mut i) = next.as_number() else { return self.collect_iterator(it, next) };
        let mark = self.native_roots.len();
        let r = loop {
            match self.index_step(it, i) {
                Ok(Some(_)) if self.native_roots.len() - mark >= MAX_LIST_LENGTH => break Err(self.out_of_memory()),
                Ok(Some(v)) => self.native_roots.push(v),
                Ok(None) => break Ok(()),
                Err(e) => break Err(e),
            }
            i += 1.0;
        };
        let out = self.native_roots.split_off(mark);
        r.map(|()| out)
    }

    /// [`Realm::iterator_close`] of what `Op::GetIteratorReg` gave.
    pub(crate) fn close_reg(&mut self, it: &Value, next: &Value) -> JsResult<()> {
        let Some(i) = next.as_number() else { return self.iterator_close(it) };
        // (Undefined: closed already, see `ExitCtx::IterClose`.)
        if !it.is_object() || self.array_iteration().is_some_and(|c| c.no_return) {
            return Ok(());
        }
        // Somebody gave the iterators of arrays a `return`: make the one
        // it is called on.
        let proto = self.intrinsics.array_iterator_proto;
        let it = Value::Object(self.alloc(Object::new(Some(proto), ObjectKind::ArrayIterator { target: it.clone(), index: i as u32, kind: 1 })));
        let mark = self.native_roots.len();
        self.native_roots.push(it.clone());
        let r = self.iterator_close(&it);
        self.native_roots.truncate(mark);
        r
    }

    pub(crate) fn array_iterator_pristine(&self) -> bool {
        // Cheap check: Array.prototype[Symbol.iterator] is still the intrinsic function.
        let values_ok = match self.intrinsics.others.get("ArrayProtoValues") {
            Some(orig) => self.obj(self.intrinsics.array_proto).props.get(&PropertyKey::Symbol(SYM_ITERATOR)).map(|p| p.value.as_object() == Some(*orig)).unwrap_or(false),
            None => false,
        };
        // ... and %ArrayIteratorPrototype%.next too.
        values_ok
            && match self.intrinsics.others.get("ArrayIteratorProtoNext") {
                Some(orig) => self.obj(self.intrinsics.array_iterator_proto).props.get(&PropertyKey::str("next")).map(|p| p.value.as_object() == Some(*orig)).unwrap_or(false),
                None => true,
            }
    }

    pub fn create_iter_result(&mut self, value: Value, done: bool) -> Value {
        let o = self.new_object();
        self.define_property(o, names::value(), value, ALL);
        self.define_property(o, names::done(), Value::Bool(done), ALL);
        Value::Object(o)
    }

    pub fn create_list_from_array_like(&mut self, v: Value) -> JsResult<Vec<Value>> {
        let id = match v.v() {
            V::Object(id) => id,
            _ => return self.type_error("CreateListFromArrayLike called on non-object"),
        };
        if let ObjectKind::Array { elements, length } = &self.obj(id).kind {
            // Holes read through the prototype chain (or an own accessor).
            if *length as usize == elements.len() && !elements.iter().any(|e| e.is_empty()) {
                return Ok(elements.clone());
            }
        }
        let len = self.get_str(Value::Object(id), "length")?;
        let len = self.to_length(len)?;
        if len > MAX_ARGUMENTS {
            return self.range_error("Too many arguments in function call");
        }
        if self.no_index_properties(id) {
            // `{length: n}`: every element reads as undefined.
            return Ok(vec![Value::Undefined; len]);
        }
        // The list is invisible to the collector while getters run.
        let mut out = Vec::with_capacity(len.min(1 << 16));
        self.gc_block += 1;
        let mut r = Ok(());
        for i in 0..len {
            match self.get(Value::Object(id), PropertyKey::index(i as u32)) {
                Ok(v) => out.push(v),
                Err(e) => {
                    r = Err(e);
                    break;
                }
            }
        }
        self.gc_block -= 1;
        r.map(|_| out)
    }

    /// No object on the prototype chain of `id` (itself included) can have
    /// an array-index property: ordinary objects (and empty arrays) whose
    /// property keys are all non-index strings or symbols.
    /// The prototype chain of a plain array (`Array.prototype`, then
    /// `Object.prototype`) has no indexed properties, so appending elements
    /// directly cannot skip an inherited setter. Cached per prototype epoch
    /// (both prototypes are marked as part of cached chains, so a key-set
    /// change on them advances it).
    pub(crate) fn array_protos_index_free(&mut self) -> bool {
        let ap = self.intrinsics.array_proto;
        if let ObjectKind::Array { elements, .. } = &self.obj(ap).kind {
            if !elements.is_empty() {
                self.array_protos_index_free = 0;
                return false;
            }
        }
        let epoch = crate::shape::proto_epoch();
        if self.array_protos_index_free == epoch {
            return true;
        }
        if !self.no_index_properties(ap) {
            self.array_protos_index_free = 0;
            return false;
        }
        let mut cur = Some(ap);
        while let Some(c) = cur {
            self.obj(c).props.mark_in_chain();
            cur = self.obj(c).proto;
        }
        if epoch != crate::shape::PROTO_EPOCH_OFF {
            self.array_protos_index_free = epoch;
        }
        true
    }

    pub fn no_index_properties(&self, id: ObjectId) -> bool {
        let mut cur = Some(id);
        let mut depth = 0;
        while let Some(c) = cur {
            let Some(o) = self.heap.try_get(c) else { return false };
            match &o.kind {
                ObjectKind::Ordinary | ObjectKind::Function(_) | ObjectKind::Native(_) | ObjectKind::Error => {}
                ObjectKind::Array { elements, .. } if elements.is_empty() => {}
                _ => return false,
            }
            for (k, _) in o.props.iter() {
                if k.as_array_index().is_some() {
                    return false;
                }
            }
            cur = o.proto;
            depth += 1;
            if depth > 64 {
                return false;
            }
        }
        true
    }

    /// Length of an array-like.
    pub fn length_of(&mut self, v: Value) -> JsResult<usize> {
        if let V::Object(id) = v.v() {
            if let ObjectKind::Array { length, .. } = &self.obj(id).kind {
                return Ok(*length as usize);
            }
        }
        let l = self.get_str(v, "length")?;
        self.to_length(l)
    }

    pub fn invoke(&mut self, target: Value, name: &str, args: &[Value]) -> JsResult<Value> {
        let f = self.holding([&target], |r| r.get_str(target.clone(), name))?;
        if !self.is_callable(&f) {
            return self.type_error(&format!("{} is not a function", name));
        }
        self.call(f, target, args)
    }

    pub fn describe_for_error(&mut self, v: &Value) -> String {
        match v.v() {
            V::String(s) => format!("\"{}\"", s),
            V::Object(id) => match &self.obj(id).kind {
                ObjectKind::Function(c) => format!("function {}", c.code.name),
                ObjectKind::Native(n) => format!("function {}", n.name),
                ObjectKind::Array { .. } => "array".into(),
                _ => "object".into(),
            },
            V::Undefined | V::Empty => "undefined".into(),
            other => self.to_string(other.to_value()).map(|s| s.to_rust_string()).unwrap_or_else(|_| other.type_of().into()),
        }
    }

    /// Species constructor lookup (simplified).
    pub fn species_constructor(&mut self, obj: ObjectId, default: ObjectId) -> JsResult<Value> {
        let c = self.get_str(Value::Object(obj), "constructor")?;
        if c.is_undefined() {
            return Ok(Value::Object(default));
        }
        if !c.is_object() {
            return self.type_error("object.constructor is not an object");
        }
        let s = self.get(c, PropertyKey::Symbol(SYM_SPECIES))?;
        if s.is_nullish() {
            return Ok(Value::Object(default));
        }
        if self.is_constructor(&s) {
            return Ok(s);
        }
        self.type_error("object.constructor[Symbol.species] is not a constructor")
    }

    pub fn function_name(&self, f: ObjectId) -> JsStr {
        match &self.obj(f).kind {
            ObjectKind::Function(c) => c.code.name.clone(),
            ObjectKind::Native(n) => n.name.clone(),
            _ => JsStr::empty(),
        }
    }

    pub fn new_bigint(&mut self, v: i128) -> Value {
        Value::BigInt(Rc::new(BigInt::from_i128(v)))
    }

    pub fn new_bigint_value(&mut self, v: BigInt) -> Value {
        Value::BigInt(Rc::new(v))
    }
}
