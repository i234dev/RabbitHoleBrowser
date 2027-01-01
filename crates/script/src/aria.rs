//! Element-valued ARIA attributes and their ID-reference fallback.

use crate::host::{arg, host_obj, native_captures, native_data, node_of, state, with_doc, wrap, NodeRef};
use rabbithole_dom::{Document, NodeId};
use rabbithole_js::{JsResult, JsStr, ObjectId, ObjectKind, PropertyKey, Realm, Value, CONFIGURABLE, ENUMERABLE};
use std::collections::HashMap;
use std::rc::Rc;

pub(crate) type ExplicitReferences = HashMap<ObjectId, HashMap<&'static str, Vec<ObjectId>>>;

struct ReferenceAttribute {
    name: &'static str,
    array_cache: Option<PropertyKey>,
}

/// Direct content-attribute changes discard the explicit element association.
pub(crate) fn attribute_changed(target: NodeRef, name: &str) {
    let state = state();
    let mut host = state.borrow_mut();
    if host.aria_references.is_empty() {
        return;
    }
    let Some(&owner) = host.wrappers.get(&target) else { return };
    if let Some(references) = host.aria_references.get_mut(&owner) {
        references.remove(name);
        if references.is_empty() {
            host.aria_references.remove(&owner);
        }
    }
}

fn element(realm: &mut Realm, value: &Value) -> JsResult<(ObjectId, NodeRef)> {
    if let Some(node) = node_of(realm, value) {
        if with_doc(node.doc, |doc| node.node < doc.node_count() && doc.tag(node.node).is_some_and(|tag| !tag.starts_with('#'))) {
            let id = state().borrow().wrappers.get(&node).copied().or_else(|| host_obj(realm, value)).expect("element wrapper");
            return Ok((id, node));
        }
    }
    realm.type_error("ARIA element references require an Element")
}

fn is_reference_in_scope(doc: &Document, source: NodeId, target: NodeId) -> bool {
    if target >= doc.node_count() {
        return false;
    }
    let target_root = doc.tree_root(target);
    if target == target_root {
        return false;
    }
    let Some(parent) = doc.shadow_including_parent(source) else { return false };
    let mut source_root = doc.tree_root(parent);
    loop {
        if source_root == target_root {
            return true;
        }
        let Some(host) = doc.shadow_host(source_root) else { return false };
        source_root = doc.tree_root(host);
    }
}

fn get_reference(realm: &mut Realm, this: Value, _: &[Value]) -> JsResult<Value> {
    let spec = native_data::<ReferenceAttribute>(realm).expect("ARIA attribute");
    let (owner, source) = element(realm, &this)?;
    let explicit = state().borrow().aria_references.get(&owner).and_then(|refs| refs.get(spec.name).cloned());
    let related = if let Some(explicit) = explicit {
        let visible = with_doc(source.doc, |doc| {
            explicit.into_iter().filter(|&id| {
                realm.heap.upgrade_weak(id).and_then(|v| node_of(realm, &v)).is_some_and(|node| {
                    node.doc == source.doc && is_reference_in_scope(doc, source.node, node.node)
                })
            }).map(Value::Object).collect::<Vec<_>>()
        });
        Some(visible)
    } else {
        let references = with_doc(source.doc, |doc| {
            let raw = doc.attr(source.node, spec.name)?.to_owned();
            if doc.attr_namespace(source.node, spec.name).is_some() {
                return None;
            }
            let root = doc.tree_root(source.node);
            let mut find = |id: &str| {
                if id.is_empty() { return None; }
                let node = if root == Document::ROOT {
                    doc.element_by_id_indexed(id)
                } else {
                    doc.descendants(root).find(|&node| doc.attr(node, "id") == Some(id))
                }?;
                Some(NodeRef { doc: source.doc, node })
            };
            Some(if spec.array_cache.is_some() {
                raw.split(['\t', '\n', '\x0c', '\r', ' ']).filter_map(find).collect()
            } else {
                find(&raw).into_iter().collect::<Vec<_>>()
            })
        });
        references.map(|references| references.into_iter().map(|node| wrap(realm, node)).collect())
    };
    let Some(cache) = &spec.array_cache else {
        return Ok(related.and_then(|items| items.into_iter().next()).unwrap_or(Value::Null));
    };
    let cached = realm.obj(owner).props.get(cache).and_then(|value| value.value.as_object());
    let Some(related) = related else {
        if cached.is_some() {
            realm.define_property(owner, cache.clone(), Value::Null, 0);
        }
        return Ok(Value::Null);
    };
    if let Some(id) = cached {
        if let ObjectKind::Array { length, .. } = &realm.obj(id).kind {
            // Freezing an array may materialize its dense elements into
            // indexed own properties. Read the semantic contents either way.
            if *length as usize == related.len() && related.iter().enumerate().all(|(index, expected)| {
                realm.get_own_property(id, &PropertyKey::index(index as u32))
                    .is_some_and(|property| realm.same_value(&property.value, expected))
            }) {
                return Ok(Value::Object(id));
            }
        }
    }
    let result = realm.new_array_value(related);
    let _result_root = realm.root_object(result.as_object().expect("ARIA array"));
    let freeze = native_captures(realm).into_iter().next().expect("Object.freeze intrinsic");
    realm.call(freeze, Value::Undefined, &[result.clone()])?;
    realm.define_property(owner, cache.clone(), result.clone(), 0);
    Ok(result)
}

