//! Reporting API (W3C Reporting): the report buffer of a global and the
//! hand-off to `ReportingObserver`s (the JS module `js/reporting.js`, loaded
//! on first use). Nothing here runs JS unless an observer is observing.

use crate::host::state;
use rabbithole_js::{JsResult, ObjectId, Realm, Value};

/// Reports kept for `buffered` observers.
const BUFFER_LIMIT: usize = 100;

pub(crate) fn install(realm: &mut Realm, o: ObjectId) {
    realm.define_method(o, "reportBuffer", 0, report_buffer);
    realm.define_method(o, "setReportingObserved", 1, set_reporting_observed);
}

fn report_buffer(realm: &mut Realm, _this: Value, _: &[Value]) -> JsResult<Value> {
    let items: Vec<Value> = state().borrow().report_buffer.iter().map(|s| Value::str(s)).collect();
    Ok(realm.new_array_value(items))
}

fn set_reporting_observed(realm: &mut Realm, _this: Value, args: &[Value]) -> JsResult<Value> {
    let on = args.first().is_some_and(|v| realm.to_boolean(v));
    state().borrow_mut().reporting_observed = on;
    Ok(Value::Undefined)
}

/// Generate a report of `kind` for the document at `url` (`body` is the JSON
/// object of its body): keep it in the buffer, and tell the observers when
/// there are any.
pub(crate) fn generate(realm: &mut Realm, kind: &str, url: &str, body: &str) {
    let json = rabbithole_net::reporting::report_buffer_json(kind, url, body);
    let notify = {
        let host = state();
        let mut host = host.borrow_mut();
        if host.report_buffer.len() >= BUFFER_LIMIT {
            host.report_buffer.pop_front();
        }
        host.report_buffer.push_back(json.clone());
        if host.reporting_observed { host.factories.get("reportingNotify").cloned() } else { None }
    };
    if let Some(f) = notify {
        if let Err(e) = realm.call(f, Value::Undefined, &[Value::str(&json)]) {
            crate::host::report_error(realm, &e, "reporting");
        }
    }
}
