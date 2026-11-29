//! A person's medicines with their prescriptions and fills, and what they
//! work out to (`medicines.json`, docs/data-contract.md, "Medicines").
//! Nothing here depends on the day it is made: a reader judges a date
//! against its own day.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{json, Map, Value};

use crate::claims::{decimal, member_share, units};
use crate::events::{day, iso};
use crate::fills::claims_by_line;
use crate::intake::classify;
use crate::model::{PersonIndex, Record};
use crate::standing::{gave_fill, is_fill, record_in_error};
use crate::summary::series_key;

pub const FILE: &str = "medicines.json";
pub const SCHEMA: &str = "medrec-medicines/v1";
/// A gap between fills is listed when longer than this many days.
const GAP_DAYS: i64 = 7;
/// A prescription with no validity period counts fills this long after it.
const UNDATED_VALID_DAYS: i64 = 365;

/// A fill, as the view lists it, with what its numbers are worked from.
struct Fill<'a> {
    record: &'a str,
    date: String,
    day: i64,
    v: Value,
    days_supply: Option<i64>,
    product: Option<String>,
    ndc: Option<String>,
    brand: Option<String>,
    paid: Option<(i128, String)>,
    prescriber: Option<String>,
    /// The request it names: `MedicationRequest/<id>`, or identifiers of the
    /// one it contains.
    names: Option<String>,
    contained: Option<&'a Map<String, Value>>,
}

struct Prescription<'a> {
    record: String,
    date: Option<String>,
    v: Map<String, Value>,
    prescriber: Option<String>,
    valid: (Option<i64>, Option<i64>),
    refills_allowed: Option<u64>,
    resource_ids: Vec<String>,
    identifiers: Vec<String>,
    fills: Vec<&'a str>,
    used_by: Option<&'static str>,
}

fn text<'a>(r: &'a Record, k: &str) -> Option<&'a str> {
    r.fields.get(k).and_then(Value::as_str)
}

fn int(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f.round() as i64)),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn money(v: Option<&Value>) -> Option<(i128, String)> {
    let v = v?;
    let amount = match v.get("amount")? {
        Value::String(s) => units(s)?,
        Value::Number(n) => units(&n.to_string())?,
        _ => return None,
    };
    let currency = v.get("currency").and_then(Value::as_str).unwrap_or("USD");
    Some((amount, currency.to_string()))
}

fn money_json((amount, currency): &(i128, String)) -> Value {
    json!({"amount": decimal(*amount), "currency": currency})
}

fn person_key(name: &str) -> String {
    classify::fold(name)
}

/// The strength a product prints: a number and its unit.
fn strength(product: &str) -> Option<String> {
    static RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(\d+(?:\.\d+)?)\s*(mcg|mg|g|ml|units?|%)(?:\b|$)").unwrap()
    });
    let c = RE.captures(product)?;
    Some(format!("{} {}", &c[1], c[2].to_lowercase()))
}

/// The view of one person. `private` are the ids `private.json` holds.
pub fn build(person: &str, idx: &PersonIndex, private: &BTreeSet<String>) -> Value {
    let by_id: BTreeMap<&str, &Record> = idx.records.iter().map(|r| (r.id.as_str(), r)).collect();
    let mut lines: BTreeMap<String, Vec<&Record>> = BTreeMap::new();
    for r in &idx.records {
        if r.kind == "medication" && !record_in_error(r) {
            lines.entry(series_key(r)).or_default().push(r);
        }
    }
    let claims = claims_by_line(idx);
    let mut medicines: Vec<(String, String, Value)> = Vec::new();
    for (line, records) in &lines {
        let line_claims = claims.get(line).map(Vec::as_slice).unwrap_or(&[]);
        let v = medicine(line, records, line_claims, &by_id, private);
        let newest = records
            .iter()
            .filter_map(|r| r.date.clone())
            .max()
            .unwrap_or_default();
        let name = v["name"].as_str().unwrap_or("").to_string();
        medicines.push((newest, name, v));
    }
    // Newest first, then by name.
    medicines.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    json!({"schema": SCHEMA, "person": person,
           "medicines": medicines.into_iter().map(|(_, _, v)| v).collect::<Vec<_>>()})
}

