//! A provider's bills and the payments made on them, as a billing site gives
//! them in FHIR R4 (medical-common DESIGN §1.10): an Invoice is a `bill`
//! record and a PaymentReconciliation a `payment` record
//! (docs/data-contract.md, "Bills and payments from a source"). What each
//! pays is decided by `crate::bills`.

use std::collections::BTreeMap;

use pk_med_records::bill::Component;
use serde_json::{json, Map, Value};

use crate::import;
use crate::model::Record;
use crate::providers::local;

/// A bill's fields, in the contract's order.
pub const BILL_FIELDS: &[&str] = &[
    "when",
    "provider",
    "account",
    "service_period",
    "billed",
    "allowed",
    "insurance_paid",
    "adjustments",
    "patient_paid",
    "patient_responsibility",
    "owed",
    "insurer_claim",
    "lines",
];

/// A payment's fields, in the contract's order.
pub const PAYMENT_FIELDS: &[&str] = &[
    "when",
    "amount",
    "provider",
    "period",
    "identifier",
    "refund_of",
    "detail",
];

/// The amounts a bill and each of its lines carry, by field, as their
/// component in `urn:pk-med:bill-component`.
const AMOUNTS: &[(&str, Component)] = &[
    ("billed", Component::Billed),
    ("allowed", Component::Allowed),
    ("insurance_paid", Component::InsurancePayment),
    ("adjustments", Component::InsuranceAdjustment),
    ("patient_paid", Component::PatientPayment),
    ("patient_responsibility", Component::PatientResponsibility),
];

/// FHIR `Money` as `{amount, currency}`, the amount as the source spelled it.
fn money(m: &Value) -> Option<Value> {
    let amount = match m.get("value")? {
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        _ => return None,
    };
    let currency = m.get("currency").and_then(Value::as_str).unwrap_or("USD");
    Some(json!({"amount": amount, "currency": currency}))
}

fn component(c: Component, components: &Value) -> Option<Value> {
    let n = c.amount_in(components)?;
    // The currency is the component's own, read where `amount_in` found it.
    let currency = components.as_array()?.iter().find_map(|e| {
        (e["amount"]["value"].as_number() == Some(n))
            .then(|| e["amount"]["currency"].as_str())
            .flatten()
    });
    Some(json!({"amount": n.to_string(), "currency": currency.unwrap_or("USD")}))
}

fn text<'a>(v: &'a Value, path: &[&str]) -> Option<&'a str> {
    let mut at = v;
    for k in path {
        at = at.get(*k)?;
    }
    at.as_str().map(str::trim).filter(|s| !s.is_empty())
}