/// Must not become `gc_safe` (see `NativeFunction::gc_safe`) before the objects in `references` are
/// rooted: reading the next entry of the list runs script.
fn set_reference(realm: &mut Realm, this: Value, args: &[Value]) -> JsResult<Value> {
    let spec = native_data::<ReferenceAttribute>(realm).expect("ARIA attribute");
    let (owner, source) = element(realm, &this)?;
    let value = arg(args, 0);
    if value.is_nullish() {
        if crate::element::get_attribute(source, spec.name).is_some() {
            crate::element::set_attribute(realm, source, spec.name, None);
        }
    } else {
        let mut references = Vec::new();
        if spec.array_cache.is_some() {
            if !value.is_object() {
                return realm.type_error("ARIA element lists require an iterable object");
            }
            realm.for_each_iterated(value, |realm, entry, _| {
                references.push(element(realm, &entry)?.0);
                Ok(())
            })?;
        } else {
            references.push(element(realm, &value)?.0);
        }
        // Iterating the input can run script that adopts this element.
        let (_, source) = element(realm, &this)?;
        crate::element::set_attribute(realm, source, spec.name, Some(""));
        for &object in references.iter().chain([&owner]) { realm.set_host_keyed(object); }
        state().borrow_mut().aria_references.entry(owner).or_default().insert(spec.name, references);
    }
    Ok(Value::Undefined)
}

pub(crate) fn install(realm: &mut Realm, proto: ObjectId) {
    let freeze = realm.get_str(Value::Object(realm.intrinsics.object_ctor), "freeze").expect("Object.freeze intrinsic");
    for (property, name, multiple) in [
        ("ariaActiveDescendantElement", "aria-activedescendant", false),
        ("ariaControlsElements", "aria-controls", true),
        ("ariaDescribedByElements", "aria-describedby", true),
        ("ariaDetailsElements", "aria-details", true),
        ("ariaErrorMessageElements", "aria-errormessage", true),
        ("ariaFlowToElements", "aria-flowto", true),
        ("ariaLabelledByElements", "aria-labelledby", true),
        ("ariaOwnsElements", "aria-owns", true),
    ] {
        let array_cache = multiple.then(|| PropertyKey::Symbol(realm.new_private_symbol(JsStr::new(property))));
        let spec: Rc<dyn std::any::Any> = Rc::new(ReferenceAttribute { name, array_cache });
        let getter = realm.new_native_function_full(&format!("get {property}"), 0, get_reference, Some(spec.clone()), vec![freeze.clone()], false);
        let setter = realm.new_native_function_full(&format!("set {property}"), 1, set_reference, Some(spec), Vec::new(), false);
        realm.define_accessor_values(proto, property, Some(Value::Object(getter)), Some(Value::Object(setter)), CONFIGURABLE | ENUMERABLE);
    }
}