fn medicine(
    line: &str,
    records: &[&Record],
    line_claims: &[crate::fills::LineClaim],
    by_id: &BTreeMap<&str, &Record>,
    private: &BTreeSet<String>,
) -> Value {
    let newest = records.iter().max_by(|a, b| a.date.cmp(&b.date)).copied();
    let name = newest.map(|r| r.display.clone()).unwrap_or_default();
    let own: Vec<&str> = records
        .iter()
        .filter(|r| !is_fill(r))
        .map(|r| r.id.as_str())
        .collect();

    // The claim of each day a dispense of the line has.
    let mut claim_of_day: BTreeMap<&str, &Record> = BTreeMap::new();
    let mut fills: Vec<Fill> = Vec::new();
    for c in line_claims {
        let Some(claim) = by_id.get(c.claim.as_str()) else {
            continue;
        };
        if c.dispensed {
            claim_of_day.entry(c.date.as_str()).or_insert(claim);
        } else {
            fills.push(claim_fill(claim, &c.date));
        }
    }
    for r in records.iter().filter(|r| gave_fill(r)) {
        let Some(date) = r.date.as_deref().and_then(|d| d.get(..10)) else {
            continue;
        };
        fills.push(dispense_fill(r, date, claim_of_day.get(date).copied()));
    }
    fills.sort_by(|a, b| a.date.cmp(&b.date).then(a.record.cmp(b.record)));

    let mut prescriptions = prescriptions_of(records, &fills);
    assign(&mut prescriptions, &fills);
    for p in &mut prescriptions {
        p.v.insert("record".into(), json!(p.record));
        if let Some(d) = &p.date {
            p.v.insert("date".into(), json!(d));
        }
        p.v.insert("fills".into(), json!(p.fills));
        let used = p.fills.len().saturating_sub(1) as u64;
        p.v.insert("refills_used".into(), json!(used));
        if let Some(allowed) = p.refills_allowed {
            p.v.insert("refills_left".into(), json!(allowed.saturating_sub(used)));
        }
        if let Some(u) = p.used_by {
            p.v.insert("used_by".into(), json!(u));
        }
    }
    let prescription_of: BTreeMap<&str, &str> = prescriptions
        .iter()
        .flat_map(|p| p.fills.iter().map(move |f| (*f, p.record.as_str())))
        .collect();
    for f in &mut fills {
        if let Some(p) = prescription_of.get(f.record) {
            f.v["prescription"] = json!(p);
        }
    }
    // Newest first, by date then record.
    prescriptions.sort_by(|a, b| b.date.cmp(&a.date).then(b.record.cmp(&a.record)));

    let all: Vec<&Fill> = fills.iter().collect();
    // A fill is private when its record or the claim it is joined with is.
    let is_private = |f: &Fill| {
        private.contains(f.record) || f.v["claim"].as_str().is_some_and(|c| private.contains(c))
    };
    let open: Vec<&Fill> = fills.iter().filter(|f| !is_private(f)).collect();
    let mut derived = numbers(&all, &prescriptions);
    if !derived.is_empty() || fills.iter().any(is_private) {
        let o = numbers(&open, &prescriptions);
        let mut keep = Map::new();
        for k in [
            "runs_out",
            "next_refill",
            "next_refill_rule",
            "paid_by_year",
        ] {
            if let Some(v) = o.get(k) {
                keep.insert(k.into(), v.clone());
            }
        }
        derived.insert("open".into(), Value::Object(keep));
    }
    let gaps = gaps(&all);
    if !gaps.is_empty() {
        derived.insert("gaps".into(), json!(gaps));
    }
    let mut out = json!({
        "line": line,
        "name": name,
        "records": own,
        "prescriptions": prescriptions.into_iter().map(|p| Value::Object(p.v)).collect::<Vec<_>>(),
        "fills": fills.iter().map(|f| f.v.clone()).collect::<Vec<_>>(),
    });
    if !derived.is_empty() {
        out["derived"] = Value::Object(derived);
    }
    let changes = changes(&all);
    if !changes.is_empty() {
        out["changes"] = json!(changes);
    }
    out
}

fn claim_fill<'a>(claim: &'a Record, date: &str) -> Fill<'a> {
    let mut v = json!({"record": claim.id, "date": date, "from_claim": true, "claim": claim.id});
    let mut f = Fill {
        record: &claim.id,
        date: date.to_string(),
        day: day(date).unwrap_or(0),
        v: Value::Null,
        days_supply: int(claim.fields.get("days_supply")),
        product: crate::private::dispensed(claim).map(str::to_string),
        ndc: crate::fills::claim_ndc(claim),
        brand: None,
        paid: None,
        prescriber: text(claim, "prescriber").map(str::to_string),
        names: None,
        contained: None,
    };
    from_claim(&mut f, &mut v, claim, true);
    f.v = v;
    f
}