/// A code as `{system, code, text}`, what the source gave of it.
fn code_of(c: &Value) -> Option<Value> {
    let coding = c
        .get("coding")
        .and_then(Value::as_array)
        .and_then(|a| a.first());
    let mut out = Map::new();
    if let Some(s) = coding.and_then(|x| text(x, &["system"])) {
        out.insert("system".into(), json!(s));
    }
    if let Some(s) = coding.and_then(|x| text(x, &["code"])) {
        out.insert("code".into(), json!(s));
    }
    if let Some(s) = text(c, &["text"]) {
        out.insert("text".into(), json!(s));
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

/// The day a charge was for: its `occurrenceDateTime`, else its period's
/// start.
fn charge_day(c: &Value) -> Option<String> {
    text(c, &["occurrenceDateTime"])
        .or_else(|| text(c, &["occurrencePeriod", "start"]))
        .map(|d| d.chars().take(10).collect())
}

/// The contained ChargeItem a line names (`chargeItemReference`), else the
/// line's own code (`chargeItemCodeableConcept`).
fn charge<'a>(r: &'a Value, line: &'a Value) -> (Option<&'a Value>, Option<&'a Value>) {
    let reference = text(line, &["chargeItemReference", "reference"]);
    let contained = reference.and_then(|t| t.strip_prefix('#')).and_then(|id| {
        r.get("contained")?
            .as_array()?
            .iter()
            .find(|c| c["resourceType"] == "ChargeItem" && c["id"] == id)
    });
    (contained, line.get("chargeItemCodeableConcept"))
}

/// An Invoice's fields: its provider, its amounts as the bill and each line
/// give them, the days it was for, and the insurer's claim it names. The
/// account is the import's to give (`account`), from the Account the stream
/// has.
pub fn bill_fields(r: &Value, fields: &mut Map<String, Value>) {
    if let Some(p) = text(r, &["issuer", "display"]) {
        fields.insert("provider".into(), json!(p));
    }
    let mut lines = Vec::new();
    let mut days: Vec<String> = Vec::new();
    for line in r
        .get("lineItem")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let (item, concept) = charge(r, line);
        let mut l = Map::new();
        let day = item.and_then(charge_day);
        if let Some(d) = &day {
            l.insert("date".into(), json!(d));
            days.push(d.clone());
        }
        let code = item
            .and_then(|c| c.get("code"))
            .or(concept)
            .and_then(code_of);
        if let Some(c) = code {
            l.insert("code".into(), c);
        }
        let performer = item
            .and_then(|c| c.get("performer")?.as_array()?.first())
            .and_then(|p| text(p, &["actor", "display"]));
        if let Some(p) = performer {
            l.insert("performer".into(), json!(p));
        }
        let parts = line.get("priceComponent").unwrap_or(&Value::Null);
        for (field, c) in AMOUNTS {
            if let Some(a) = component(*c, parts) {
                l.insert((*field).into(), a);
            }
        }
        lines.push(Value::Object(l));
    }
    days.sort();
    if let (Some(start), Some(end)) = (days.first(), days.last()) {
        fields.insert("service_period".into(), json!({"start": start, "end": end}));
        fields.insert("when".into(), json!(start));
    }
    // The bill's totals are the site's; else those of its lines.
    let totals = r.get("totalPriceComponent").unwrap_or(&Value::Null);
    for (field, c) in AMOUNTS {
        let total = component(*c, totals).or_else(|| sum(&lines, field));
        if let Some(a) = total {
            fields.insert((*field).into(), a);
        }
    }
    if let Some(owed) = r.get("totalNet").and_then(money) {
        fields.insert("owed".into(), owed);
    }
    let claim = r
        .get("identifier")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|i| text(i, &["type", "text"]) == Some("insurer-claim"));
    if let Some(i) = claim {
        let mut c = Map::new();
        if let Some(v) = text(i, &["value"]) {
            c.insert("value".into(), json!(v));
        }
        if let Some(p) = text(i, &["assigner", "display"]) {
            c.insert("payer".into(), json!(p));
        }
        if !c.is_empty() {
            fields.insert("insurer_claim".into(), Value::Object(c));
        }
    }
    if !lines.is_empty() {
        fields.insert("lines".into(), Value::Array(lines));
    }
}

/// The sum of a field over lines that all give it, in one currency; none
/// where a line does not, since a part would read as the whole.
fn sum(lines: &[Value], field: &str) -> Option<Value> {
    let mut total: i128 = 0;
    let mut currency: Option<&str> = None;
    let mut any = false;
    for l in lines {
        let a = l.get(field)?;
        let c = a["currency"].as_str().unwrap_or("USD");
        if currency.is_some_and(|x| x != c) {
            return None;
        }
        currency = Some(c);
        total = total.checked_add(crate::claims::units(a["amount"].as_str()?)?)?;
        any = true;
    }
    any.then(
        || json!({"amount": crate::claims::decimal(total), "currency": currency.unwrap_or("USD")}),
    )
}