/// What a claim adds to a fill that it does not have: a refill, a brand or
/// generic, what the patient and the plan paid.
fn from_claim(f: &mut Fill, v: &mut Value, claim: &Record, whole: bool) {
    if whole {
        if let Some(p) = &f.product {
            v["product"] = json!(p);
        }
        if let Some(n) = &f.ndc {
            v["ndc"] = json!(n);
        }
        if let Some(d) = f.days_supply {
            v["days_supply"] = json!(d);
        }
    }
    if v.get("refill").is_none() {
        if let Some(n) = int(claim.fields.get("refill_number")) {
            v["refill"] = json!(n > 0);
            v["refill_of"] = json!("claim");
        }
    }
    if let Some(b) = claim.fields.get("brand_generic").and_then(Value::as_str) {
        let b = classify::fold(b);
        let word = if b.contains("generic") {
            Some("generic")
        } else if b.contains("brand") {
            Some("brand")
        } else {
            None
        };
        if let Some(w) = word {
            v["brand"] = json!(w);
            v["brand_of"] = json!("claim");
            f.brand = Some(w.to_string());
        }
    }
    let amounts = claim.fields.get("amounts");
    if f.paid.is_none() {
        if let Some((share, _)) = amounts.and_then(member_share) {
            if let Some(m) = money(Some(&share)) {
                v["paid"] = money_json(&m);
                v["paid_of"] = json!("claim");
                f.paid = Some(m);
            }
        }
    }
    if v.get("plan_paid").is_none() {
        if let Some(m) = money(amounts.and_then(|a| a.get("plan_paid"))) {
            v["plan_paid"] = money_json(&m);
        }
    }
    if !whole {
        v["claim"] = json!(claim.id);
    }
}

fn dispense_fill<'a>(r: &'a Record, date: &str, claim: Option<&'a Record>) -> Fill<'a> {
    let mut v = json!({"record": r.id, "date": date});
    for k in ["pharmacy", "ndc", "quantity", "days_supply"] {
        if let Some(x) = r.fields.get(k) {
            v[k] = x.clone();
        }
    }
    let product = text(r, "product")
        .map(str::to_string)
        .or_else(|| Some(r.display.clone()));
    if let Some(p) = &product {
        v["product"] = json!(p);
    }
    if let Some(b) = r.fields.get("refill").and_then(Value::as_bool) {
        v["refill"] = json!(b);
        v["refill_of"] = json!("type");
    }
    let paid = money(r.fields.get("paid"));
    if let Some(m) = &paid {
        v["paid"] = money_json(m);
        v["paid_of"] = json!("dispense");
    }
    if let Some(m) = money(r.fields.get("plan_paid")) {
        v["plan_paid"] = money_json(&m);
    }
    if let Some(p) = text(r, "plan") {
        v["plan"] = json!(p);
    }
    let contained = r.fields.get("prescription").and_then(Value::as_object);
    let names = text(r, "prescription_ref").map(str::to_string);
    let prescriber = text(r, "prescriber").map(str::to_string);
    let mut f = Fill {
        record: &r.id,
        date: date.to_string(),
        day: day(date).unwrap_or(0),
        v: Value::Null,
        days_supply: int(r.fields.get("days_supply")),
        product,
        ndc: text(r, "ndc").map(|n| n.replace('-', "")),
        brand: None,
        paid,
        prescriber,
        names,
        contained,
    };
    if let Some(c) = claim {
        from_claim(&mut f, &mut v, c, false);
    }
    f.v = v;
    f
}

fn prescriptions_of<'a>(records: &[&'a Record], fills: &[Fill<'a>]) -> Vec<Prescription<'a>> {
    let mut out = Vec::new();
    let strings = |v: Option<&Value>| -> Vec<String> {
        v.and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str().map(str::to_string))
            .collect()
    };
    let valid = |v: Option<&Value>| {
        let at = |k: &str| {
            v.and_then(|v| v.get(k))
                .and_then(Value::as_str)
                .and_then(day)
        };
        (at("start"), at("end"))
    };
    for r in records
        .iter()
        .filter(|r| text(r, "source") == Some("request"))
    {
        let mut v = Map::new();
        for k in ["prescriber", "dosage", "refills_allowed", "valid"] {
            if let Some(x) = r.fields.get(k) {
                v.insert(k.into(), x.clone());
            }
        }
        out.push(Prescription {
            record: r.id.clone(),
            date: r
                .date
                .as_deref()
                .and_then(|d| d.get(..10))
                .map(str::to_string),
            prescriber: text(r, "prescriber").map(str::to_string),
            valid: valid(r.fields.get("valid")),
            refills_allowed: r.fields.get("refills_allowed").and_then(Value::as_u64),
            resource_ids: r
                .provenance
                .iter()
                .filter_map(|p| p.source_resource.as_ref())
                .map(|s| format!("{}/{}", s.resource_type, s.id))
                .collect(),
            identifiers: strings(r.fields.get("identifiers")),
            fills: Vec::new(),
            used_by: None,
            v,
        });
    }
    // A request a fill contains, once by its identifiers (a pharmacy sends
    // its prescription with each fill of it).
    for f in fills {
        let Some(c) = f.contained else { continue };
        let ids = strings(c.get("identifiers"));
        if !ids.is_empty()
            && out
                .iter()
                .any(|p| p.identifiers.iter().any(|i| ids.contains(i)))
        {
            continue;
        }
        let mut v = Map::new();
        for k in ["prescriber", "dosage", "refills_allowed", "valid"] {
            if let Some(x) = c.get(k) {
                v.insert(k.into(), x.clone());
            }
        }
        out.push(Prescription {
            record: f.record.to_string(),
            date: c.get("date").and_then(Value::as_str).map(str::to_string),
            prescriber: c
                .get("prescriber")
                .and_then(Value::as_str)
                .map(str::to_string),
            valid: valid(c.get("valid")),
            refills_allowed: c.get("refills_allowed").and_then(Value::as_u64),
            resource_ids: Vec::new(),
            identifiers: ids,
            fills: Vec::new(),
            used_by: None,
            v,
        });
    }
    out
}