/// A PaymentReconciliation's fields: what was paid, to whom, for what
/// period, and each thing it says it paid (`detail`), with the reference as
/// the source gave it; [`link`] names the bill or visit that is.
pub fn payment_fields(r: &Value, fields: &mut Map<String, Value>) {
    if let Some(a) = r.get("paymentAmount").and_then(money) {
        fields.insert("amount".into(), a);
    }
    let details: Vec<&Value> = r
        .get("detail")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .collect();
    let provider = details
        .iter()
        .find_map(|d| text(d, &["payee", "display"]))
        .or_else(|| text(r, &["requestor", "display"]));
    if let Some(p) = provider {
        fields.insert("provider".into(), json!(p));
    }
    if let Some(p) = r.get("period").filter(|p| p.is_object()) {
        fields.insert("period".into(), p.clone());
    }
    let identifier = |i: &Value| -> Option<String> {
        let v = text(i, &["value"])?;
        Some(format!("{}|{v}", text(i, &["system"]).unwrap_or("")))
    };
    let own = r.get("paymentIdentifier").and_then(identifier).or_else(|| {
        r.get("identifier")?
            .as_array()?
            .first()
            .and_then(identifier)
    });
    if let Some(i) = own {
        fields.insert("identifier".into(), json!(i));
    }
    let mut out = Vec::new();
    for d in details {
        let mut x = Map::new();
        if let Some(t) = d
            .get("type")
            .and_then(|t| t.get("coding")?.as_array()?.first())
        {
            if let Some(c) = text(t, &["code"]) {
                x.insert("type".into(), json!(c));
            }
        }
        if let Some(t) = text(d, &["request", "reference"]) {
            x.insert("request".into(), json!(t));
        }
        if let Some(t) = text(d, &["date"]) {
            x.insert("date".into(), json!(t));
        }
        if let Some(a) = d.get("amount").and_then(money) {
            x.insert("amount".into(), a);
        }
        if let Some(p) = d.get("predecessor").and_then(identifier) {
            fields.insert("refund_of".into(), json!(p));
        }
        if !x.is_empty() {
            out.push(Value::Object(x));
        }
    }
    if !out.is_empty() {
        fields.insert("detail".into(), Value::Array(out));
    }
}

/// Give each payment's detail the id of the bill or the visit it names
/// (`bill`, `visit`), when that is filed from the payment's own source. An
/// id is of this index, so it is made again on every write of it.
pub fn link(records: &mut [Record]) {
    let mut named: BTreeMap<String, String> = BTreeMap::new();
    for r in records
        .iter()
        .filter(|r| r.kind == "encounter" || r.kind == "bill")
    {
        for p in r.provenance.iter().filter_map(|p| p.raw_path.clone()) {
            named.insert(p, r.id.clone());
        }
    }
    let kinds: BTreeMap<String, String> = records
        .iter()
        .map(|r| (r.id.clone(), r.kind.clone()))
        .collect();
    for r in records.iter_mut().filter(|r| r.kind == "payment") {
        let places: Vec<(String, Option<String>)> = r
            .provenance
            .iter()
            .filter_map(|p| {
                let dir = import::source_dir_of(p.raw_path.as_deref()?)?;
                Some((dir.to_string(), p.source.fhir_base.clone()))
            })
            .collect();
        let Some(details) = r.fields.get_mut("detail").and_then(Value::as_array_mut) else {
            continue;
        };
        for d in details.iter_mut() {
            let Some(d) = d.as_object_mut() else { continue };
            d.remove("bill");
            d.remove("visit");
            let Some(reference) = d.get("request").and_then(Value::as_str).map(str::to_string)
            else {
                continue;
            };
            let hit = places.iter().find_map(|(dir, base)| {
                let (ty, id) = local(&reference, base.as_deref())?;
                let file = format!("{dir}/{}.json", import::raw_sub_of(ty, id));
                named.get(&file).cloned()
            });
            if let Some(id) = hit {
                let field = match kinds.get(&id).map(String::as_str) {
                    Some("bill") => "bill",
                    _ => "visit",
                };
                d.insert(field.into(), json!(id));
            }
        }
    }
}

/// A payment's fields without the links [`link`] makes.
pub fn without_links(fields: &Map<String, Value>) -> Map<String, Value> {
    let mut f = fields.clone();
    if let Some(Value::Array(details)) = f.get_mut("detail") {
        for d in details.iter_mut().filter_map(Value::as_object_mut) {
            d.remove("bill");
            d.remove("visit");
        }
    }
    f
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A bill with no total of its own has its lines' sum, only where every
    /// line gives it.
    #[test]
    fn a_total_is_its_lines_only_where_each_gives_it() {
        let usd = |v: f64| json!({"value": v, "currency": "USD"});
        let part = |code: &str, kind: &str, v: f64| {
            json!({"type": kind,
                   "code": {"coding": [{"system": "urn:pk-med:bill-component", "code": code}]},
                   "amount": usd(v)})
        };
        let r = json!({"resourceType": "Invoice", "lineItem": [
            {"priceComponent": [part("billed", "base", 50.0), part("allowed", "informational", 40.0)]},
            {"priceComponent": [part("billed", "base", 25.0)]},
        ]});
        let mut f = Map::new();
        bill_fields(&r, &mut f);
        assert_eq!(f["billed"], json!({"amount": "75.00", "currency": "USD"}));
        assert!(f.get("allowed").is_none(), "{f:?}");
    }
}