/// Each fill to the prescription it counts toward: the one it names, else
/// the newest of its prescriber's on or before it whose period holds it.
fn assign<'a>(prescriptions: &mut [Prescription<'a>], fills: &[Fill<'a>]) {
    for f in fills {
        let contained_ids: Vec<String> = f
            .contained
            .and_then(|c| c.get("identifiers"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str().map(str::to_string))
            .collect();
        let named = prescriptions.iter().position(|p| {
            let by_ref = f.names.as_deref().is_some_and(|n| {
                p.resource_ids
                    .iter()
                    .any(|id| n == id || n.ends_with(&format!("/{id}")))
            });
            let by_contained = f.contained.is_some() && p.record == f.record;
            let by_identifier = contained_ids.iter().any(|i| p.identifiers.contains(i));
            by_ref || by_contained || by_identifier
        });
        let chosen = match named {
            Some(i) => Some((i, "request")),
            None => {
                let who = f.prescriber.as_deref().map(person_key);
                prescriptions
                    .iter()
                    .enumerate()
                    .filter(|(_, p)| {
                        let same = who.is_some() && p.prescriber.as_deref().map(person_key) == who;
                        let from = p.date.as_deref().and_then(day).or(p.valid.0);
                        let until = p.valid.1.or(from.map(|d| d + UNDATED_VALID_DAYS));
                        same && from.is_some_and(|d| d <= f.day)
                            && until.is_some_and(|u| f.day <= u)
                    })
                    .max_by(|a, b| a.1.date.cmp(&b.1.date))
                    .map(|(i, _)| (i, "drug_prescriber_period"))
            }
        };
        if let Some((i, by)) = chosen {
            let p = &mut prescriptions[i];
            p.fills.push(f.record);
            // One the fill names wins over one found by period.
            if p.used_by != Some("request") {
                p.used_by = Some(by);
            }
        }
    }
}

fn runs_out(f: &Fill) -> Option<i64> {
    Some(f.day + f.days_supply?)
}

/// What the fills work out to.
fn numbers(fills: &[&Fill], prescriptions: &[Prescription]) -> Map<String, Value> {
    let mut out = Map::new();
    let newest = fills.last();
    if let Some((f, ro)) = newest.and_then(|f| Some((f, runs_out(f)?))) {
        out.insert("runs_out".into(), json!(iso(ro)));
        // The newest fill's prescription: none left means a new one.
        let with_fill = prescriptions.iter().find(|p| p.fills.contains(&f.record));
        let none_left = with_fill.is_some_and(|p| {
            p.refills_allowed
                .is_some_and(|a| a <= p.fills.len().saturating_sub(1) as u64)
        });
        if !none_left {
            let (less, rule) = match f.days_supply {
                Some(d) if d < 30 => (3, "runs_out_less_3"),
                _ => (7, "runs_out_less_7"),
            };
            out.insert("next_refill".into(), json!(iso(ro - less)));
            out.insert("next_refill_rule".into(), json!(rule));
        }
    }
    let mut years: BTreeMap<String, BTreeMap<String, (i128, usize)>> = BTreeMap::new();
    for f in fills {
        if let Some((amount, currency)) = &f.paid {
            let year = f.date.get(..4).unwrap_or("").to_string();
            let e = years
                .entry(year)
                .or_default()
                .entry(currency.clone())
                .or_default();
            e.0 += amount;
            e.1 += 1;
        }
    }
    if !years.is_empty() {
        let v: Map<String, Value> = years
            .into_iter()
            .map(|(y, by)| {
                let list: Vec<Value> = by
                    .into_iter()
                    .map(|(c, (a, n))| json!({"amount": decimal(a), "currency": c, "fills": n}))
                    .collect();
                (y, Value::Array(list))
            })
            .collect();
        out.insert("paid_by_year".into(), Value::Object(v));
    }
    out
}

fn gaps(fills: &[&Fill]) -> Vec<Value> {
    fills
        .windows(2)
        .filter_map(|w| {
            let ro = runs_out(w[0])?;
            let days = w[1].day - ro;
            (days > GAP_DAYS).then(|| {
                json!({"after": w[0].record, "before": w[1].record, "runs_out": iso(ro),
                       "next": w[1].date, "days": days})
            })
        })
        .collect()
}

fn changes(fills: &[&Fill]) -> Vec<Value> {
    let mut out = Vec::new();
    for w in fills.windows(2) {
        let (a, b) = (w[0], w[1]);
        let base = |what: &str, from: &str, to: &str| {
            json!({"after": a.record, "before": b.record, "date": b.date,
                   "what": what, "from": from, "to": to})
        };
        let product_of = |f: &Fill| f.product.as_deref().map(classify::fold);
        let labeler = |f: &Fill| {
            f.ndc
                .as_deref()
                .and_then(|n| n.get(..9))
                .map(str::to_string)
        };
        let texts_differ =
            product_of(a).is_some() && product_of(b).is_some() && product_of(a) != product_of(b);
        let ndcs_differ = labeler(a).is_some() && labeler(b).is_some() && labeler(a) != labeler(b);
        if texts_differ || ndcs_differ {
            let from = a.product.as_deref().or(a.ndc.as_deref()).unwrap_or("");
            let to = b.product.as_deref().or(b.ndc.as_deref()).unwrap_or("");
            let mut c = base("product", from, to);
            if let (Some(x), Some(y)) = (&a.brand, &b.brand) {
                c["brand"] = json!({"from": x, "to": y});
            }
            out.push(c);
        }
        let (sa, sb) = (
            a.product.as_deref().and_then(strength),
            b.product.as_deref().and_then(strength),
        );
        if let (Some(x), Some(y)) = (&sa, &sb) {
            if x != y {
                out.push(base("dose", x, y));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn idx() -> PersonIndex {
        serde_json::from_str(include_str!("../tests/fixtures/medicines/index.json")).unwrap()
    }

    /// A line's prescriptions and fills: a dispense that names its request,
    /// a fill only a claim tells of, and a dispense that contains its own;
    /// what they work out to, with and without a private fill.
    #[test]
    fn a_medicine_lists_its_prescriptions_fills_and_what_they_work_out_to() {
        let v = build("p_robinaaaaaaaaaaaaaaa", &idx(), &BTreeSet::new());
        assert_eq!(v["schema"], SCHEMA);
        let meds = v["medicines"].as_array().unwrap();
        assert_eq!(meds.len(), 1, "{v}");
        let m = &meds[0];
        assert_eq!(m["records"], json!(["r_prescriptionaaaaaaa"]));
        let fills: Vec<&str> = m["fills"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["record"].as_str().unwrap())
            .collect();
        assert_eq!(
            fills,
            [
                "r_fillfirstaaaaaaaaaa",
                "r_claimfillaaaaaaaaaa",
                "r_fillcontainedaaaaaa"
            ],
            "the cancelled one is none"
        );
        let first = &m["fills"][0];
        assert_eq!(
            (
                &first["paid"],
                &first["paid_of"],
                &first["refill"],
                &first["refill_of"]
            ),
            (
                &json!({"amount": "5.00", "currency": "USD"}),
                &json!("dispense"),
                &json!(false),
                &json!("type")
            )
        );
        assert_eq!(first["prescription"], "r_prescriptionaaaaaaa");
        let claim = &m["fills"][1];
        assert_eq!(claim["from_claim"], true);
        assert_eq!(claim["claim"], "r_claimfillaaaaaaaaaa");
        assert_eq!(claim["product"], "Examplomycin 20 mg tablet");
        assert_eq!(
            (&claim["refill"], &claim["refill_of"]),
            (&json!(true), &json!("claim"))
        );
        assert_eq!(
            (&claim["brand"], &claim["brand_of"]),
            (&json!("generic"), &json!("claim"))
        );
        assert_eq!(
            (&claim["paid"]["amount"], &claim["paid_of"]),
            (&json!("5.00"), &json!("claim"))
        );
        assert_eq!(claim["plan_paid"]["amount"], "18.00");
        assert!(
            claim.get("prescription").is_none(),
            "no prescriber to count it by"
        );

        let rx = m["prescriptions"].as_array().unwrap();
        assert_eq!(rx.len(), 2);
        let of = |id: &str| rx.iter().find(|p| p["record"] == id).unwrap();
        let named = of("r_prescriptionaaaaaaa");
        assert_eq!(
            (
                &named["fills"],
                &named["refills_used"],
                &named["refills_left"],
                &named["used_by"]
            ),
            (
                &json!(["r_fillfirstaaaaaaaaaa"]),
                &json!(0),
                &json!(3),
                &json!("request")
            )
        );
        assert_eq!(
            named["valid"],
            json!({"start": "2024-01-05", "end": "2025-01-05"})
        );
        let contained = of("r_fillcontainedaaaaaa");
        assert_eq!(contained["refills_left"], 1);

        let d = &m["derived"];
        // 2024-03-25 and 14 days: under 30, so 3 days before.
        assert_eq!(
            (&d["runs_out"], &d["next_refill"], &d["next_refill_rule"]),
            (
                &json!("2024-04-08"),
                &json!("2024-04-05"),
                &json!("runs_out_less_3")
            )
        );
        assert_eq!(
            d["paid_by_year"],
            json!({"2024": [{"amount": "10.00", "currency": "USD", "fills": 2}]})
        );
        let gaps: Vec<i64> = d["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| g["days"].as_i64().unwrap())
            .collect();
        assert_eq!(gaps, [9, 10]);
        assert_eq!(d["open"]["runs_out"], d["runs_out"]);
        let changes: Vec<(&str, &str, &str)> = m["changes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| {
                (
                    c["what"].as_str().unwrap(),
                    c["from"].as_str().unwrap(),
                    c["to"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            changes,
            [
                (
                    "product",
                    "Examplomycin 10 mg tablet",
                    "Examplomycin 20 mg tablet"
                ),
                ("dose", "10 mg", "20 mg"),
            ]
        );

        // The newest fill private: the household's numbers are the claim's.
        let private = BTreeSet::from(["r_fillcontainedaaaaaa".to_string()]);
        let v = build("p_robinaaaaaaaaaaaaaaa", &idx(), &private);
        let open = &v["medicines"][0]["derived"]["open"];
        assert_eq!(
            (
                &open["runs_out"],
                &open["next_refill"],
                &open["next_refill_rule"]
            ),
            (
                &json!("2024-03-15"),
                &json!("2024-03-08"),
                &json!("runs_out_less_7")
            )
        );
        assert_eq!(v["medicines"][0]["derived"]["runs_out"], "2024-04-08");
        // A claim private makes its fill private too.
        let private = BTreeSet::from(["r_claimfillaaaaaaaaaa".to_string()]);
        let v = build("p_robinaaaaaaaaaaaaaaa", &idx(), &private);
        let open = &v["medicines"][0]["derived"]["open"];
        assert_eq!(open["paid_by_year"]["2024"][0]["amount"], "5.00");
    }

    /// No refills left: no next refill, since a new prescription is needed.
    #[test]
    fn no_refill_is_due_when_none_is_left() {
        let mut idx = idx();
        for r in &mut idx.records {
            if r.id == "r_fillcontainedaaaaaa" {
                r.fields["prescription"]["refills_allowed"] = json!(0);
            }
        }
        let v = build("p_robinaaaaaaaaaaaaaaa", &idx, &BTreeSet::new());
        let d = &v["medicines"][0]["derived"];
        assert_eq!(d["runs_out"], "2024-04-08");
        assert!(d.get("next_refill").is_none(), "{d}");
    }
}
